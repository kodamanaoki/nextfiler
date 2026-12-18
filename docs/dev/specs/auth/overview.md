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
    ├─ no refresh_token (pCloud; Microsoft without offline_access) — the margin does not apply (#3162)
    │       ├─ not expired yet ───────────────→ Ok(access_token)
    │       └─ expired → current_token = None (the storage is kept; the restore clears it)
    │                  → announce the lost session (unless another route dropped it first)
    │                  → Err(no-refresh-token) <- sign-in required again
    │
    ├─ needs_refresh() == false ──────────────→ Ok(access_token)
    │
    └─ needs_refresh() == true
            │
            └─ has refresh_token
                    │
                    ├─ refresh succeeded → storage.save() (continues even if it fails)
                    │                    → update memory → Ok(new_access_token)
                    │
                    ├─ RefreshError::Rejected → current_token = None
                    │                         → storage.clear() if it still holds that refresh token
                    ├─ RefreshError::Declined → current_token = None (the storage is kept)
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
`TOKEN_REQUEST_TIMEOUT` in turn. When the failed request waited for an answer (`SLOW_UNAVAILABLE`,
5 seconds or more), a call that starts within `UNAVAILABLE_RETRY_AFTER` (60 seconds) of the
failure returns it too (#3164): one operation calls the API several times in a row, and each call
would otherwise wait out the timeout again. A failure that came back at once is not reused, and
the first on-demand call past the interval tries the network again; the background refresh is
never held back.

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
| `Err(...)` | The token endpoint refused the refresh (`Rejected`: the session is discarded and the stored token cleared, #3174; `Declined`: the session is discarded, the stored token kept), or an expired token has no refresh_token (the session is discarded) |

`force_refresh(sent)` tries to refresh immediately, regardless of `needs_refresh()`, when the token turns out to be invalid, for example on a 401 response from the server. It splits its failures like `get_access_token()`: `Rejected` / `Declined` drops and announces the session (`Rejected` also clears the stored token); `Unavailable` keeps it and fails the operation with `token-refresh-unavailable`, and the next 401 tries the refresh again (after `UNAVAILABLE_RETRY_AFTER` if the failed request waited for an answer). A token **without a refresh token** cannot be renewed, so the 401 means it is dead: `force_refresh(sent)` — told the access token the refused request carried — drops it, clears the stored token while the storage still holds it, announces the lost session once, and returns `no-refresh-token` (#3187). If a new sign-in replaced that token meanwhile, nothing is dropped and the new token is returned for the retry.

A file system whose server refuses a token outright — pCloud's `result: 2094` / `1000` / `2095` (the app's access revoked) or a 401; pCloud tokens never have a refresh token — reports the token it sent to `AuthService::reject_unrenewable`. It drops the session the same way, only if that token is still the current one and has no refresh token, so a new sign-in that landed meanwhile and a token with a refresh token are left alone; a second operation refused with the same token finds it gone and announces nothing (#3187).

---

## 5. Session restore at startup (`try_restore_session`)

```
App starts
    │
    ▼
storage.load()
    │
    ├─ None ───────────────────────────────────────→ Ok(false) (not signed in)
    │
    └─ Some(token)
            │
            ├─ not expired, or expired with a refresh_token → load into memory → Ok(true)
            │
            └─ expired with no refresh_token ──────→ storage.clear() → Ok(false)
```

The restore **never contacts the token endpoint** (#3174). An expired token with a refresh token
is loaded as it is and counts as a held session (`is_authenticated()`), so the file systems are
created and the windows show the service signed in from the first window on. The first operation
that needs a token (§3) or the next tick of the background refresh (§4) renews it, with the same
handling as any running session: a network failure keeps it and the next try renews it; a definitive
refusal (`Rejected`, see [oauth.md §2](oauth.md)) drops it, clears the stored token, and announces
the lost session to the windows; a `Declined` refresh drops and announces it but keeps the stored
token.

A refusal clears the storage **only while it still holds the refused refresh token**. The storage
is shared by every instance, and another one may have refreshed first and stored a token that
works — with a single-use refresh token (Box), that refresh is exactly what gets this one's
refused. The check and the clear (`TokenStorage::clear_if`) run under a named mutex
per storage key that every write takes too (a save, a clear, the write-back of the legacy-format
migration), so across processes a token another instance stores is either cleared before it lands
(and then lands) or seen by the check and kept. Within one process every change of a service's
token runs in one order for memory and storage (`AuthService::storage_writes`), and the token lock
that the UI thread reads (`is_authenticated` when a menu opens) is never held across a storage
call, so a refresh waiting on the storage does not freeze the windows. The restore at startup does
not wait either: a load leaves the legacy-format migration for a later load while another instance
holds the lock, and the clear of a dead token (expired, no refresh token) is left for a later
startup (`TokenStorage::clear_if_unlocked`). The sign-out and the change of OAuth credentials do
not wait for it either (#3181): `AuthService::logout` drops the in-memory session at once — every
window reads the service as signed out from then on — and clears the storage on a worker, in the
same order as every other change (`storage_writes`). The clear is skipped when a sign-in has
landed meanwhile, since the storage then holds that sign-in; a sign-in that was already under way
when the sign-out came (a credentials change in another window while it saves) gives up instead
(`AppError::AuthenticationCancelled`), and the clear removes what it saved. The exit, after the
last window has closed, waits up to two seconds for clears still running
(`AuthServices::wait_for_sign_out_clears`): a clear normally takes milliseconds, and only one
behind an instance that holds the lock without end is cut short. Then the exit records the
signed-out session in `<key>.signed_out` next to the token file — the SHA-256 of the access tokens
the sign-outs dropped and of the one the file holds then (what the stuck clear would have
removed: a refresh updates memory before its save, and after a `Declined` refresh memory is empty
while the file keeps the sign-in), written without the lock, for every service. A stored token of
a session begun after the sign-out (a later sign-in or its refresh, noted before each save) is
left out of it, and nothing is recorded when the clears given up on have finished by the time the
file is read (it then holds what came after them, perhaps another instance's sign-in). A clear
marks itself finished inside the lock, right after deleting the file
(`TokenStorage::clear_and_then`), so while it is still unfinished no other instance can have
saved since — and the restore at the next startup leaves a stored token named there
out and clears it without waiting (`TokenStorage::is_signed_out`). A token another instance
stored since (its refresh, or a new sign-in) carries another access token, so it is restored, and
the stale record is dropped. Only `invalid_grant` is such a refusal: a refusal of the client (`invalid_client`,
`unauthorized_client`) is `Declined` and keeps the stored token, since the same refresh token
works once the client credentials are put right (see [oauth.md §2](oauth.md)).

Before #3174 the restore refreshed an expired token itself, synchronously on the main thread before
the first window and one service after another. A network that dropped packets without an answer
held every startup for up to `TOKEN_REQUEST_TIMEOUT` (60 seconds) per expired service, and a
refresh that could not reach the endpoint left the service signed out for the rest of the run with
nothing to retry it (#3167 had made it keep the stored token for the next startup).

The cost accepted instead: a stored token whose refresh token the server has already revoked
(changed password, removed app access) shows the service signed in at startup until its first
refresh; that refresh is refused, the windows fall back to signed out through the lost-session
announcement (#3151), and the stored token is cleared so the next startup does not repeat it. A
refusal forced by the debug flag `NEXTFILER_DEBUG_FAIL_TOKEN_REFRESH_FLAG` drops only the in-memory
token and keeps the storage. The flag's content `due` forces a real on-demand refresh instead, and
`NEXTFILER_DEBUG_TOKEN_REFRESH_URL` sends every refresh exchange to another endpoint, so a refresh
with no answer can be checked on a real machine. That endpoint must be a loopback URL, gets a
dummy refresh token and no client secret, and whatever it answers is read as `Unavailable`, so it
never replaces or clears the stored sign-in (#3164; see
[async_message_flow.md](../../architecture/async_message_flow.md)).

---

## 6. Token persistence with DPAPI

### Storage file

Each `AuthService` is given `DpapiTokenStorage::with_key(<STORAGE_KEY>)` and saves to
`%APPDATA%\nextfiler\<STORAGE_KEY>.dat`. That folder can be replaced per launch with
`NEXTFILER_USER_DATA_DIR`; the token-storage mutex is then named
`Local\NextFiler.TokenStorage.<id>.<key>` with the folder's identifier (rules in
[credentials.md](credentials.md) §2). The key constants are in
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
