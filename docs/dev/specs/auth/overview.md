# Authentication Architecture Overview

## Design policy

The authentication method (OAuth, API key, and so on) and the storage method (DPAPI, keychain, and so on) are abstracted behind traits, and `AuthService` depends on neither concrete implementation.

```
AuthServices (registry of ServiceType -> Arc<AuthService>)
    └─ AuthService (one instance per service)
            ├─ AuthConfig        (struct) ─── built by a per-service factory (can be replaced at run time)
            ├─ AuthTokenProvider (trait)  ─── OAuthTokenProvider (the current implementation)
            └─ TokenStorage      (trait)  ─── DpapiTokenStorage (the current implementation)
```

`OAuthTokenProvider` and `DpapiTokenStorage` are each a single implementation shared by all services.
The differences between services are expressed only by `AuthConfig` (`service_type` / `scopes` /
`client_id` / `client_secret` / `tenant_id`) and the storage key given to `AuthService`. The
supported services are the 7 values of `ServiceType` (SharePoint / OneDrive for Business / OneDrive
Personal / Google Drive / Dropbox / Box / pCloud). Only pCloud uses the token (implicit) flow
instead of the authorization code flow, and it has no refresh token ([oauth.md](oauth.md)).

### Related files

| File | Role |
|---|---|
| [src/domain/auth.rs](../../../../src/domain/auth.rs) | `AuthToken`, `AuthConfig`, `ServiceType`, and the `AuthTokenProvider` / `TokenStorage` traits |
| [src/application/auth_service.rs](../../../../src/application/auth_service.rs) | Token lifecycle management and refresh control |
| [src/application/auth_services.rs](../../../../src/application/auth_services.rs) | A read-only registry that looks up each service's `AuthService` by `ServiceType` |
| [src/infrastructure/auth/oauth_token_provider.rs](../../../../src/infrastructure/auth/oauth_token_provider.rs) | The OAuth flow implementation (shared by all services) |
| [src/infrastructure/auth/oauth_callback_page.rs](../../../../src/infrastructure/auth/oauth_callback_page.rs) | Builds the page returned to the browser at the callback (the wording comes from the catalog; the markup lives only here) |
| [src/infrastructure/auth/dpapi_token_storage.rs](../../../../src/infrastructure/auth/dpapi_token_storage.rs) | A typed facade over the generic credential store. Saves the OAuth token as `Credential::Oauth` |
| [src/infrastructure/auth/dpapi_secret_store.rs](../../../../src/infrastructure/auth/dpapi_secret_store.rs) | Saves the `client_secret` of Bring-your-own credentials, encrypted with DPAPI |
| [src/infrastructure/dpapi_crypto.rs](../../../../src/infrastructure/dpapi_crypto.rs) | The `CryptProtectData` / `CryptUnprotectData` primitives (shared by the two stores above) |

For the specification specific to each authentication method, see [oauth.md](oauth.md).
For the credential abstraction that spans protocols and is not limited to OAuth (passwords, private
keys, connection profiles), see [credentials.md](credentials.md).

---

## 1. Structure of AuthToken

```rust
pub struct AuthToken {
    pub access_token: String,
    pub refresh_token: Option<String>,  // None if offline access was not requested
    pub expires_at: Option<SystemTime>,
    pub user_display_name: Option<String>,
    pub user_email: Option<String>,
    #[serde(default)]
    pub organization_name: Option<String>,
}
```

`user_display_name`, `user_email`, and `organization_name` are filled in from the per-service user
information endpoint right after a token is obtained (sign-in or refresh). Even if the lookup fails
the token itself is still valid, so the error is ignored and the fields stay `None` (for the
per-service endpoints, see [oauth.md](oauth.md)). Only Microsoft Graph's `companyName` sets
`organization_name`; for Google Drive, Dropbox, and Box it is always `None`.

Because of `#[serde(default)]` on `organization_name`, an old token file that lacks this field
can still be loaded as it is.

How to get a `refresh_token` issued differs by service (Microsoft uses the `offline_access` scope;
Google and Dropbox use a query parameter of the authorization request).

### Checking the expiry

| Method | Condition | Use |
|---|---|---|
| `is_expired()` | `now >= expires_at` | Decide whether an existing token is usable when restoring a session |
| `needs_refresh()` | `now + 10 minutes >= expires_at` | Decide whether to refresh ahead of time |
| `AuthService::is_authenticated()` | a token is held, and it has a `refresh_token` or `is_expired()` is false | Whether the windows show the service as signed in |

An expired token with a `refresh_token` stays in memory when its refresh could not reach the token
endpoint (§3), or when it expired before any refresh ran (the PC slept through the refresh window):
it is still the user's session and counts as signed in until a refresh renews it or the endpoint
refuses it (#3173).

The expiry margin is set to 10 minutes because the standard lifetime of an access token is 60 minutes, and the margin avoids the risk of the token expiring in the middle of an API call.

---

## 2. Interactive sign-in (`start_login`)

```
start_login() called
    │
    ├─ config.is_ready() == false ──→ Err(CredentialsNotConfigured(service name))
    │                                  <- prompts the user to register credentials (the browser is not opened)
    │
    └─ config.is_ready() == true
            │
            └─ provider.login() → storage.save() → store in memory → Ok(token)
```

A `storage.save()` failure at sign-in is propagated to the caller as an error (in contrast to a save
failure at refresh, which is ignored).

`AuthConfig::is_ready()` requires both `client_id` and `client_secret` only for services that use
Bring-your-own credentials (Google Drive / Box). Dropbox is also Bring-your-own but uses PKCE and
has no secret, so it requires only `client_id` (#2821). The other services work with
`DEFAULT_CLIENT_ID` plus PKCE, so it is always `true`. The UI side can anticipate the same check with
`AuthService::credentials_ready()`.

`AuthConfig` is held behind an `RwLock` for interior mutability, so credentials registered in the
settings dialog can be applied with `AuthService::update_config()` without a restart. A saved token
is tied to the old OAuth client, so when `current_credentials()` detects a change, the old session
is discarded.

For which services need a `client_id` / `client_secret`, see [oauth.md](oauth.md).

---

## 3. AuthService token acquisition flow

```
get_access_token() called
    │
    ├─ no token ─────────────────────────────→ Err(AuthenticationError)
    │
    ├─ needs_refresh() == false ──────────────→ Ok(access_token)
    │
    └─ needs_refresh() == true
            │
            ├─ no refresh_token ──────────────→ Err(AuthenticationError)
            │
            └─ has refresh_token
                    │
                    ├─ refresh succeeded → storage.save() (continues even if it fails)
                    │                    → update memory → Ok(new_access_token)
                    │
                    ├─ RefreshError::Rejected / Declined → current_token = None
                    │                         → announce the lost session
                    │                         → Err(token-refresh-failed) <- sign-in required again
                    │
                    └─ RefreshError::Unavailable → keep the token, announce nothing
                            ├─ access token not expired yet → Ok(old access_token)
                            └─ expired → Err(token-refresh-unavailable)
```

Refreshes run one at a time behind the refresh gate, so concurrent calls never run the refresh
twice; each re-reads the token after the gate. A call that waited at the gate while a refresh
failed with `Unavailable` returns that error without sending its own request (#3173): offline, or
behind a connection that never answers, the waiters would otherwise each wait out
`TOKEN_REQUEST_TIMEOUT` in turn. The first call after the failure tries the network again.

Only an answer from the token endpoint (`Rejected` or `Declined`, see [oauth.md §2](oauth.md)) ends
a running session. A network blip — no network after resuming
from sleep, a VPN switch, a 5xx, the request timeout — keeps it (#3173): the refresh is due 10
minutes before the expiry, so the operation usually goes on with the old access token, and once it
has expired the operation fails with a "could not reach the sign-in service" message while the
windows still show the service as signed in. The next refresh that gets through — a later call or
the next tick of the background refresh — renews it. There is no dedicated status icon for an
unreachable service.

---

## 4. Background refresh (`try_background_refresh`)

It is called periodically from a thread other than the UI thread to prevent the token from expiring ahead of time. To minimize the time the lock is held, the work is split into 3 phases.

```
[Phase 1] acquire lock → check needs_refresh() → copy refresh_token → release lock
[Phase 2] run the HTTP refresh (lock not held)
[Phase 3] acquire lock → write the new token → release lock
```

| Return value | Meaning |
|---|---|
| `Ok(false)` | Nothing done: no session, no refresh needed, another refresh holds the gate, or the token endpoint could not be reached (`Unavailable`: the session is kept for the next tick, #3173) |
| `Ok(true)` | Refresh succeeded |
| `Err(...)` | The token endpoint refused the refresh (`Rejected` / `Declined`), or an expired token has no refresh_token (the session is discarded) |

`force_refresh()` tries to refresh immediately, regardless of `needs_refresh()`, when the token turns out to be invalid, for example on a 401 response from the server. It splits its failures like `get_access_token()`: `Rejected` / `Declined` drops and announces the session; `Unavailable` keeps it and fails the operation with `token-refresh-unavailable`, and the next 401 tries the refresh again.

---

## 5. Session restore at startup (`try_restore_session`)

```
App starts
    │
    ▼
storage.load()
    │
    ├─ None ───────────────────────────────→ Ok(false) (not signed in)
    │
    └─ Some(token)
            │
            ├─ is_expired() == false ──────→ load into memory → Ok(true)
            │
            └─ is_expired() == true
                    │
                    ├─ has refresh_token → try to refresh
                    │       ├─ success → storage.save() → update memory → Ok(true)
                    │       ├─ RefreshError::Rejected → storage.clear() → Ok(false)
                    │       └─ RefreshError::Declined / Unavailable → keep the storage → Ok(false)
                    │
                    └─ no refresh_token → storage.clear() → Ok(false)
```

Only a definitive refusal by the token endpoint (`Rejected`, see [oauth.md §2](oauth.md)) deletes
the stored token. Any other failure — no network yet at startup, a timeout, a 5xx — keeps it, so
the next startup restores the session instead of forcing a new sign-in (#3167). The refreshes of a
running session (`get_access_token` / `force_refresh` / `try_background_refresh`) never touch the
storage; they use the same classification for the in-memory token (§3, §4, #3173).

Two consequences are accepted. After an `Unavailable` restore the service stays signed out for
the rest of that run — nothing retries the restore, so the windows show it signed out while the
stored token waits for the next startup (signing in again simply overwrites it). And because the
restore runs synchronously before the first window, a network that drops packets without an answer
delays every startup by up to `TOKEN_REQUEST_TIMEOUT` (60 seconds) per expired service until it
recovers; before #3167 the first failure deleted the token, so only one startup waited.

---

## 6. Token persistence with DPAPI

### Storage file

Each `AuthService` is given `DpapiTokenStorage::with_key(<STORAGE_KEY>)` and saves to
`%APPDATA%\nextfiler\<STORAGE_KEY>.dat`. The key constants are in
[dpapi_token_storage.rs](../../../../src/infrastructure/auth/dpapi_token_storage.rs), and the
assignment to services is in [src/main.rs](../../../../src/main.rs).

| Service | `STORAGE_KEY` constant | File |
|---|---|---|
| SharePoint + OneDrive for Business | `STORAGE_KEY_MICROSOFT_BUSINESS` | `microsoft_business_token.dat` |
| OneDrive Personal (MSA) | `STORAGE_KEY_ONEDRIVE_PERSONAL` | `onedrive_personal_token.dat` |
| Google Drive | `STORAGE_KEY_GOOGLE_DRIVE` | `google_drive_token.dat` |
| Dropbox | `STORAGE_KEY_DROPBOX` | `dropbox_token.dat` |
| Box | `STORAGE_KEY_BOX` | `box_token.dat` |
| pCloud | `STORAGE_KEY_PCLOUD` | `pcloud_token.dat` |

SharePoint and OneDrive for Business can authenticate against the same Azure AD tenant, so a single
`AuthService` (that is, a single token file) is registered under both of the 2 keys of the
`AuthServices` registry. Their sign-in states therefore always match (see "Instance independence"
in [oauth.md](oauth.md)).

> `STORAGE_KEY_SHAREPOINT` (`tokens.dat`) and `STORAGE_KEY_ONEDRIVE_BUSINESS`
> (`onedrive_business_token.dat`) remain only as constants, left over from when the two services
> were handled by separate `AuthService` instances. `main.rs` does not reference them (the former is
> used only in tests, as the default key of `DpapiTokenStorage::new()`), and the current build never
> reads or writes these files.

### `client_secret` of Bring-your-own credentials

Google Drive and Box require a `client_secret` (see [oauth.md](oauth.md)). It is saved,
DPAPI-encrypted, to a file separate from the token (`DpapiSecretStore`), and is not kept in
`config.toml` in plain text once the DPAPI store holds a copy.

| Use | File |
|---|---|
| Google Drive `client_secret` | `%APPDATA%\nextfiler\google_drive_client_secret.dat` |
| Box `client_secret` | `%APPDATA%\nextfiler\box_client_secret.dat` |

At startup, `resolve_or_migrate_google_drive_secret` / `resolve_or_migrate_box_secret` read the value
in the DPAPI store first, and return a `SecretResolution { secret, strip_legacy }`.

- If DPAPI holds a value, it wins; a plain-text `client_secret` still in `config.toml` is ignored
  and removed (`strip_legacy = true`).
- If nothing is saved there and `config.toml` has a plain-text `client_secret`, it is written to
  the DPAPI store, and removed from `config.toml` **only once the store holds a copy**.
- If the write to DPAPI fails, the plain text stays in `config.toml`, is used for that session and
  shown in the settings dialog (`load_or_legacy`), is not lost by a later save
  (`legacy_secret_to_keep`), and the move is retried at the next startup.

`main.rs` clears `client_secret` and resaves the config only when `strip_legacy` is set.
`client_id` is a public identifier, so it is kept in `config.toml` in plain text.

### How the encryption works

```
AuthToken
    ↓ wrapped in Credential::Oauth
Credential
    ↓ serde_json::to_vec()
JSON bytes  {"type":"Oauth","data":{...}}
    ↓ dpapi_crypto::encrypt = CryptProtectData (CRYPTPROTECT_UI_FORBIDDEN)
DPAPI-encrypted bytes
    ↓ std::fs::write()
<STORAGE_KEY>.dat
```

Decryption goes in the reverse order (`CryptUnprotectData`). DPAPI uses the signed-in user's session key, so only the same Windows user can decrypt it.

`DpapiTokenStorage` is a typed facade over the generic credential store `DpapiCredentialStore`, and it
absorbs the difference between the `TokenStorage` trait (which handles `AuthToken` directly) and the
physical format (`Credential`). When it detects the old format (a bare `AuthToken` JSON) on load, it
performs a **lazy migration** that writes it back in the new format; the file name does not change,
so existing sign-ins are kept. For details, see [credentials.md](credentials.md).

`expires_at` is serialized as UNIX epoch seconds (`u64`) (the `system_time_serde` module).

---

## 7. Resolving the display name and organization name

| Method | Resolution order |
|---|---|
| `get_user_display()` | `user_display_name` → `user_email` → `None` |
| `get_organization_display()` | `organization_name` → the domain part of `user_email` (`.onmicrosoft.com` removed) → `"Business"` |

`get_organization_display()` is used for the heading of the Business node in the tree. Only Microsoft
Graph (`companyName`) returns `organization_name`, so for other services this effectively falls back
to the email domain.
