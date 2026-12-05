# Seafile Specification

How NextFiler browses and changes the libraries of a Seafile server through its Web API, over HTTPS
or plain HTTP (#2537). The implementation is `src/infrastructure/seafile_filesystem.rs` and
`seafile_filesystem/`. Like WebDAV and S3 it is **not** built on the REST cloud base (#689) nor on
the connection file system base (#890): it implements `FileSystem`, `WritableFileSystem` and
`WebOpenableFileSystem` directly on an asynchronous `reqwest` client, because the REST cloud base
presupposes OAuth while Seafile hands out one fixed API token per user in exchange for a user name
and password, and the connection base is synchronous and free of Tokio by design
([FS Implementation Requirements](../../development/filesystem_requirements.md#seafile-2537-mapping)).
The connect dialog is `src/presentation/dialogs/seafile_connect_dialog.rs` and the connection flow
is `src/presentation/dialogs/connect_flow.rs`.

> [!IMPORTANT]
> Five things set Seafile apart from the other connection file systems.
>
> 1. **A library is addressed by its ID, not its name.** The path is `/<repo_id>/<path inside the
>    library>`, because two libraries with the same name can be listed side by side. The name is
>    only for display ([§2](#2-addresses-and-endpoint-identity), [§9.2](#92-libraries)).
> 2. **The server never refuses a name that is taken.** Creating, renaming, copying and moving
>    succeed under another name such as `x (1)`. NextFiler checks the destination first and treats
>    a name that comes back different as a conflict, not a success ([§9.3](#93-the-server-renames-on-a-conflict)).
> 3. **Only the API token is saved.** The password is exchanged for the token at sign-in and then
>    dropped; the token survives two-factor authentication. Deleting a connection does not revoke the
>    token on the server ([§4](#4-authentication), [§6](#6-what-is-saved)).
> 4. **Encrypted libraries are refused.** Listing a locked encrypted library answers `200` with an
>    empty list, which would look like an empty folder; NextFiler stops before that request
>    ([§9.2](#92-libraries)).
> 5. **A download link works once.** Every read asks for a fresh link, and a failed read is not
>    retried ([§9.6](#96-reading)).

"Measured" in this document means observed against Seafile CE 13.0.28 running in Docker during
#2537 and recorded in the code; CI re-measures none of it ([§11](#11-server-compatibility)). The
user-facing description is in [Cloud Storage and Network Setup](../../../user/cloud-setup.md#seafile).

---

## 1. Structure

```
Presentation
  SeafileConnectDialog         server / port / user name / password / 2FA code / HTTPS / save
  ConnectFlow::connect_seafile dialog → sign-in (token) → register; reopens the dialog on a rejection or a code request
  ConnectionsDialog            Manage Connections: New / Edit / Disconnect / Delete (#1329)

Application
  SeafileSchemeProvider        resolves VirtualPath::Seafile to the holder's file system

Domain
  VirtualPath::Seafile         host / port / user (sign-in name) / path / secure
  Credential::ApiToken         sign-in name / API token

Infrastructure
  SeafileConnections           one per process: sign-in, registration, resolve, ConnectionRegistry
  SeafileFileSystem            FileSystem / WritableFileSystem / WebOpenableFileSystem; library info cache
  SeafileClient                endpoint, token, one method per Web API call, retirement
  path                         /<repo_id>/<path> ↔ (repo_id, path inside the library) (no HTTP)
  transfer                     download reader and SeafileWriter (multipart upload)
  error                        HTTP status, error body and reqwest error → AppError
  repository                   profile JSON + DPAPI token file
```

No crate was added for Seafile: the client uses `reqwest` (`json`, `form`, `multipart`, `stream`) and
`serde_json`, the same HTTP stack as WebDAV, S3 and the cloud file systems. `hex` encodes the user
name into the profile ([§2](#2-addresses-and-endpoint-identity)) and `chrono` parses ISO 8601 times.

---

## 2. Addresses and endpoint identity

```
seafile://<user>@<host>:<port>/<repo_id>/<path>          HTTPS
seafilehttp://<user>@<host>:<port>/<repo_id>/<path>      plain HTTP
```

`VirtualPath::Seafile { host, port, user, path, secure }` (see
[Virtual paths](../../architecture/virtual_path.md) and
[Path Handling §2.8](path_handling.md#28-sftp--ftp--webdav--s3--seafile-connection-servers)).
**`seafile://` is HTTPS and `seafilehttp://` is plain HTTP**, the same assignment as S3 and the
reverse of FTP and WebDAV. `parse_seafile` follows the rules of the other connection schemes: the
default port is 443 for `seafile://` and 80 for `seafilehttp://`, a `:port` that is not a number is
silently replaced by the default, `user@` and the path are optional, and the path is
percent-decoded per segment. The user is a sign-in name, normally an email address, so **the last
`@` of the authority ends the user**: `tester@example.com@seafile.example.com` is the user
`tester@example.com` on `seafile.example.com`. The user is not percent-decoded. The bracketed IPv6
form is not supported by the parser.

**The path is `/<repo_id>/<path inside the library>`** (`path::parse_location`):

| Boundary path | `SeafileLocation` | Shown as |
| --- | --- | --- |
| `/` | `Root` | the list of libraries |
| `/<repo_id>` | `Library { repo_id }` | a library, as a folder named after the library |
| `/<repo_id>/a/b` | `Item { repo_id, path: "/a/b" }` | an item inside the library |

The file system receives this path as `VirtualPath::fs_boundary_path()`; a canonical URL passed
instead is a caller bug, caught by `debug_assert_server_path` in debug builds. `\` is turned into
`/` before the path is split, so a name that contains `\` cannot be addressed
([§9.10](#910-names)).

The address bar shows the repo_id, while the row name and the tab caption show the library name
(`get_display_name`, [§9.2](#92-libraries)). Address-bar completion works only inside a library,
because a name typed under `/` is not a repo_id ([Address Bar](../ui/address_bar.md)).

**An endpoint is `(scheme, host, port, user)`** (`endpoint_profile`, the single source of the
identity). The user is part of it so that one server can be used by several accounts at once.
Consequences:

- `seafile://h:443` and `seafilehttp://h:443` are two endpoints.
- The profile carries the user twice: raw in `username` (for display and for matching in
  `resolve`) and **encoded in `path`** as `u` followed by the lower-case hex of its UTF-8 bytes.
  `ConnectionProfile::credential_key` is built from `scheme`, `host`, `port` and `path`, and turns
  every character other than letters, digits and `-` into `_`; the raw user would make
  `john.doe@corp`, `john_doe@corp` and `john+doe@corp` one key, so one account's sign-in would
  overwrite another's token and `resolve` would return the other person's file system. The key of
  `a@example.com` on `seafile.example.com:443` is
  `seafile_seafile_example_com_p443_u61406578616d706c652e636f6d`.
- An address **without** a user resolves to the endpoint's saved connection if there is exactly one.
  With two or more it is `ConnectionAmbiguous`; NextFiler never picks one silently
  ([§3.3](#33-after-a-restart)).

The password and the token are never part of an address.

---

## 3. Connecting

### 3.1 Entry points

All entry points end in `ConnectFlow::connect_seafile`:

| Entry point | Route | Initial values in the dialog |
| --- | --- | --- |
| *Network > Connect to Seafile...* and the command palette (`seafile-connect`) | `IDM_NET_SEAFILE_CONNECT` → `NetworkHandler` posts `ModalDialogKind::SeafileConnect` → `open_seafile_connect` | none: port 443, *Use HTTPS* on, *Save credentials* on |
| A `seafile://` or `seafilehttp://` address typed in the address bar (`handle_return_key`) or in the go-to dialog (`open_goto`), for an endpoint that `SeafileConnections::resolve` cannot resolve | `KeyboardHandler::connect_dialog_for` (#2720) → `ModalDialogKind::SeafileConnect` → `open_seafile_connect` | host, port and user from the address; *Use HTTPS* follows the scheme |
| *Manage Connections > New > Seafile...* and *Edit* | `ConnectFlow::connect` (`ConnectionKind::Seafile`) | *Edit*: host, port, user and *Use HTTPS* of the saved profile |

How these were counted: `ModalDialogKind::SeafileConnect` is built at `NetworkHandler`
(`command_handler/network.rs`) and at `KeyboardHandler::connect_dialog_for`
(`keyboard/navigation.rs`) and consumed in one place, the `Kind::SeafileConnect` arm of the
modal-dialog dispatcher (`app_messages.rs`); production code only — the other matches are the unit
test of `connect_dialog_for` and the name table of `src/tests/modal_pump.rs`.
`ConnectFlow::connect_seafile` has two callers, `open_seafile_connect` and `ConnectFlow::connect`,
and `SeafileConnectDialog::show` has one, `connect_seafile`.

`connect_dialog_for` does not look at the kind of resolve error: `ConnectionNotRegistered` and
`ConnectionAmbiguous` both open the dialog, the latter with an empty user name. **The path of the
typed address is not used**: after the connection the pane opens the library list, not the library
or folder that was typed ([§3.2](#32-flow)). The dialog never fills in the password.

### 3.2 Flow

`ConnectFlow::connect_seafile`:

1. `SeafileConnectDialog` collects the server, port, user name, password, two-factor code,
   *Use HTTPS (recommended)* and *Save credentials* (`validate_and_collect`):
   - **Server** (`normalize_host`): trimmed; a scheme and anything after the first `/` are dropped,
     so a pasted URL works. The dropped scheme does not set *Use HTTPS*; only the check box decides.
     A trailing `:port` is dropped from the host and taken as the port (`extract_port`) when the
     port box is empty or still holds the default of the scheme. A port the user typed wins. An empty
     server is rejected.
   - **Port**: `0`, values above 65535 and text are rejected. Switching *Use HTTPS* moves the port
     between 443 and 80 only while the box still holds the old default (`sync_default_port`).
   - **User name**: trimmed, must not be empty. **Password**: kept as typed (spaces included),
     must not be empty. **Two-factor code**: trimmed; empty means "not sent".
   - With *Use HTTPS* off, a warning that plain HTTP is not encrypted is shown.
   - There is no start path: a connection always opens the library list.
2. **Sign-in** — `SeafileConnections::login` builds a client without a token and calls
   `auth_token` ([§4](#4-authentication)):
   - a token: continue;
   - **a code is required** (`LoginOutcome::OtpRequired`): *Seafile Connection Error* says the
     account uses two-factor authentication, and the dialog reopens with the server, port, user,
     *Use HTTPS*, *Save credentials* **and the password** kept, the focus on the code field;
   - **rejected** (`AuthenticationError` — a wrong password or a wrong code): the error is shown and
     the dialog reopens with everything kept except the password and the two-factor code;
   - any other failure (no connection, a redirect, an unexpected response): the error is shown and
     the flow ends.

   *Cancel* in the dialog ends the flow at any round. The password is not passed beyond `login`.
3. `register` saves the profile, saves or deletes the token ([§6](#6-what-is-saved)), builds the file
   system and caches it under the credential key. It does not connect. A token that was just issued
   is known to be valid, so `probe_auth` (a `ping` with the token) is not called by the flow. If the
   endpoint is already cached with the same registration (user name and token), the cached file
   system is kept: the token is one per user, so signing in again changes nothing, and replacing it
   would make a job holding the old instance fail. Otherwise the old instance is replaced and
   retired (#2885).
4. The pane navigates to `seafile://<user>@host:port/` (the library list).

Errors in step 2 and 3 are shown as *Seafile Connection Error* (`seafile-connect-error-title`) with
*Failed to connect: …* and the localized error.

### 3.3 After a restart

`SeafileConnections::resolve(host, port, user, secure)` returns the cached file system, or builds
one from the saved profile and token:

- With a user in the address, the cache is looked up by that endpoint first.
- Then the saved profiles of `(scheme, host, port)` — and the user, when the address has one — are
  filtered (`select_profile`): one match is used, none is `ConnectionNotRegistered`, several are
  `ConnectionAmbiguous`. The cache of the chosen profile is checked before a new file system is
  built, so resolving the same address twice gives the same instance.
- No token can be read — it was not saved, DPAPI could not decrypt it, or the saved credential is not
  an `ApiToken`: `ConnectionNotRegistered`, and an address typed by the user leads to the dialog
  ([§3.1](#31-entry-points)).

Building the file system does not contact the server. A token revoked on the server is noticed at
the first request, as `AuthenticationError` ([§8.2](#82-errors)); NextFiler does not sign in again
by itself, because it has no password.

---

## 4. Authentication

`SeafileClient::auth_token` sends `POST /api2/auth-token/` with the form fields `username` and
`password`, without `Authorization` even if the client already has a token. A two-factor code, when
given, goes in the request header `X-SEAFILE-OTP`.

| Response (measured) | Result |
| --- | --- |
| `200` `{"token": "<40 hex>"}` | `AuthTokenOutcome::Token` |
| `400` with the response header `X-Seafile-OTP: required`, **no code sent** (`Two factor auth token is missing.`) | `OtpRequired` |
| `400` with `X-Seafile-OTP: required`, **a code sent** (`Two factor auth token is invalid.`) | `Rejected` — a wrong code |
| `400` without the header (`{"non_field_errors": ["Unable to login with provided credentials."]}`) | `Rejected` — a wrong user name or password |
| a `200` without `token`, or any other status | an error ([§8.2](#82-errors)) |

**A wrong code carries the same header as a request for one**, so the two are told apart by whether
a code was sent. Reading the header alone would turn a wrong code into another request for a code:
the dialog would reopen without ever saying the code was wrong. A code sent for an account without
two-factor authentication is ignored by the server (`200`).

The token is **one per user and the same at every sign-in** (measured). It is what makes saving
only the token work: an account with two-factor authentication cannot sign in again with the
password alone, but the token keeps working until it is revoked on the server.

Every other request goes to the origin (`/api2/…`, `/api/v2.1/…`) with
`Authorization: Token <token>` (`SeafileClient::api`). **The upload and download links
(`/seafhttp/…`) get no `Authorization`** (`link_request`): the link carries its own access token in
the URL, it works without the header (measured), and a link may point at another host, which must not
receive the API token.

---

## 5. HTTPS and redirects

`seafile://` uses the shared HTTP client (`http_client::builder`: `reqwest` with rustls and the
aws-lc-rs provider, `http_client::crypto_provider`) and its **normal certificate verification** against the Windows certificate store.
There is no fingerprint TOFU as in FTPS and WebDAV, no certificate prompt and no certificate record.
**A server whose certificate Windows does not trust cannot be used over `seafile://`**; a
self-signed development server is reached over `seafilehttp://`.

The origin is `https://host` or `http://host:port`; **the default port of the scheme is left out**
(`SeafileEndpoint::origin`), so the URLs Seafile builds from the `Host` header agree with the ones
NextFiler sends. `origin` puts an IPv6 literal in brackets, but no entry point can deliver one: the
address parser and the dialog's server field both split the port at the last `:`.

**Redirects are not followed** (`Policy::none()`). Following a `301` or `302` would turn a `POST`
into a `GET` and lose the operation silently, and a redirect from `http` to `https` means the
connection points at the wrong place. A redirect is reported as an error with its status.

Seafile served under a sub-path (`SITE_ROOT`, for example `https://host/seafile/`) is not supported:
the origin has no path, and the API is always requested at `/api2/` and `/api/v2.1/`.

---

## 6. What is saved

`repository::SeafileConnectionRepository` delegates to the shared stores described in
[Credentials](../auth/credentials.md).

| File | Contents | Protection |
| --- | --- | --- |
| `%APPDATA%\nextfiler\connections\seafile.json` | the profiles of both schemes: scheme (`seafile` / `seafilehttp`), host, port, user (raw as `username`, encoded as `path`), credential kind (`ApiToken`) | none (no secret) |
| `%APPDATA%\nextfiler\<credential key>.dat` | `Credential::ApiToken { username, token }` | DPAPI, tied to the Windows account |

**The password is never saved**, in either file. The browsing position and the library list are not
saved.

*Save credentials* is a statement of state: clearing it **deletes** an existing `.dat`
(`register`), so an edit that clears the box does not keep reconnecting with the old token after a
restart.

*Disconnect* in Manage Connections (`ConnectionRegistry::disconnect`) removes the file system from
the cache and **retires** it. *Delete* (`forget`) disconnects, deletes the token file and only then
the profile; if deleting the token file fails, the profile stays so the user can try again.

**Neither revokes the token on the server.** The token is shared by every client the user signs in
with (the desktop sync client, SeaDrive, the mobile apps), so revoking it would sign all of them
out. A user who wants it revoked does so in Seafile's web interface.

**Retirement (#1593).** `SeafileClient::retire` sets a flag that every request checks before it is
built (`api`, `link_request`, `auth_token`), so every later request — streamed transfers included —
fails with `FileSystemRetired("seafile://host:port")` (no user and no token in the text). The client
holds the token, so removing it from the cache alone would let a tab or a running job keep using it.
A request already on the wire is not cut.

---

## 7. Threads

As for WebDAV ([WebDAV §7](webdav.md#7-threads)) and S3: every call goes through `block_on_async`;
the file system owns no runtime, no pool and no thread, and HTTP connections are reused by the
`reqwest` client. Calls from the UI thread — the sign-in of the connect flow, `get_item` on
navigation — block it for as long as the server takes, up to the limits of
[§8.1](#81-time-limits) per request.

Streamed transfers each run on their own thread with their own current-thread runtime:

- **Download** (`transfer::open_reader` → `spawn_streaming_download`, shared with WebDAV, S3 and the
  cloud file systems): the thread fetches the link, checks the status **before returning**, so an
  error body is never delivered as file content (#1864), then hands chunks to the reader.
- **Upload** (`SeafileWriter::start` → `upload`): `write` sends each buffer to the upload thread over
  a bounded channel of 4 chunks, blocking when it is full, so a slow server slows the writer.
  `flush` completes the body and waits for the result; **the server's verdict is only known there**
  ([§9.5](#95-writing)).

---

## 8. Time limits and errors

### 8.1 Time limits

| Limit | Value | Applies to |
| --- | --- | --- |
| Connect timeout | 20 s (`CONNECT_TIMEOUT`) | establishing a connection, for every client: sign-in and file system |
| Read timeout | 30 s (`READ_TIMEOUT`) | silence while waiting for or reading a response |
| Whole request | none | — |

A large transfer that keeps moving is never cut off. **A failed request is never retried**, except
the connection attempts that `http_client::builder` retries when Windows runs out of local ports
(#1692). A download link cannot be used twice and a streamed body cannot be resent.

### 8.2 Errors

Seafile's error body has a different shape per layer (measured):

| Body | Comes from |
| --- | --- |
| `{"error_msg": "Library <id> not found."}` | most API errors |
| `{"detail": "Invalid token"}` | the authentication layer (Django REST framework) |
| `{"non_field_errors": ["Unable to login with provided credentials."]}` | a failed sign-in |

`error::extract_message` reads `error_msg`, then `detail`, then `error`, then joins
`non_field_errors` with `; `. A body that is not JSON (an HTML page from a proxy) is not carried.
The message is `<context>: HTTP <status>: <message>`, the context being the method and the path,
for example `GET /api2/repos/`.

**The kind of error is decided by the status, not the text**, because the wording changes with the
server's version and language (`map_error_response`):

| Status | Becomes |
| --- | --- |
| `401`, `407` | `AuthenticationError` — includes a token revoked on the server |
| `403` | `PermissionDenied` — a read-only share, and an expired download link |
| `404`, `410` | `PathNotFound` — the only result `try_exists` reads as "absent" |
| `400` whose message contains `name invalid` | `InvalidFileName` — for example a new name containing `/` |
| `443` (Seafile's own status for an exceeded quota) | `Io` (other), with the `error-detail-seafile-quota` sentence |
| anything else, a redirect and other `400`s included | `Io` (other), with `HTTP <status>` |

The only text that is read is `name invalid`, because within one `400` it is the only thing that
says the name is the problem.

A successful status with an unexpected body — invalid JSON, a missing `obj_name` or `token`, a
link that is not a string — is `Io` (other) with the `error-detail-server-response-invalid`
sentence.

`error::map_reqwest_error` (no response at all): a timeout is `Io(TimedOut)`, a connect-stage
failure is `Io(ConnectionRefused)`, and anything else is `Io(Other)`. A failed TLS handshake is a
connect-stage error in `reqwest`, so a wrong scheme, a refused certificate and a server that is down
all reach the user as the same connection error.

Streamed transfers cannot return an `AppError`: both the download check and the upload response use
`to_io_error`, which keeps the `AppError` message as the text and maps the kind to
`PermissionDenied` (permission and authentication), `NotFound` or `Other`. A failure to send the
upload at all is `Other`.

**An encrypted library** is refused with `InvalidPath` carrying the message key
`seafile-error-encrypted-library` and the library name (`ENCRYPTED_LIBRARY_KEY`), resolved at
display time ("The encrypted library "…" cannot be opened (unlocking is not supported)").
`InvalidPath` is used because it can carry a translatable key; `PermissionDenied` holds only a
string.

---

## 9. Operations

### 9.1 Mapping

| Operation | Seafile Web API |
| --- | --- |
| list `/` | `GET /api2/repos/` (duplicates by id removed, [§9.2](#92-libraries)) |
| list a library or folder | `GET /api2/repos/{id}/dir/?p=<path>` |
| stat a library | `GET /api2/repos/{id}/` (`repo_info`) |
| stat an item | `GET /api2/repos/{id}/file/detail/?p=` ; on `404`, `GET /api/v2.1/repos/{id}/dir/detail/?path=`. At most two round trips |
| read | `GET /api2/repos/{id}/file/?p=` (a one-time link), then `GET` of the link ([§9.6](#96-reading)) |
| write | `GET /api2/repos/{id}/upload-link/?p=<parent>`, then a multipart `POST` to the link with `replace=1` ([§9.5](#95-writing)) |
| new folder | `POST /api/v2.1/repos/{id}/dir/?p=` with `operation=mkdir`, after a destination check |
| new file | `POST /api/v2.1/repos/{id}/file/?p=` with `operation=create`, after a destination check |
| rename | `POST /api/v2.1/repos/{id}/{file,dir}/?p=` with `operation=rename` and `newname`, after a destination check |
| copy, move | `POST /api2/repos/{src}/fileops/{copy,move}/?p=<source parent>` with `file_names`, `dst_repo`, `dst_dir`, one item per request ([§9.7](#97-copy-move-and-duplicate)) |
| move within the same folder | rename |
| duplicate | `fileops/copy`, then a rename to the requested name |
| delete | `DELETE /api/v2.1/repos/{id}/{file,dir}/?p=` ([§9.8](#98-delete)) |
| remove an empty folder | not provided (the folder `DELETE` is recursive) |
| set the modified time, set attributes | not supported ([§9.9](#99-timestamps-and-attributes)) |
| create, delete, rename, copy or move a library | refused before any request ([§9.2](#92-libraries)) |
| external open | a browser URL ([§10](#10-opening-an-item-and-external-open)) |

Every query value is percent-encoded completely (`urlencoding::encode`: `&`, `+`, `#`, `%`, `/`,
spaces and non-ASCII included), so a name such as `a&b#c` cannot break the query or turn into
another argument. Times arrive as Unix seconds from `/api2/` and as ISO 8601 from `/api/v2.1/`; an
ISO 8601 time without a zone is read as UTC. The listing gives a file size but no folder size, and
only the modified time ([§9.9](#99-timestamps-and-attributes)).

`sync-batch-copy-item` and `sync-batch-move-item` are **not used**: they answer `success: true`
even when the source does not exist, do not return the name the item landed under, copy into the
source's own subtree, and answer `500` when moving into it (measured).

### 9.2 Libraries

**The root is the list of libraries.** `list_repos` reads `GET /api2/repos/`, which returns the
user's own libraries and those shared with the user or a group. **Two libraries can have the same
name** — the user can create the same name twice, and a shared library can have the name of one of
the user's own (measured) — so each library is a row whose path is its repo_id. **The same id can
also appear twice** under different kinds (`repo`, `srepo`, `grepo`); the first one is kept.

Each listing notes the library's name, `encrypted` and `permission` in the file system
(`RepoMeta`). A library that has not been noted yet — an address typed by hand — is looked up with
`repo_info` once and noted. The cache is not invalidated: a library renamed or re-shared on the
server keeps its old name and permission in NextFiler until it is listed again or stat'ed; `stat` of
a library always asks the server again, because it doubles as an existence check.

**A library is shown as a folder** named after the library, with the modified time from the list.
`get_display_name` of `/<repo_id>` answers the library name **only from the cache**, so that the tab
caption does not cost a request; otherwise the caption falls back to the repo_id.

| Library | Attributes | Behavior |
| --- | --- | --- |
| encrypted | `FILE_ATTRIBUTE_ENCRYPTED` | listed and stat'ed, nothing more ([below](#92-libraries)) |
| shared read-only (`permission` `r`) | `FILE_ATTRIBUTE_READONLY` | readable; a write is refused by the server with `403` |
| anything else | none | full access |

An item inside a library gets `FILE_ATTRIBUTE_READONLY` when its own `permission` is `r`.

**Encrypted libraries.** Listing a locked encrypted library answers `200` with an empty array
(measured). Passed through, it would show an empty folder and suggest that the contents were gone.
`ensure_open` therefore checks the library's `encrypted` flag before listing, stat'ing an item,
reading, writing, creating, renaming, deleting or transferring inside it, and refuses with the
encrypted-library error ([§8.2](#82-errors)). The library itself still appears in the list and can be
stat'ed. Unlocking (sending the library password) is not supported.

**Library-level operations are refused.** Creating, deleting, renaming, copying, moving or
duplicating a library — any of these addressed at `/` or at `/<repo_id>` as the item — fails before
any request with `Io(Unsupported)` and the `error-detail-seafile-no-library-ops` sentence, which
tells the user to manage libraries in the Seafile web interface (`reject_library_level`). Copying *into*
a library (`/<repo_id>` as the destination) is allowed.

### 9.3 The server renames on a conflict

Seafile **never fails because a name is taken** (measured):

| Request | When the name exists |
| --- | --- |
| `mkdir` | creates `new (1)` |
| `create` | creates `f (1).txt` |
| `rename` (file or folder) | renames to `u (2).bin`, `a\b (1)` … |
| `fileops/copy`, `fileops/move` | lands as `sub (1)` |
| upload with `replace=0` | lands under another name (NextFiler sends `replace=1`, [§9.5](#95-writing)) |

The response carries the name actually used (`obj_name`), and the client returns it as it is. The
success of the request therefore says nothing about a conflict, and the file system handles it in
two steps:

1. **Before the request, it checks the destination** (`ensure_free`, `lookup`). "Could not check" —
   a `403`, a timeout — stays an error; only `PathNotFound` means free, so a failed check never
   becomes "absent, go ahead" (#2139).
2. **After the request, it compares the returned name with the requested one.** A different name
   means another client took the name in between; the result is `ServerRenamed { requested, actual }`,
   naming the item that remains on the server, rather than a silent success under the wrong name. The
   callers that treat a taken name as a race match it together with `AlreadyExists`.

### 9.4 New files, folders and renaming

- **New folder** (`create_dir_impl`): destination check, `mkdir`, name comparison. A folder that
  landed under another name is left on the server and reported.
- **New file** (`create_file`): destination check, `create`, name comparison. When the server
  created `x (1).ext` instead, the file system **deletes that empty file** and returns
  `AlreadyExists`; only if the deletion fails does it report the name that remains (`ServerRenamed`). The existing
  file is never touched, so Seafile declares `supports_exclusive_create` (#2627), which the features
  that clean up only what they created rely on
  ([Commands](../operations/commands.md), checksum files).
- **Rename** (`rename`): the kind of the item decides the endpoint (`file` or `dir`). A rename to the
  current name does nothing — sending it would rename the item to `name (1)`. A rename that changes
  only the case (`a.txt` → `A.txt`) is a different name for Seafile (`Exact`, [§9.10](#910-names)),
  so only `A.txt` is checked and the item itself does not count as a conflict. A new name with `/` is
  `InvalidFileName`.

New items are created only inside a library; at `/` they are refused ([§9.2](#92-libraries)).

### 9.5 Writing

`open_write` → `SeafileWriter::start` asks for an upload link of the parent folder and starts a
multipart `POST` to `<link>?ret-json=1` on its own thread, with the form fields `parent_dir`
(**the same path the link was asked for**; another one is refused with `403 Parent dir doesn't
match.`, measured), `replace=1` and `file`. The file part is sent with a length when the caller
knows the size and with chunked encoding otherwise (accepted, measured). The file name is sent
without percent-encoding, so a Japanese name is stored as it is.

**`replace=1` overwrites a file of the same name.** `open_write` itself does not check the
destination; the conflict decision belongs to the caller (`cross_fs_copy_items` and its conflict
dialog), as for the other file systems.

**The upload is committed only by `flush`.** On cancellation or a read error the common layer drops
the writer without calling `flush`. Ending the body normally at that point would make the server
store what had arrived — a partial or empty file in place of the existing one (the S3 trap of
#1080). The body stream therefore ends normally only when `flush` has set the committed mark; when
the writer is dropped or cancelled, the stream ends with an error, `reqwest` abandons the request,
and the server stores nothing. **A `POST` cut off midway leaves the existing file intact**
(measured).

`flush` then waits for the response: a non-`2xx` status is an error ([§8.2](#82-errors)), and a
`2xx` must be a JSON array, or it is "unexpected response". `flush` is idempotent; a `write` after
it fails. A cancelled `write` fails with an ordinary error, not `Interrupted`, because `write_all`
would retry `Interrupted` forever.

The modified time of the uploaded file is the time of the upload; the original time is not sent
([§9.9](#99-timestamps-and-attributes)).

### 9.6 Reading

`open_read` → `transfer::open_reader` asks for a download link (`GET /api2/repos/{id}/file/?p=`; a
folder or a missing file is `404`) and streams it through `spawn_streaming_download`, without
`Authorization`. **A link expires after one use** (the second `GET` is `403 Access token not
found`, measured), so it is never reused or retried; every read asks for a new one. There is no
`Range` request and no resume.

### 9.7 Copy, move and duplicate

`supports_native_transfer` is true: copies and moves between two locations of the **same
connection** run on the server with `fileops/copy` and `fileops/move`, one top-level item per
request, across libraries too. A transfer to or from another file system (local, another Seafile
account) goes through `open_read` and `open_write` ([§9.5](#95-writing)).

For each source, `transfer_items`:

1. Refuses a library or the root as the source, and an encrypted source or destination library.
2. Stats the source; a missing source is `PathNotFound` — `fileops` can answer success for a source
   that does not exist, so the check is not left to the server.
3. Refuses a transfer **onto itself** and, for a folder, **into its own subtree**, before the
   conflict check: a move onto itself read as an overwrite would delete the source, a copy into the
   subtree would copy itself again and again, and the server answers `500` or `520` to a move into
   the subtree (measured).
4. Checks the destination name — the source's name, or the name chosen for it (`dest_names`, #1479).
   On a conflict it asks the `ConflictResolver`:

   | Choice | Result |
   | --- | --- |
   | Skip | nothing is sent |
   | Cancel | `OperationCancelled` |
   | Keep both | a free name is picked (`foo.txt` → `foo~1.txt`, up to 100 candidates, each checked on the server) |
   | Overwrite, file over file | allowed, in the order below |
   | Overwrite involving a folder | `OverwriteUnsupported` — deleting the existing folder with its contents is not Explorer's merge (the same decision as S3) |

5. Lands the item with `fileops` and renames it to the target name if the server chose another.

**An overwrite never deletes before the new item has landed**: land under the server's name →
delete the old destination → rename the landed item to the target name. If the landing fails, the
destination is untouched; if a later step fails, the error names the landed item ("…the transferred
item remains on the server as 'x (1)'"). If the old destination disappeared during the landing, the
item has already landed under the target name and nothing is deleted.

**A move within the same parent folder is a rename**, because `fileops/move` refuses it with
`400 The destination directory is the same as the source.` (measured). An overwrite follows the same
order: rename (the server picks `target (1)`), delete the old destination, rename to `target`.

**A name containing `:` is not copied or moved by `fileops`**: the server splits `file_names` on
`:`, so the client refuses the request with `Io(Unsupported)` before sending it. A move within the
same folder does not use `fileops` and is not affected.

**Progress is counted in items**: `fileops` reports no bytes, so `ProgressInfo` has 0 bytes.
`copy_items_partial` reports the sources that were actually sent (skips excluded, #1387); the
destinations are not reported, so a native copy or move is not recorded for Undo, as for the other
cloud file systems.

**Duplicate** (`duplicate_item`) checks that the requested name is free, lands a copy with
`fileops/copy` — in the same folder the server names it `x (1)` — and renames it to the requested
name. If the rename fails or the server picks yet another name, the landed item and its name are
reported.

### 9.8 Delete

`delete_one` stats the item first — the file endpoint answers `200` even for an item that does not
exist (measured), and the kind decides between the `file` and `dir` endpoints — then sends the
`DELETE`. A folder is deleted with everything in it.

**Deleted items go to the library's trash** on the server and can be restored from Seafile's web
interface. There is no API that deletes a single item permanently, so:

- `supports_permanent_delete` is false: a permanent deletion requested in the UI falls back to a
  normal deletion, and `delete_items_permanently_partial` reports that nothing was deleted;
- `delete_items` returns no trash material, so the deletion is recorded but **cannot be undone** with
  NextFiler's Undo ([Undo/Redo](../../architecture/undo_redo.md),
  [Keyboard](../operations/keyboard.md));
- deletion proceeds item by item; when one fails, the ones before it stay deleted and are reported
  (`delete_items_partial`, #1764).

### 9.9 Timestamps and attributes

The Web API returns only the modified time (no creation or access time). NextFiler does not change
it: `update_timestamps` and `set_attributes` fail with `Io(Unsupported)` (the client calls no API
that sets the time of an existing item), and the date fields of the Properties dialog are disabled
([Properties](../ui/dialogs/properties.md)). An upload does not send the source's time either: the
upload form accepts `last_modify`, but `open_write` does not receive the original time, so a file
copied in from another file system carries the time of the upload. The time of an item after a
server-side `fileops` copy or move has not been measured. The read-only and encrypted attributes are derived from the
permission and the library ([§9.2](#92-libraries)) and cannot be changed.

### 9.10 Names

- `name_equivalence` is `Exact`: `a.txt` and `A.txt` coexist (measured).
- `/` cannot be part of a name (`400 name invalid.` → `InvalidFileName`).
- A name with `\` is listed but cannot be addressed: `parse_location` turns `\` into `/`, so the path
  points somewhere else.
- A name with `:` cannot be copied or moved through `fileops` ([§9.7](#97-copy-move-and-duplicate)).

---

## 10. Opening an item and external open

Seafile has `as_web_openable`, so opening an item (`Enter`, double-click, `X`, *Open*) does not
download it: `web_open_uri` hands `browser_url` to the default browser. Seafile has no
`document_url`, so an Office document opens in the browser too. *Edit* (`E`) fetches the file, lets
the user change it and writes it back, as for WebDAV and SFTP.

| Location | `browser_url` |
| --- | --- |
| `/` | `{origin}/` |
| a library | `{origin}/library/{repo_id}/{library name}/` |
| a folder | `{origin}/library/{repo_id}/{library name}{path}` |
| a file | `{origin}/lib/{repo_id}/file{path}` |

Each segment is percent-encoded, the default port is left out ([§5](#5-https-and-redirects)), and no
token is included: a browser that is not signed in shows Seafile's sign-in page first. The library
name comes from the cache or one `repo_info`; a folder or file costs one stat.

There is no server-side search (`as_searchable` is absent): a search walks the folders with
`list_directory` ([Search Backends](../../development/search_backends.md)). There is no directory
watch; a change made elsewhere appears when the folder is listed again
([Directory Watcher §4.1.1](../../architecture/directory_watcher.md)).

---

## 11. Server compatibility

| Server | Measured |
| --- | --- |
| Seafile CE 13.0.28 (Docker), `seafilehttp://127.0.0.1:8000` | yes, during #2537: every behavior marked "measured" in this document; the `live_*` tests of [§13](#13-tests) |
| Seafile Pro, older CE versions, Seafile behind HTTPS with a public certificate | no |

The client uses `/api2/` for sign-in, `ping`, the library list and details, folder listing, file
details, the transfer links and `fileops`, and `/api/v2.1/` for folder details, creation, rename and
deletion. Older or newer
servers may differ in the error bodies, the conflict naming and the `X-Seafile-OTP` header; the
status-based mapping of [§8.2](#82-errors) is meant to survive wording changes, not API changes.

---

## 12. Limitations

- No sign-in other than user name + password (+ two-factor code): no single sign-on (SAML, OAuth,
  Shibboleth), no pasted API token, no library-scoped API token ([§4](#4-authentication)).
- No TOFU: an HTTPS server with a certificate Windows does not trust cannot be used; plain
  `seafilehttp://` is the alternative ([§5](#5-https-and-redirects)).
- No Seafile under a sub-path (`SITE_ROOT`) ([§5](#5-https-and-redirects)).
- Deleting a connection does not revoke the token on the server ([§6](#6-what-is-saved)).
- An address typed for an unconnected server opens the library list after connecting, not the typed
  path ([§3.1](#31-entry-points)).
- Encrypted libraries cannot be opened ([§9.2](#92-libraries)).
- Libraries cannot be created, deleted, renamed, copied or moved ([§9.2](#92-libraries)).
- The library cache is not refreshed until the list is read again ([§9.2](#92-libraries)).
- No server-side guarantee against a conflict: the destination check and the request are separate,
  and a lost race leaves an item named `x (1)` on the server, reported by name
  ([§9.3](#93-the-server-renames-on-a-conflict)).
- Overwriting a folder is refused ([§9.7](#97-copy-move-and-duplicate)).
- Names containing `\` cannot be addressed, and names containing `:` cannot be copied, duplicated or
  moved on the server (`fileops`); a move within the same folder and a transfer to another file
  system are not affected ([§9.10](#910-names)).
- No permanent deletion, no `remove_empty_dir`, and deletions cannot be undone in NextFiler
  ([§9.8](#98-delete)).
- Timestamps cannot be changed, an upload does not keep the source's modified time (`last_modify`
  is not sent), and there is no creation time ([§9.9](#99-timestamps-and-attributes)).
- No resume and no retry of a download or upload ([§9.5](#95-writing), [§9.6](#96-reading)).
- The progress of a native copy or move is counted in items, and it is not recorded for Undo
  ([§9.7](#97-copy-move-and-duplicate)).
- No server-side search, no directory watch, no file history, no share links
  ([§10](#10-opening-an-item-and-external-open)).
- Not covered by tests in CI: any real server, TLS ([§13](#13-tests)).

---

## 13. Tests

| Test | Server | Runs in CI | Covers |
| --- | --- | --- | --- |
| `path_tests` (10) | none | yes | `/<repo_id>/<path>` parsing and building, `\` normalization, parent and name, the library-level refusal, a canonical URL passed by mistake |
| `error_tests` (10) | none | yes | the three body shapes, status → `AppError`, `name invalid`, `443`, `io::Error` kinds |
| `client_tests` (37) | `mockito` | yes | sign-in outcomes (code required versus wrong code, the `X-SEAFILE-OTP` header sent only with a code), `Authorization` on API requests, retirement, library de-duplication by id, encrypted flag, time parsing, query encoding, `obj_name`, `fileops` without `sync-batch`, the `:` refusal, links, redirects not followed |
| `transfer_tests` (15) | `mockito` | yes | multipart body with `replace=1`, length or chunked, empty file, server error and non-array success at `flush`, no `Authorization` on links, drop and cancel without commit, progress, the download check before returning |
| `filesystem_tests` (36) | `mockito` | yes | same-name libraries, attributes, the encrypted refusal, `try_exists` that does not fold `403` into "absent", server-renamed creation and rename, exclusive create, library-level refusals, partial deletion, the self and subtree refusal, conflict choices, overwrite order and its failures, `:` names, same-folder move, duplicate, `browser_url` |
| `connections_tests` (18), `repository` (2) | `mockito` for the sign-in and `ping` tests, none otherwise | yes | scheme and port, credential keys that do not collide on punctuation, only `ApiToken` accepted, *Save credentials* off deletes the token, re-registration and retirement, `disconnect` and `forget`, resolve with and without a user, ambiguity |
| `connect_flow` (`test_seafile_reopen_keeps_save_choice_and_clears_password`), `seafile_connect_dialog` (2), `connect_dialog_for`, `virtual_path` (11 Seafile tests) | none | yes | what the dialog keeps on reopening, server and port normalization, routing of an unconnected address, parsing and display |
| `seafile_filesystem::live_server_test` (`live_*`, 17 tests) | a Seafile server named by `NEXTFILER_SEAFILE_*` | no (`#[ignore]`) | sign-in and `ping`, two-factor sign-in, same-name libraries, the encrypted refusal, upload and download, 0-byte file, an aborted upload, conflict refusal and exclusive create, copy with conflicts and `dest_names`, a move across libraries, a same-folder overwrite move, the self refusal, delete, library-level refusals; `live_register_connection_for_gui` writes a real profile and token for manual GUI checks |

`mockito` serves plain HTTP only, so TLS is not tested. A library cannot be created through the API
the client uses, so the live tests need libraries prepared on the server. They exit successfully,
checking nothing, when the required variables are unset; the full list is at the top of
`live_server_test.rs`:

| Variable | Meaning |
| --- | --- |
| `NEXTFILER_SEAFILE_HOST`, `NEXTFILER_SEAFILE_PORT` | the server |
| `NEXTFILER_SEAFILE_PLAIN` | when set, `seafilehttp://` instead of `seafile://` |
| `NEXTFILER_SEAFILE_USER`, `NEXTFILER_SEAFILE_PASSWORD` | the account |
| `NEXTFILER_SEAFILE_REPO` | the repo_id of a library to write in |
| `NEXTFILER_SEAFILE_REPO2` | a second library, for transfers across libraries (may have the same name) |
| `NEXTFILER_SEAFILE_ENC_REPO` | a locked encrypted library |
| `NEXTFILER_SEAFILE_OTP_USER`, `_OTP_PASSWORD`, `_OTP_KEY_HEX` | optional: an account with two-factor authentication and its TOTP key (hex; SHA-1, 30 s, 6 digits) |

```
cargo test --lib seafile_filesystem::live_server_test -- --ignored --nocapture --test-threads=1 --skip live_register_connection_for_gui
```

The write tests work under `/<repo_id>/nextfiler-live-<pid>-<tag>/` and delete it afterwards; the
deleted items stay in the library's trash ([§9.8](#98-delete)). Leave out `--skip` only when a
registered connection for the GUI is wanted: that test writes a profile and a DPAPI token into the
real `%APPDATA%\nextfiler`, so run it alone with `--exact`.
