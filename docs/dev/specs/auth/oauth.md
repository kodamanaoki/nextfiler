# OAuth 2.0 Authentication Specification

The implementation specification of the OAuth 2.0 authorization code flow shared by all the cloud
services NextFiler supports (SharePoint / OneDrive for Business / OneDrive Personal / Google Drive /
Dropbox / Box). Only pCloud cannot use the authorization code flow, so it has a separate route, the
token (implicit) flow ([pCloud in §1](#pcloud-token-flow)). For the shared architecture, see
[overview.md](overview.md).

Implementation: [src/infrastructure/auth/oauth_token_provider.rs](../../../../src/infrastructure/auth/oauth_token_provider.rs)

`OAuthTokenProvider` does not split the implementation per service; it branches a single flow on
`AuthConfig::service_type`. There are only 6 branch points: "endpoints", "whether PKCE is used",
"whether `client_secret` is sent", "redirect port", "additional parameters of the authorization
request", and "user information endpoint". Every other step is shared by all services.

---

## 1. Authorization code flow

```
User action
    │
    ▼
[1] Generate code_verifier (32 random bytes → Base64URL)          * used only with PKCE
[2] Generate code_challenge (SHA-256(verifier) → Base64URL)       * used only with PKCE
    Generate state (32 random bytes → Base64URL)                  * separate from the verifier
[3] Start a TCP listener (random port, or a fixed port per service)
[4] Build the auth URL → open the browser with ShellExecuteW
        {authorize endpoint}
        ?client_id=...&response_type=code&redirect_uri=http://localhost:{port}
        &scope=...&state={state}[&code_challenge={challenge}&code_challenge_method=S256][&additional parameters]
[5] Wait for the callback (timeout: 120 seconds)
        GET /?code=AUTH_CODE&state=…  → state matches: return the success page, which closes the tab automatically after 1.5 seconds
                                        state is missing or differs: return the failure page (the tab is not closed)
        GET /?error=access_denied     → return the canceled page (the tab is not closed)
        GET /?error=(anything else)   → return the failure page (the tab is not closed)
        GET / (neither code nor error) → return 404 and keep listening
[6] POST to the token endpoint
        grant_type=authorization_code, client_id, scope, code, redirect_uri
        [, code_verifier][, client_secret]
[7] Fetch the user information (ignored on failure; the token is returned as it is)
[8] Return the AuthToken
```

The redirect_uri has the fixed form `http://localhost:{port}`, with the port number secured in `[3]`
filled in as it is. If the response of `[6]` contains `error`, `error: error_description` is
returned as `AppError::AuthenticationError`.

### The callback page

The HTML returned to the browser in `[5]` is built by
[oauth_callback_page.rs](../../../../src/infrastructure/auth/oauth_callback_page.rs).

**There is one page per outcome** (#1659). `interpret_callback` maps a request to a
`CallbackOutcome` (`Success` / `Denied` / `Failed`) **totally**, and the exhaustive `match` in
`response_for` returns a page for each. When the Issue was filed there was only a success page; if
the authorization code could not be extracted, `?` made an early `return` and the connection was closed
without reaching `write_all`, so **when the user refused consent, the browser showed its error
screen**. The "route that returns no answer" is eliminated by the type: if an outcome is added, the
code does not compile until its page is written.

| Outcome | Determination | Page | App side |
|---|---|---|---|
| `Success` | `code` is present and `state` matches | ✓ green; closes automatically after 1.5 seconds | Proceeds to the token exchange with the authorization code |
| `Denied` | `error=access_denied` (RFC 6749 §4.1.2.1) | ✕ gray; does not close | `AuthenticationCancelled` (`Notice` = informational toast) |
| `Failed` | `code` with a missing or different `state` (#3220), or `error` other than `access_denied` | ! red; does not close | `AuthenticationError` (`Blocking` = modal) |

A request with neither `code` nor `error` (`/favicon.ico`, a bare `/`, an unparsable request) is not
an authorization response: it gets 404 and the listener keeps accepting, so it never settles the
sign-in (`is_authorization_response`, #3218). `interpret_callback` still maps it to `Failed`, to stay
a total function.

- **A refusal is separated from a failure** because showing a blocking modal for a normal action
  that the user took of their own will is poor design. The `AppError` side had been separated by
  type from the start, but nothing produced it, so the `Notice` branch was dead.
- **On the failure side the tab is not closed automatically.** The purpose of this page is to tell
  the user what happened, so it is pointless if it disappears before it is read. Success has nothing
  to tell, so it may close.
- **The outcomes are told apart by glyph as well as color** (✓ / ✕ / !), so they can still be
  distinguished in environments where color is lost.
- **The status line is `200 OK` for every outcome.** What failed was the authorization, not HTTP,
  and even with a `4xx` the user would see the same body, so it would only add branches. `Content-Length`
  (the **byte length**; counting characters would cut off a page with multibyte text partway) and
  `Connection: close` are stated explicitly, and the end of the body is not left to the connection
  closing.
- **The details of `Failed` (the `error_description` the service returned) are not shown on the
  page.** It is an externally supplied string that cannot be translated, and showing it would not
  change the user's next step. The cause is held by the app-side notification as
  `AppError::AuthenticationError`, so the same string does not have to be shown in 2 places.
- **The wording comes from the catalog** (`auth-callback-*`), looked up with `fl!`. The locale is the
  app's language setting, and the request's `Accept-Language` is not consulted: this screen appears
  as the continuation of the user pressing "Sign in" in the app, so it is kept in the same language
  as the app. `<html lang>` also comes from the same source (`i18n::language_code`, the whole tag
  such as `zh-CN`, looked up inside `i18n::with_loader`).
- **The markup exists only in this file.** Catalog values are plain text; they do not even contain
  `<br>`, and 2 sentences are split into separate keys. The values are HTML-escaped before being
  inserted, so a `<` or `&` in a translation does not break the page (the convention "do not write
  markup in values" cannot be enforced by machine).
- `<title>` and the heading in the body look up **the same key**. With different keys, forgetting to
  translate only one would split the locale within a single page, which is exactly the state when
  #1658 was filed: the body was hard-coded Japanese and only `<title>` was English.

There are 3 guards. For the wording,
[`tests/browser_page_i18n_test.rs`](../../../../tests/browser_page_i18n_test.rs) statically checks
the whole repository that "string literals passed to the browser contain no Japanese", and
[`tests/auth_callback_page_locale_test.rs`](../../../../tests/auth_callback_page_locale_test.rs)
actually renders all 3 pages and checks them per locale. With only the former, a form that splits
the markup and the wording into separate literals would slip through.

The third checks **that the page is written to the socket**
(`every_outcome_reaches_the_browser_over_the_socket` in `oauth_token_provider`). That a page exists
and that it actually reaches the browser are separate matters, and the #1659 regression was exactly
the latter; it is not caught unless a reader is actually placed on the receiving side.
**Adding an early `return` before the write to `serve_code_connection` (the code flow's per-connection
handler) turns this test red** (confirmed by mutation on the single-connection function it replaced: the
response becomes an empty string).

### Per-service branches

| Service | authorize endpoint | token endpoint |
|---|---|---|
| SharePoint / OneDrive for Business | `https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize` | `https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token` |
| OneDrive Personal (MSA) | Same as above (`{tenant}` is fixed to `consumers`) | Same as above |
| Google Drive | `https://accounts.google.com/o/oauth2/v2/auth` | `https://oauth2.googleapis.com/token` |
| Dropbox | `https://www.dropbox.com/oauth2/authorize` | `https://api.dropboxapi.com/oauth2/token` |
| Box | `https://account.box.com/api/oauth2/authorize` | `https://api.box.com/oauth2/token` |
| pCloud | `https://my.pcloud.com/oauth2/authorize` (`response_type=token`) | **None** (token flow; the token is returned directly in the authorization response) |

`{tenant}` is the value returned by `AuthConfig::tenant_segment()` (described later). Services other
than Microsoft do not put a tenant in the URL, so `tenant_segment()` returns an empty string. A
`tenant_id` that would change the meaning of the URL is an error there, before any URL is built
(see "Validating tenant_id" below).

| Service | PKCE | `client_secret` | Redirect port | Additional parameters of the authorization request |
|---|---|---|---|---|
| SharePoint / OneDrive (Business and Personal) | Yes | Not sent | Random (port 0) | None |
| Google Drive | Yes | **Required** (BYO) | Random (port 0) | `access_type=offline` / `prompt=consent` |
| Dropbox | Yes | Not sent | **Fixed 48484** | `token_access_type=offline` |
| Box | **No** | **Required** (BYO) | **Fixed 48485** | None |
| pCloud | **No** (token flow) | Not sent (has none) | **Fixed 48486** | `response_type=token`, `state` |

- **`state`**: sent by every service. In the code flow, a `code` whose `state` is missing or differs
  is a failure that ends the sign-in (login CSRF, RFC 6749 §10.12; #3220). Box depends on this check,
  because it has no PKCE to make an injected code fail at the token exchange. A refusal or an error
  response saves nothing, so `state` is not checked for it.
- **PKCE**: whether `code_challenge` / `code_verifier` are sent. Only Box does not support it (its
  authorize endpoint defines no `code_challenge` parameter, and as a confidential client it secures
  trust with `client_secret`). The determination is `OAuthTokenProvider::uses_pkce()`.
- **`client_secret`**: added to the token request only when `AuthConfig::client_secret` is `Some`.
  It is required for Google Drive and Box, which use Bring-your-own credentials, and always `None`
  otherwise. For what happens when sign-in is started without registering it, see "Interactive
  sign-in" in [overview.md](overview.md).
- **Listening address**: the redirect URI is `http://localhost:<port>`, and Windows resolves
  `localhost` to `::1` first, so the listener binds **both** `127.0.0.1:<port>` and `[::1]:<port>`
  (`CallbackListener`). With only `127.0.0.1`, another account could listen on `[::1]` on the same
  port and receive the callback (for pCloud, the access token; #3218). If either address is already
  taken, sign-in fails before the browser is opened, and the error names the taken address. Only a
  machine without an IPv6 stack falls back to `127.0.0.1` alone. A wildcard listener (`[::]` /
  `0.0.0.0`) on the same port does not take the callback, because Windows gives a connection to the
  most specific binding (measured). For the random-port services, if the `[::1]` side of the picked
  port is taken, another ephemeral port is tried (up to 8 times).
- **Redirect port**: Dropbox and Box match the redirect_uri exactly, port included, and have no
  localhost "any port" exception, so a fixed port is used. The user must register the same URI
  (`http://localhost:48484` / `http://localhost:48485`) in each Developer Console.
- **pCloud**: it does not use the authorization code flow, because exchanging the authorization code
  (`oauth2_token`) requires `client_secret` and there is no PKCE. It runs the token flow with the
  embedded public `client_id` (next section). The redirect is matched exactly, as with Dropbox and
  Box, so the port is fixed at 48486 (the app registration's Redirect URI is `http://localhost:48486`).
- **Additional parameters**: settings to get a `refresh_token` issued. Microsoft requests it with
  the `offline_access` scope, and Google and Dropbox with query parameters (see the scope table
  later).

### Fetching the user information

`[7]` calls the per-service endpoint and fills in `user_display_name`, `user_email`, and
`organization_name` of the `AuthToken`. If the response is not 200, all 3 stay `None` and the flow continues.

| Service | Endpoint | Display name | Email | Organization name |
|---|---|---|---|---|
| All Microsoft | `GET https://graph.microsoft.com/v1.0/me?$select=displayName,mail,userPrincipalName,companyName` | `displayName` | `mail`, or `userPrincipalName` if absent | `companyName` |
| Google Drive | `GET https://www.googleapis.com/oauth2/v2/userinfo` | `name` | `email` | — |
| Dropbox | `POST https://api.dropboxapi.com/2/users/get_current_account` | `name.display_name` | `email` | — |
| Box | `GET https://api.box.com/2.0/users/me?fields=name,login` | `name` | `login` | — |
| pCloud | `GET https://{api,eapi}.pcloud.com/userinfo` (tries both hosts in turn and takes the one with `result: 0`) | — | `email` | — |

Only Microsoft Graph returns `organization_name`. For Box, `login` is the primary email address.

### pCloud token flow

`login_pcloud` (`oauth_token_provider.rs`). It has a receiver separate from the authorization code
flow's (`await_authorization_code` / `serve_code_connection`), on the same pair of loopback
addresses (`127.0.0.1:48486` and `[::1]:48486`).

1. Open `https://my.pcloud.com/oauth2/authorize?client_id=…&response_type=token&redirect_uri=http://localhost:48486&state=…` in the browser.
2. The token comes back in the **URL fragment** (`#access_token=…`) and never reaches the server. To a `GET /` with no query (right after the redirect) it returns a
   **relay page**. The page's script takes the fragment, replaces the current history entry with `/` (`history.replaceState`), and posts the fragment as the body of `POST /cb` with `fetch`, so no URL carries the token.
   Limit (#3219): the redirect URL `http://localhost:48486/#access_token=…` that pCloud navigates to stays in the browser history, because a page cannot delete history; this is a limit of the token flow (the code flow needs a `client_secret`, which cannot be embedded).
3. The authorization response is determined by the body of `POST /cb` (or at `GET /` with a query, for services that return errors in the query). `GET /cb…` is not an authorization response. Connections that are not the authorization response, such as `/favicon.ico`, are ignored and the listener keeps accepting
   (the authorization code flow does the same: it only takes `/` carrying `code` or `error` as the authorization response, answers anything else with 404, and keeps accepting, so `accept` is repeated in both flows until the authorization response arrives. The deadline is 120 seconds).
   Each connection has a 5-second read deadline (`CALLBACK_READ_TIMEOUT`, shared by both flows); a silent, timed-out or broken connection is dropped and accepting continues.
   The request is read up to the end of its headers (at most 4 KiB, `read_request`) before it is classified, since TCP may deliver the request line in pieces; a request line that does not end within the deadline is dropped, so a truncated code or token is never used. The token flow then reads the body its `Content-Length` announces (`read_request_with_body`), within the same deadline and 4 KiB; a request whose headers or body do not arrive complete (or whose body is announced beyond the limit) is dropped without being classified, so a truncated token is never saved.
4. **A token whose `state` does not match is treated as a failure** (a CSRF in which someone else sends a token to the port that is being listened on; RFC 6749 §10.12).
   A refusal (`access_denied`) or an error response saves nothing, so `state` is not checked for it.
5. The response's `hostname` (`api` / `eapi`) is not saved. The FS side decides the region per request ([pCloud specification §4](../filesystem/pcloud.md#4-region-resolution)).

### Driving from a synchronous call

`login` and `refresh` are synchronous `AuthTokenProvider` trait methods, but internally they use
asynchronous HTTP. They are also called from deep inside synchronous FS calls (a context where the
ambient runtime is not necessarily current-thread), so `tokio::task::block_in_place` (which assumes
a multi-thread runtime) cannot be used. They are driven by `block_on_dedicated`, which starts an
independent current-thread runtime on a dedicated OS thread and runs `block_on` (the same pattern as
`async_utils::block_on_async`).

---

## 2. Refresh flow

```
refresh(config, refresh_token)
    │
    ▼
POST to the token endpoint
    grant_type=refresh_token, client_id, scope, refresh_token [, client_secret]
    │
    ├─ send failure / body is not JSON ─────────────→ Err(Unavailable)
    │
    ├─ JSON has `error`
    │       ├─ status is 5xx or 429, or `error` is
    │       │  temporarily_unavailable / server_error ──────────────→ Err(Unavailable)
    │       ├─ `error` is invalid_grant ──────────────────────────────→ Err(Rejected)
    │       └─ otherwise (invalid_client, unauthorized_client, interaction_required,
    │          invalid_scope, a non-string `error`) ───────────────────→ Err(Declined)
    │
    ├─ status is not 2xx (no OAuth `error`) ────────→ Err(Unavailable)
    │
    └─ response has access_token
            │
            ├─ response has refresh_token ──→ adopt that value
            │
            └─ response has no refresh_token ──→ carry over the refresh_token from the call
```

In either case, the user information is then fetched again (ignored on failure) and a new `AuthToken` is returned.

The failure is a `RefreshError` (`domain::auth`) so that the caller can tell a dead refresh token
from an unreachable endpoint (#3167). `Rejected` is reserved for the RFC 6749 §5.2 code in
`REFRESH_REJECTION_CODES` that proves the refresh token itself dead (`invalid_grant`), and only it
deletes the stored token. A refusal of the client (`invalid_client`, `unauthorized_client`) is
`Declined`: once the client credentials are put right (a client secret not yet updated), the same
refresh token works again (#3174). `Unavailable` — a failure to
drive the request at all, a 5xx or 429, or a code in `REFRESH_TRANSIENT_CODES` — means the same
request may succeed later, and only it keeps a running session (#3173). `Declined` is any other
answer with an `error`: the stored token is kept, but a running session ends, because retrying
would fail the same way while the user was told to check the network. Before #3167 a non-2xx answer without an OAuth `error`
was read as a token with an empty access token.

PKCE is used only in the authorization code flow, so refresh does not send `code_verifier`.
`client_secret` is added only when it is `Some`, as in the authorization code flow.

> **Carrying over `refresh_token`.** Dropbox's refresh token grant does not return the
> `refresh_token` again in its response. If it were set to `None` here, the next refresh and the
> session restore at the next startup would be impossible, so when the response has none, the
> existing value is carried over as it is.

If the response has no `expires_in`, 3600 seconds is assumed (the authorization code flow does the same).

> **pCloud does not refresh.** The token flow has no refresh token (`AuthToken.refresh_token = None`)
> and the response has no expiry either, so the expiry at save time is a **provisional 1 year**
> (`PCLOUD_TOKEN_LIFETIME`). The actual expiry is decided by the server. Nothing can renew the
> token, so the session ends in one of two ways, and either way the user signs in again:
>
> - **The provisional expiry passes.** The 10-minute refresh margin does not apply to it:
>   `get_access_token` hands it out until it actually expires, then drops it from memory and
>   announces the lost session once through the session-lost listener (#3162); the background
>   refresh keeps it until then too, then drops it and reports `error-detail-no-refresh-token`
>   once (#3142). Whichever route drops it first is the only one that reports it. The stored token
>   is left in place, and the restore at a later startup clears it (expired, no refresh token; the
>   next startup, unless another instance holds the storage then).
>   See [overview.md §3](overview.md#3-authservice-token-acquisition-flow),
>   [§4](overview.md#4-background-refresh-try_background_refresh) and
>   [§5](overview.md#5-session-restore-at-startup-try_restore_session).
> - **The server refuses it first** — the request ends in `AppError::Unauthorized`: `result: 2094`
>   (invalid), `1000` (log in required), `2095` (the app's access revoked; measured 2026-11-22, not
>   2094) or a 401. While the token's region is unresolved, a 2094 / 1000 only moves the request
>   to the other host, and the session goes on if that host accepts it; only the final result
>   counts ([pCloud specification §4](../filesystem/pcloud.md#4-region-resolution)). The file
>   system reports the token it sent to
>   `AuthService::reject_unrenewable`, which drops it, clears the stored token while the storage
>   still holds it, and announces the lost session once (#3187; see
>   [overview.md §4](overview.md#4-background-refresh-try_background_refresh)).

---

## 3. Microsoft-specific specification

### ServiceType and tenant_segment

```
ServiceType::SharePoint        → tenant_segment() = tenant_id (e.g. "contoso")
ServiceType::OneDriveBusiness  → tenant_segment() = tenant_id
ServiceType::OneDrivePersonal  → tenant_segment() = "consumers" (fixed)
ServiceType::GoogleDrive       → tenant_segment() = ""  (does not appear in the endpoint)
ServiceType::Dropbox           → tenant_segment() = ""  (same as above)
ServiceType::Box               → tenant_segment() = ""  (same as above)
ServiceType::PCloud            → tenant_segment() = ""  (same as above)
```

Personal (MSA) ignores the `tenant_id` in the config file and always uses the `consumers` endpoint.

### Validating tenant_id

`tenant_segment()` returns `Result`: for SharePoint and OneDrive for Business it accepts `tenant_id`
only when it is made of ASCII letters, digits, `-` and `.`, and is not made of dots alone
(`is_valid_tenant_id` in [src/domain/auth.rs](../../../../src/domain/auth.rs), #3298). Real tenant
ids — GUIDs, domain names, `common` / `organizations` / `consumers` — all have that form. Anything
else would change the URL: `/` adds a path segment, `?` and `#` move the rest of the request into a
query or a fragment, and a `.` / `..` segment is removed by URL parsing (so encoding alone does not
help). Both the authorize and the token URL are built from this one check.

A refused value is an `AuthenticationError` with `error-detail-tenant-id-invalid`, naming the config
key (`[sharepoint] tenant_id`; `[onedrive] tenant_id` for an OneDrive for Business config). It does
**not** fall back to `common`: that would sign in under a different tenant scope than the one
configured. The sign-in stops before the browser is opened. A refresh under such a value is
`RefreshError::Declined` without sending a request, so the running session ends but the stored
sign-in stays for when the setting is put right.

### Resolving tenant_id and the shipped default

`tenant_id` is an **environment-dependent value** (the GUID of a specific tenant), and it is not
embedded in the source defaults or the shipped settings. When `config.toml` has no `tenant_id`, or it
is an empty string or only whitespace, it falls back to `DEFAULT_TENANT_ID = "common"`
(`resolve_tenant_id` in [src/domain/auth.rs](../../../../src/domain/auth.rs)) and works with the
multi-tenant `common` endpoint. Even if `tenant_id = ""` is left behind after a former tenant GUID
was erased, it does not turn into a broken endpoint.

Only when you want to pin a specific tenant, state `tenant_id` explicitly in `[sharepoint]` of
`config.toml`. SharePoint and OneDrive for Business authenticate against the same Azure AD tenant,
so `main.rs` shares the single AuthService built from `config.sharepoint` between both services
([from_microsoft_business_config](../../../../src/domain/auth.rs)). The tenant of OneDrive for
Business is therefore also decided by `[sharepoint].tenant_id`, and `[onedrive].tenant_id` is not
used on the real route. OneDrive Personal (MSA) fixes the tenant to `consumers`, as described above.

`client_id`, on the other hand, is a public identifier and may be embedded: the Microsoft services
fall back to `DEFAULT_CLIENT_ID` when it is unset, an empty string, or only whitespace
(`resolve_client_id`). Google Drive, Box, and Dropbox use the BYO method, so they do not fall back to
`DEFAULT_CLIENT_ID` (Microsoft's app registration GUID); when it is unset, an empty string, or only
whitespace, they are treated as "not configured" (`is_ready()` is `false`). Dropbox has no secret
(PKCE), so `is_ready()` looks only at `client_id`. NextFiler does not bundle an app key for Dropbox.
Dropbox used to fall back to `DEFAULT_CLIENT_ID` as well, but Dropbox rejects it with
`unknown_client_id` (#2821, measured on 2026-10-27).

---

## 4. Scopes

| Service | Scope constant | Contents |
|---|---|---|
| Microsoft Business (unified) | `MICROSOFT_BUSINESS_SCOPES` | `Files.ReadWrite` / `Files.ReadWrite.All` / `Sites.ReadWrite.All` / `User.Read` / `offline_access` |
| OneDrive Personal | `ONEDRIVE_PERSONAL_SCOPES` | `Files.ReadWrite` / `User.Read` / `offline_access` |
| Google Drive | `GOOGLE_DRIVE_SCOPES` | `drive` / `userinfo.email` / `userinfo.profile` under `https://www.googleapis.com/auth/` |
| Dropbox | `DROPBOX_SCOPES` | `files.content.read` / `files.content.write` / `files.metadata.read` / `sharing.read` (resolving shared links, #1806) |
| Box | `BOX_SCOPES` | `root_readwrite` |

The Microsoft services request `User.Read` (fetching the user information) and `offline_access`
(issuing `refresh_token`). The counterpart of `offline_access` is requested by Google with the
`access_type=offline` query parameter and by Dropbox with `token_access_type=offline`. Box does not
explicitly request a `refresh_token`, either by scope or by parameter. For fetching the user
information, Google needs the `userinfo.*` scopes, whereas for Dropbox and Box it is covered by the
scopes above (Box's `root_readwrite` is read and write access to everything of the authenticated user).

> `SHAREPOINT_SCOPES` (`Files.ReadWrite` / `Sites.ReadWrite.All` / `User.Read` / `offline_access`) and
> `ONEDRIVE_BUSINESS_SCOPES` (`Files.ReadWrite` / `Files.ReadWrite.All` / `User.Read` /
> `offline_access`) are definitions from when SharePoint and OneDrive for Business were handled by
> separate `AuthService` instances. Their producers, `from_sharepoint_config` and
> `from_onedrive_business_config`, are not called from `main.rs`, and the current real route always
> requests the unified scopes (`MICROSOFT_BUSINESS_SCOPES`).

If `offline_access` is dropped for a Microsoft service, no `refresh_token` is issued,
`AuthToken.refresh_token` becomes `None`, and restoring the session becomes impossible.

---

## 5. Instance independence

`AuthService` has an instance per service, and tokens are managed in independent files.
Signing in to Google Drive does not affect the Dropbox session.

The exception is SharePoint and OneDrive for Business, which can authenticate against the same
Azure AD tenant, so a **single `AuthService` instance** is registered under both of the 2 keys of
the `AuthServices` registry. They share a single sign-in and a single token file, and their sign-in
states always match.

For the list of storage files, see "Token persistence with DPAPI" in [overview.md](overview.md).
For the steps to add a service, see
[cloud_storage_providers.md](../../development/cloud_storage_providers.md).
