# WebDAV Specification

How NextFiler reads and writes files on a WebDAV server (RFC 4918), over plain HTTP or HTTPS (#870).
The implementation is `src/infrastructure/webdav_filesystem.rs` and `webdav_filesystem/`. Unlike SFTP
and FTP it is **not** built on the connection file system base (#890): it implements `FileSystem`
and `WritableFileSystem` directly on an asynchronous `reqwest` client, because that base is
synchronous and free of Tokio by design and a WebDAV session is stateless HTTP
([FS Implementation Requirements](../../development/filesystem_requirements.md)). Certificate trust
is `src/infrastructure/cert_tofu.rs`, shared with FTPS. The connect dialog is
`src/presentation/dialogs/webdav_connect_dialog.rs` and the connection flow is
`src/presentation/dialogs/connect_flow.rs`.

> [!IMPORTANT]
> Five things set WebDAV apart from the other connection file systems.
>
> 1. **There is no session and no pool.** Every operation is one or a few HTTP requests through a
>    shared `reqwest` client; the asynchronous calls are bridged to the synchronous file system
>    contract by `block_on_async` ([§7](#7-threads), [§8.1](#81-time-limits)).
> 2. **The server does the work, and the client relies on the server honoring two preconditions.**
>    Copy, move, rename, duplicate and delete are one request per item, and the destination check is
>    left to `Overwrite: F` (`412`) and `If-None-Match: *` (`412`). A server that ignores them
>    overwrites silently ([§9.1](#91-mapping), [§9.4](#94-copy-and-move)).
> 3. **Redirects are never followed.** Following would turn `PROPFIND` into `GET`. A missing trailing
>    `/` on a collection is repaired by one retry instead ([§8.2](#82-redirects)).
> 4. **The server's certificate is pinned on first use, not checked against a CA.** In addition the
>    chain is checked against the Windows certificate store, and only the result decides whether a
>    file may be handed to Microsoft Office ([§5](#5-https-and-certificate-verification-tofu),
>    [§10](#10-opening-an-item-and-external-open)).
> 5. **Credentials never leave NextFiler.** `Enter` on a file hands a URL without credentials to
>    the browser or to Office; no temporary copy is made ([§10](#10-opening-an-item-and-external-open)).

The user-facing description is in [Cloud Storage and Network Setup](../../../user/cloud-setup.md#webdav).

---

## 1. Structure

```
Presentation
  WebDavConnectDialog          host / port / base path / username / password / HTTPS / no credentials / save
  ConnectFlow::connect_webdav  dialog → certificate check (HTTPS) → credential and path check → register
  ConnectionsDialog            Manage Connections: New / Edit / Disconnect / Delete (#1329)

Application
  WebDavSchemeProvider         resolves VirtualPath::WebDav to the holder's file system
  web_open_uri                 chooses an Office URI or a browser URL for Enter (#857, #858, #1063)

Domain
  VirtualPath::WebDav          host / port / user / path / secure (virtual_path/parser.rs: parse_webdav)
  cloud_web_url::webdav_web_url  the URL handed to other applications

Infrastructure
  WebDavConnections            one per process: certificate store, repository, file system cache
  WebDavFileSystem             FileSystem / WritableFileSystem / WebOpenableFileSystem
  WebDavClient                 requests, authentication, redirect retry, retirement
  propfind                     multistatus XML → DavEntry
  digest                       challenge parsing and response (no HTTP)
  transfer                     GET reader and PUT writer: synchronous Read / Write ↔ HTTP
  error                        HTTP status and reqwest error → AppError
  repository                   profile JSON + DPAPI credential file
  cert_tofu                    TrustedCertsStore, the rustls verifier, platform_trust (shared with FTPS)
```

| Crate | Version | Role |
| --- | --- | --- |
| `reqwest` | 0.13 (`rustls`, `stream`) | HTTP client. HTTP/2 and response decompression are off, so the wire is HTTP/1.1 and a body is never transformed |
| `rustls` | 0.23 (`aws_lc_rs`, `tls12`) | TLS, with the custom verifier of `cert_tofu` plugged in by `use_preconfigured_tls` |
| `quick-xml` | 0.42 | `PROPFIND` multistatus parsing |
| `md5`, `sha2` | 0.8, 0.11 | Digest authentication |
| `base64`, `urlencoding`, `chrono` | 0.23, 2.1, 0.4 | Basic header, path escaping, date parsing |

No high-level WebDAV crate is used: the client needs a custom `ClientConfig` for the certificate
check and its own control of streaming.

---

## 2. Addresses and endpoint identity

```
webdav://<user>@<host>:<port>/<path on the server>    plain HTTP
davs://<user>@<host>:<port>/<path on the server>      HTTPS
```

`VirtualPath::WebDav { host, port, user, path, secure }` (see
[Virtual paths](../../architecture/virtual_path.md)). `webdav` is plain HTTP and `davs` is HTTPS
(the reverse of S3 and Seafile). `parse_webdav` applies these rules:

- The default port is 80 for `webdav://` and 443 for `davs://` (`webdav_default_port` in the
  parser; the infrastructure side has the same values as `WEBDAV_DEFAULT_PORT_HTTP` and
  `WEBDAV_DEFAULT_PORT_HTTPS`). A `:port` that is not a number is **silently replaced by the default**.
- `user@` and the path are optional. The path is percent-decoded per segment and stored decoded.
- The last `@` of the authority ends the user name. The bracketed IPv6 form is not supported.

The canonical URL (`to_canonical_url`) always carries the port and percent-encodes the path; the
address bar form (`address_bar_path`) shows the path decoded. The password is never part of an
address. The provider receives the server path as `VirtualPath::fs_boundary_path()` and
`to_server_path` only normalizes `\` to `/` and adds a leading `/`; passing the canonical URL there
instead is a caller bug, caught by `debug_assert_server_path` in debug builds.

**The path is the absolute path on the server.** A Nextcloud or ownCloud address such as
`/remote.php/dav/files/alice/` is not split into a "base URL" and a relative part: the whole string
is the path, and `Up` goes through it up to `/`. The *Base path* of the connect dialog only chooses
where the pane opens and what the credential check requests ([§3.2](#32-flow)); it is not saved and
does not confine navigation.

**An endpoint is `(scheme, host, port)`. The user name is not part of it** (`endpoint_profile`, the
single source of the identity). Consequences:

- `webdav://h:443` and `davs://h:443` are two endpoints, with two profiles and two credentials.
- One endpoint holds one profile and one credential. Connecting to it as another user through the
  dialog replaces the earlier one.
- An address whose user name differs from the saved connection's is "not connected" (#3337): it is
  not resolved to the saved connection, and the connect dialog opens filled in from the address. An
  address without a user name uses the saved connection. The names are compared exactly, case
  included, so `Alice@host` does not use a connection saved as `alice` even on a server that ignores
  case. Several saved rows for one endpoint (only possible by editing the file by hand) are refused
  as not connected (`ConnectionNotRegistered`) whatever the address's user, because they share the
  endpoint's one credential: connecting again leaves one row, while the advice of
  `ConnectionAmbiguous` (add the user name) could not choose one. `WebDavConnections::resolve`
  chooses the row with `select_endpoint_profile` (`infrastructure::connection_filesystem`). An
  anonymous connection is used only by an address without a user name.
- The credential key is `<scheme>_<host>_p<port>` (`ConnectionProfile::credential_key`, characters
  other than letters, digits and `-` become `_`), for example `davs_cloud_example_com_p443`.
- An anonymous connection has an empty user in the address and in `endpoint_profile`.

The certificate record is keyed differently, by `host:port` only
([§5](#5-https-and-certificate-verification-tofu)).

---

## 3. Connecting

### 3.1 Entry points

All entry points end in `ConnectFlow::connect_webdav`. `ModalDialogKind::WebDavConnect` is built in
two places in production code and consumed in one:

| Entry point | Route | Initial values in the dialog |
| --- | --- | --- |
| *Network > Connect to WebDAV Server...* | `IDM_NET_WEBDAV_CONNECT` → `NetworkHandler` posts `ModalDialogKind::WebDavConnect` → `open_webdav_connect` | none: port 443, *Use HTTPS* on, base path `/` |
| A `webdav://` or `davs://` address typed in the address bar (`handle_return_key`) or in the go-to dialog (`open_goto`), for an endpoint that `WebDavConnections::resolve` cannot resolve | `KeyboardHandler::connect_dialog_for` (#2720) → `ModalDialogKind::WebDavConnect` → `open_webdav_connect` | host, port, **base path**, user from the address; *Use HTTPS* follows the scheme, so `webdav://` opens with it off |
| *Manage Connections > New > WebDAV...* and *Edit* | `ConnectFlow::connect` (`ConnectionKind::WebDav`) | *Edit*: host, port, user and *Use HTTPS* of the saved profile; the base path is `/` because it is not saved |

How these were counted:

- `ModalDialogKind::WebDavConnect` is constructed at `NetworkHandler` (the menu command) and at
  `KeyboardHandler::connect_dialog_for` (a `VirtualPath::WebDav` arm). The two other matches of the
  search, in the `connect_dialog_for` unit test, only match the value. The single consumer is the
  `Kind::WebDavConnect` arm of the modal-dialog dispatcher (`app_messages.rs`), which calls
  `NetworkHandler::open_webdav_connect`.
- `ConnectFlow::connect_webdav` has two callers: `open_webdav_connect` and `ConnectFlow::connect`.
  `WebDavConnectDialog::show` has one caller, `connect_webdav`. No route reaches the dialog or the
  connection holder without passing through `connect_webdav`.

`connect_dialog_for` does not look at the kind of resolve error: any `Err` opens the dialog. The
connect dialogs are posted, not opened in place, because the caller holds `&mut WindowState`
(#1940).

The dialog never fills in a password or the *Connect without credentials* box. *Edit* of an
anonymous connection therefore opens with an empty user name; the user ticks the box again.

### 3.2 Flow

`ConnectFlow::connect_webdav`:

1. `WebDavConnectDialog` collects host, port, base path, user, password, *Use HTTPS (recommended)*,
   *Connect without credentials* and *Save credentials* (`collect_result`). Host and user are
   trimmed (tabs and full-width spaces included, #2510); the password is kept as typed and must not
   be empty. An empty port means the default of the scheme; `0` and values above 65535 are rejected.
   Switching *Use HTTPS* moves the port between 443 and 80 only while the box still holds the old
   default (`sync_default_port`). With *Use HTTPS* off, a warning that plain HTTP is not encrypted
   is shown. With *Connect without credentials* the user and password boxes are disabled and
   ignored ([§4](#4-authentication)). The base path (`normalize_start_path`) becomes `/` when empty,
   gets a leading `/`, loses trailing `/`, and has the scheme and host stripped if a whole URL was
   pasted; it is **not percent-decoded**. The result is used as a decoded server path and encoded
   again when the request is built, so a pasted URL that contains escapes (`%40` for `@`, `%20` for a
   space) asks for a different path (`%2540`, `%2520`) and the credential check below fails with
   `404`. Such a path has to be typed decoded.
2. **Certificate check (HTTPS only)** — `WebDavConnections::probe_cert` builds a client in
   `CertMode::CaptureOnly` without credentials and sends `OPTIONS /` to complete a TLS handshake;
   the status of the response is ignored. The certificate captured during the handshake decides the
   prompt ([§5](#5-https-and-certificate-verification-tofu)); *No* ends the flow.
3. **Credential and path check** — `probe_auth` builds a `CertMode::Strict` client and sends
   `PROPFIND` `Depth: 0` for the base path (`WebDavClient::validate_access`). A wrong password
   (`401`) or a base path that does not exist (`404`) fails here, before anything is saved.
4. `register` saves the profile, saves or deletes the credential ([§6](#6-what-is-saved)), builds
   the file system and caches it under the credential key. It does not connect. If the endpoint is
   already cached with the same user name and credential, it returns the cached file system
   instead; otherwise it replaces it and retires the old one (#2877, see
   [SFTP §8.1](sftp.md#81-the-pool) for the effect on tabs and jobs).
5. The pane navigates to the base path.

The clients of steps 2, 3 and 4 are three separate `WebDavClient`s. What step 3 learns (a Digest
challenge) is not passed on, so the first request of the registered file system pays one extra `401`
round trip in a Digest-only server ([§4](#4-authentication)).

A failure in steps 2–4 is shown as *WebDAV Connection Error* (`webdav-connect-error-title`) with
the localized error and ends the flow; the dialog does not reopen.

### 3.3 After a restart

`WebDavConnections::resolve(host, port, secure)` returns the cached file system, or builds one from
the saved profile and credential:

- No saved profile: `ConnectionNotRegistered`, and an address typed by the user leads to the dialog
  ([§3.1](#31-entry-points)).
- The profile says a credential was registered (`credential_kind` is set) but none can be read — it
  was not saved, or DPAPI could not decrypt it: also `ConnectionNotRegistered`. Building an
  anonymous client here would show a `401` from the first listing instead of the dialog.
- The profile has no `credential_kind`: the connection was registered **anonymous**, and it is
  rebuilt anonymous. Unlike FTP, an anonymous WebDAV connection survives a restart.

---

## 4. Authentication

`WebDavClient::request`, `authorization_value`, `send_authorized`. Only
`Credential::UsernamePassword` is accepted; any other kind fails in
`WebDavConnections::build_client` with `AuthenticationError("WebDAV requires a username/password or
anonymous access")`.

| Dialog choice | Client | `Authorization` |
| --- | --- | --- |
| user name + password | `credentials = Some` | `Basic base64(user:password)` (RFC 7617, UTF-8) until a Digest challenge is learned, then `Digest …` |
| *Connect without credentials* | `credentials = None` | never sent |

**Basic first, Digest by learning.** Every request carries Basic. When the answer is `401` with a
`WWW-Authenticate` header that holds a usable `Digest` challenge (`select_digest_challenge`),
`learn_digest_challenge` stores it and the **same request is sent once more** with a Digest header
(`send_authorized`). From then on every request computes its Digest header at assembly time
(`authorization_value`), because the value depends on the method and the request-target. There is
no choice of scheme in the dialog; the server decides.

- **Algorithms:** `MD5`, `SHA-256`, `SHA-512-256` and the `-sess` variant of each; an unknown
  `algorithm` is not used. When several Digest challenges are offered the strongest one wins. No
  `algorithm` means `MD5`.
- **`qop`:** `auth`, or none (RFC 2069 form, no `nc` / `cnonce`). **`auth-int` is not supported**: it
  needs a hash of the whole body, which a streaming `PUT` cannot provide. A challenge that offers only
  `auth-int`, lacks a `nonce`, or names an unknown algorithm is passed over, and the `401` is
  reported as it is. `userhash` and `domain` are ignored.
- **`uri`** is the path of the URL the request is sent to (`url_path`), which is the request-target on
  the wire. The URL is built by `url_for` and the digest computed from the same string, so they
  cannot differ.
- **`nc`** counts up from 1 for each learned nonce; `cnonce` is 16 random bytes in hex.
- **A learned challenge with the same nonce is not retried** (`learn_digest_challenge` returns
  `false`). A wrong password would otherwise double every request; it surfaces as `401` instead.
- A client without credentials never learns a challenge.
- The learned state is shared by clones of the client (`Arc<Mutex<…>>`), because a transfer clones
  the client; a new client (re-registration, the credential check) starts again with Basic.

**Before a streamed transfer** a `401` cannot be repaired — the body of a `PUT` is already
consumed and the download layer holds one request builder. `refresh_auth_for_transfer` therefore
sends a bodiless `OPTIONS` first, only in two cases:

- Digest is in use (the nonce may have expired; Apache's default lifetime is 300 s, according to the
  code comment), or
- no request has yet got any answer other than `401` (`auth_settled` is false), so the method is
  not known yet.

An anonymous client, and a Basic client that has already been accepted once, cost no extra round
trip. The answer to this `OPTIONS` is discarded; the transfer itself decides about existence and
permission.

A `401` that remains becomes `AuthenticationError` ([§8.3](#83-errors)).

---

## 5. HTTPS and certificate verification (TOFU)

`davs://` uses the same verifier as FTPS (`cert_tofu::build_tofu_tls_config`): rustls with the aws-lc-rs
provider (`http_client::crypto_provider`) and its safe default protocol versions (TLS 1.2 and 1.3), and a custom `ServerCertVerifier`
(`TofuCertVerifier`):

- The leaf certificate is identified by its **SHA256 fingerprint over the DER**, written `SHA256:`
  followed by upper-case hex.
- **The verifier itself checks no CA chain and no host name**; the fingerprint replaces both. The
  handshake signature is still verified, so a server must hold the private key of the certificate
  it shows. A certificate that Windows verifies for the host is accepted instead, whatever the
  record says (see "The platform chain check" below).
- Fingerprints are stored per `host:port` in `%APPDATA%\nextfiler\webdav_trusted_certs.json`
  (`TrustedCertsStore::for_scheme("webdav")`, plain JSON; a fingerprint is not secret). FTPS uses
  `ftp_trusted_certs.json`, so trusting a host for one protocol does not trust it for the other
  ([FTP §5](ftp.md#5-ftps-and-certificate-verification-tofu)).

A certificate Windows verifies for the host is accepted in every row, with no dialog; the dialog
records its fingerprint unless the status is `Match`. A fingerprint recorded this way carries the
`WIN:` prefix (`WIN:SHA256:HEX`, `ACCEPTED_BY_WINDOWS_PREFIX`) because the user never approved it;
it is never a reason for `Strict` to accept the certificate. A user's approval stays a plain
`SHA256:HEX`. Existing records are not rewritten. The table is for a certificate Windows cannot
verify.

| Status | Meaning | Normal connection (`Strict`) | Dialog |
| --- | --- | --- | --- |
| `New` | no record for `host:port` | rejected (the verifier says `unknown server certificate (not yet trusted)`; the caller sees `Io(ConnectionRefused)`, [§8.3](#83-errors)); accepted if Windows verifies it | *Verify WebDAV Server Certificate*: the host, the subject, the issuer (`self-signed` when the certificate is truly self-signed: same issuer and subject name and a signature that verifies with its own key) and the fingerprint; none if Windows verifies it |
| `Match` | same as the record | accepted | none |
| `AcceptedByWindows` | the record is marked `WIN:` (Windows accepted it without a prompt, the user did not approve it) and the certificate is the same | accepted if Windows verifies it, otherwise rejected: `server certificate is no longer verified by Windows (accepted without a prompt before)` | the first-use prompt, whose default button is always **No**; none if Windows verifies it |
| `Mismatch { stored }` | differs from the record | rejected (`server certificate mismatch (possible man-in-the-middle)`; likewise `Io(ConnectionRefused)`); accepted if Windows verifies it | the warning with both fingerprints, the subject and the issuer; the default button is **No** (#3222; for `New` it is Yes, or No while the records could not be read, #3277); none if Windows verifies it |

The probe (`probe_cert`, `CaptureOnly`) accepts any certificate so that the handshake completes
without a credential, then keeps what it saw. Unlike FTP it does send a request after the handshake
(`OPTIONS /`, no `Authorization`). On *Yes* to a `New` or `Mismatch` certificate, `trust_cert`
records the presented fingerprint, replacing the old one. Writing the record, a failed write (the
certificate is then trusted for this session only, `trust_for_session`, #2876), and an unreadable
`webdav_trusted_certs.json` (set aside as `.invalid`, #2875) behave exactly as the SFTP host key
store; see [SFTP §5](sftp.md#5-host-key-verification-tofu).

Every other connection — the credential check, the file system, a restart — uses `Strict`. A
certificate Windows cannot verify that changes after the dialog (a renewal included) therefore
makes every request fail until the user connects through the dialog again and accepts the new one;
a renewed certificate Windows verifies raises nothing. Typing the address again
does not open the dialog, because `resolve` still succeeds for the saved endpoint; the user has to
use *Network > Connect to WebDAV Server...* or *Edit* in Manage Connections. How a rejected
certificate surfaces is part of [§8.3](#83-errors).

**One record, two schemes.** The record key has no scheme, so `webdav://h:443` and `davs://h:443`
share it (only `davs://` ever reads it). *Delete* in Manage Connections removes the record unless
another saved profile uses the same host and port (`trust_record_is_shared_with_other_profile`).

**The platform chain check.** `WebDavClient::new` passes `WindowsChainVerifier` to the verifier.
During the same handshake it asks Windows (`CertGetCertificateChain` +
`CertVerifyCertificateChainPolicy` with `CERT_CHAIN_POLICY_SSL`) whether the presented chain is
valid **for this host name** as a server-authentication certificate, and stores the answer in
`CapturedCert::platform_trusted`. The answer also decides whether the connection is accepted
(#3223): a certificate Windows verifies is accepted whatever the record says, `Strict` included,
and the connect dialog skips its prompt for it. The chain is judged on every full handshake, so
an expiry or a cached revocation counts on the next connection of the same client. It was first added
because Office, unlike NextFiler, verifies the certificate itself and fails silently on one that
only TOFU accepted ([§10](#10-opening-an-item-and-external-open)). No public key is pinned:
`certbot` creates a new key at each renewal by default, so pinning would not silence renewals. The
check does not go to the
network: fetching missing intermediate certificates (AIA) is disabled and revocation is read from
the cache only; a revocation status that is merely unknown passes, a known revocation does not. A
server that does not send its intermediate certificates is therefore reported as not trusted, which
leads to the browser route. `has_platform_trusted_cert` reads the last handshake's answer and is
false for plain HTTP and before any handshake.

---

## 6. What is saved

`repository::WebDavConnectionRepository` delegates to the shared stores described in
[Credentials](../auth/credentials.md).

| File | Contents | Protection |
| --- | --- | --- |
| `%APPDATA%\nextfiler\connections\webdav.json` | the profiles of both schemes: scheme (`webdav` / `davs`), host, port, user name, credential kind (absent for an anonymous connection) | none (no secret) |
| `%APPDATA%\nextfiler\<scheme>_<host>_p<port>.dat` | the credential: user name and password | DPAPI, tied to the Windows account |
| `%APPDATA%\nextfiler\webdav_trusted_certs.json` | certificate fingerprints ([§5](#5-https-and-certificate-verification-tofu)) | none |
| `%APPDATA%\nextfiler\webdav_trusted_certs.json.invalid` (`.invalid.1`, …) | a copy of a certificate file that could not be parsed | none |

The base path and the browsing position are not saved with the profile.

*Save credentials* is a statement of state, not "do nothing": clearing it, or choosing *Connect
without credentials*, **deletes** an existing `.dat` (`register`). Otherwise an edit that clears the
box would keep reconnecting with the old password after a restart. With *Save credentials* off and a
password entered, the profile records that a credential exists, so after a restart the dialog is
needed again ([§3.3](#33-after-a-restart)).

*Disconnect* in Manage Connections (`ConnectionRegistry::disconnect`) removes the file system from
the cache and **retires** it. *Delete* (`forget`) disconnects, deletes the credential, removes the
certificate record ([§5](#5-https-and-certificate-verification-tofu)) and only then the profile; if
a step fails, the profile stays so the user can try again.

**Retirement (#1593).** `WebDavClient::retire` sets a flag shared by all clones of the client.
`WebDavClient::request` is the only place a request is assembled, including the streamed transfers,
and it returns `FileSystemRetired("davs://host:port")` once the flag is set. This is what
replaces the pool's retirement in SFTP: the client holds the credentials, so removing it from the
cache would not stop a tab or a running job that still holds a clone. A request already on the
wire is not cut.

---

## 7. Threads

`FileSystem` is synchronous and `reqwest` is not. Every call goes through `block_on_async`
(`infrastructure/async_utils.rs`):

- Inside a Tokio context (the UI thread runs under `#[tokio::main]`), the future runs on that
  runtime's handle from a scoped helper thread, and the caller blocks until it is done.
- Outside one (a job worker), a single-use current-thread runtime is built for the call.

The file system owns no runtime, no pool and no thread. The HTTP connections are reused by the
`reqwest` client that all clones share. The result of `block_on_async` is itself a `Result`, hence
the `??` at the call sites.

Streamed transfers do not use `block_on_async`; each opens its own thread with its own
current-thread runtime:

- **Download** (`transfer::open_read` → `spawn_streaming_download`): the thread sends the request,
  checks the status, then hands chunks to the reader over a channel of 4. A reader dropped early
  ends the thread.
- **Upload** (`WebDavWriter::start`): the thread runs the `PUT`, and `write` feeds it through a
  bounded channel of `UPLOAD_CHANNEL_CAPACITY` = 4 chunks with `blocking_send`, so memory use is
  about four chunks and a slow server slows the writer. Each `write` call is one chunk. `flush`
  closes the channel and waits for the response; **the server's verdict (status) is only known
  there**, so the shared transfer layer's `flush` is what carries an upload error. A writer dropped
  without `flush` finalizes in `Drop` and logs a failure.

Calls from the UI thread block it for as long as the server takes. The connect flow does this on
purpose ([§3.2](#32-flow)) and can wait up to the limits of [§8.1](#81-time-limits) per step.
`browser_url` and `document_url` do not touch the network, so `Enter` never waits on the server.

---

## 8. Time limits, redirects and errors

### 8.1 Time limits

| Limit | Value | Applies to |
| --- | --- | --- |
| Connect timeout | 20 s (`CONNECT_TIMEOUT`) | establishing the connection of every client: certificate probe, credential check, file system |
| Read timeout | 30 s (`READ_TIMEOUT`) | silence while waiting for or reading a response |
| Whole request | none | — |

There is **no limit on a whole request** (`WebDavClient::new` documents why): a large transfer that
keeps moving is never cut off, only a silence of 30 s is. There is no keepalive, no connection pool
of our own and no reconnect logic. **A failed transport is never retried**: the only retry after a
network failure is the one `http_client::builder` sets for connection attempts that fail because
Windows ran out of local ports (`WSAENOBUFS`, `WSAEADDRINUSE`, #1692); a request that timed out or
was cut is not sent again, and a streamed body cannot be. The two retries on an *answer* are
separate: once after learning a Digest challenge ([§4](#4-authentication)) and once after a
trailing-slash redirect ([§8.2](#82-redirects)).

### 8.2 Redirects

`reqwest`'s redirect following is turned off (`Policy::none()`). Its default drops the method to
`GET`, which would break `PROPFIND`, `COPY` and `MOVE`. Apache `mod_dav` answers a collection
requested without a trailing `/` with a redirect, so:

- **Retried:** `PROPFIND`, `DELETE`, `COPY`, `MOVE` — the verbs whose target may be a collection
  (`send_with_slash_retry`). `DELETE`, `COPY` and `MOVE` **depend on this retry**, because the
  client no longer asks whether the target is a collection ([§9.1](#91-mapping)).
- **Not retried:** `MKCOL` (its URL always ends in `/`), `PUT`, `GET` and `OPTIONS` (the target is
  a file or the root), and `PROPFIND` `Depth: 1` (its URL already ends in `/`).
- **Condition:** the status is 301, 302, 307 or 308, the URL does not end in `/`, and
  `is_trailing_slash_redirect` does not rule it out. The retry goes to **its own origin** with `/`
  appended, once, with the same method and headers; its answer is returned as it is, 3xx included.

`is_trailing_slash_redirect` compares the `Location` path with the request path plus `/`:

- The comparison is on the path only. **Scheme, host and port are ignored**: a TLS-terminating
  proxy in front of Apache answers with an `http://…/` `Location` for an HTTPS request, and the
  retry to our own origin is harmless anyway.
- Both sides are percent-decoded per segment first. This client escapes everything but unreserved
  characters; Apache leaves `( ) + , &` alone, so comparing the raw text would fail for a name
  such as `Report (final)`.
- When it cannot tell — no `Location`, a `Location` that is not ASCII, a relative reference or a
  scheme-relative `//host/path` — it retries once. A `Location` that names a different path
  (http→https upgrade, a moved base) is not retried, so the answer and its `Location` are kept for
  the message.
- The query is not part of the comparison, and a `://` inside the query is not taken for a scheme
  (`url_path`).

For `COPY` and `MOVE` the `Destination` follows the source: with the trailing `/` added to the
source URL, the destination gets the trailing `/` too, so a request never treats one side as a
collection and the other as a file.

A 3xx that reaches the caller (every case above that is not retried, a retry that is redirected
again, 300 and 303) becomes `Io` with the status, the `Location` and the sentence
`error-detail-webdav-redirected` (check the trailing slash of folders, or the base URL and
scheme). `304` is not described as a redirect. It is `Io` and not a path error because the cause
is often the scheme (plain HTTP to HTTPS) and not the path.

### 8.3 Errors

`error::map_status` (HTTP status → `AppError`), with the message `<METHOD path>: HTTP <status>`:

| Status | Becomes | Note |
| --- | --- | --- |
| `401`, `407` | `AuthenticationError` | wrong or missing credentials |
| `403` | `PermissionDenied` | authenticated but not allowed |
| `404`, `410` | `PathNotFound` | the only status `try_exists` reads as "absent" |
| `405` | `AlreadyExists` | meant for `MKCOL` on an existing collection (RFC 4918 §9.3.1); the mapping is by status, not by method |
| `409` | `InvalidPath` | a parent collection is missing |
| `412` | `AlreadyExists` | `If-None-Match: *` (`put_empty`, mapped there) or a `COPY` / `MOVE` that is not an `Overwrite: F` ([§9.4](#94-copy-and-move)) |
| `423` | `PermissionDenied` | locked by another client (locks are not implemented here) |
| `507` | `Io` (other) | insufficient storage |
| 3xx except `304` | `Io` (other) | with the redirect message ([§8.2](#82-redirects)) |
| anything else | `Io` (other) | |

A streamed transfer cannot return an `AppError` from `Read` / `Write`, so `status_to_io_error`
produces an `io::Error` whose text is the `AppError` message and whose kind is `PermissionDenied`
(`401`, `403`, `407`, `423`), `NotFound` (`404`, `410`) or `Other`. The download checks the status
before the first byte, so an error page is never delivered as file content; the upload learns it
at `flush`.

`error::map_reqwest_error` (a request that produced no response), in this order:

| Condition | Becomes |
| --- | --- |
| a timeout | `Io(TimedOut)` |
| a connect-stage failure | `Io(ConnectionRefused)` |
| the text contains `certificate`, `tls` or `handshake` | `AuthenticationError` |
| anything else | `Io(Other)` |

The third row is a text match and documented as best effort. **A certificate refused by
`TofuCertVerifier` does not reach it**: `reqwest` classifies the failed handshake as a connect-stage
error, so it becomes `Io(ConnectionRefused)` with the text `PROPFIND /: error sending request for
url (https://…)`, and the verifier's own message (`unknown server certificate` / `server certificate
mismatch`, [§5](#5-https-and-certificate-verification-tofu)) does not appear in it (measured against
wsgidav with a `Strict` client, for both `New` and `Mismatch`, 2026-10-31). The user therefore sees a
connection error rather than a certificate error. `ConnectionRefused` is not a kind that
`try_exists` reads as "absent". A GET or
PUT whose request fails outright is reported as `Io(Other)` with the underlying error text, without
this mapping.

The outcome of an `Overwrite: F` `412` is not an error at all: `copy` and `mv` return
`CopyMoveOutcome::DestinationExists`, and the caller decides ([§9.4](#94-copy-and-move)).

---

## 9. Operations

### 9.1 Mapping

| Operation | WebDAV |
| --- | --- |
| list | `PROPFIND` `Depth: 1` on the collection (URL with trailing `/`), own entry removed, sorted folders first then by name ignoring case ([§9.2](#92-listing-and-lookup-propfind)) |
| stat | `PROPFIND` `Depth: 0`; `404` / `410` is "absent", anything else is an error |
| read | `GET` → `transfer::open_read` |
| write | `PUT` → `WebDavWriter`; **an existing file is replaced**, there is no precondition |
| new folder | `MKCOL` |
| new file | `PUT` with an empty body and `If-None-Match: *` ([§9.3](#93-new-files-and-writing)) |
| rename | `MOVE` to a sibling with `Overwrite: F` |
| duplicate | `COPY` to the new name with `Overwrite: F` |
| copy, move | `COPY` / `MOVE`, one request per item ([§9.4](#94-copy-and-move)) |
| delete | `DELETE`, recursive on the server ([§9.5](#95-delete)) |
| remove an empty folder | not implemented: `DELETE` takes the whole collection, so "fails if not empty" cannot be met (#2029) |
| set the modified time | not supported ([§9.6](#96-timestamps-and-attributes)) |

Create, rename and duplicate need no existence check of their own: `put_empty`, `rename` and
`duplicate_item` rely on the `412`. `rename` and `duplicate_item` turn `CopyMoveOutcome::DestinationExists`
back into `AlreadyExists` (`expect_completed`); without that a refused rename would look like a
success.

**One request per item (#960).** Delete, copy, move, rename and duplicate do not first ask whether
the target is a collection or whether the destination exists. The trailing `/` comes from the
redirect retry ([§8.2](#82-redirects)), `Depth` is left to the protocol default, and the
destination is tested by `Overwrite: F`.

**Request headers.** The headers NextFiler sets are the eight `.header(` calls of `client.rs` and
`transfer.rs` (counted by search; one of them is the `Authorization` in `request`):

| Request | Headers NextFiler sets | Not sent |
| --- | --- | --- |
| all | `Authorization` (Basic or Digest) when the client has credentials | — |
| `OPTIONS` (certificate probe, `refresh_auth_for_transfer`) | — | body |
| `PROPFIND` | `Depth: 0` or `1`; `Content-Type: application/xml; charset=utf-8`; the body `PROPFIND_BODY` | — |
| `MKCOL` | — | body, `Content-Type` |
| `PUT` (`put_empty`) | `Content-Length: 0`; `If-None-Match: *` | — |
| `PUT` (`WebDavWriter`) | `Content-Length` when `size_hint` is known, otherwise `reqwest` chooses chunked | `If-None-Match`, `If-Match`: an upload replaces whatever is there |
| `GET` | — | `Range` (no resume), `Accept-Encoding` (no decompression is built in) |
| `DELETE` | — | `Depth` (the default, infinity, is what a collection delete means) |
| `COPY`, `MOVE` | `Destination` (absolute URL, port always explicit); `Overwrite: T` or `F` | **`Depth`** (the default is infinity, correct for a collection and meaningless for a file; `Depth: 0` would copy a collection without its contents and makes `MOVE` fail with `400`), **`If`** (so a `412` means "the destination exists" and nothing else) |

`PROPFIND_BODY` requests five properties and not `allprop`, which also returns server-specific
properties: `resourcetype`, `getcontentlength`, `getlastmodified`, `displayname` and
`creationdate`.

### 9.2 Listing and lookup (PROPFIND)

`propfind::parse_multistatus` turns the answer into `DavEntry` values:

- Elements are matched by local name, so `d:`, `D:`, `lp1:` and no prefix all work.
- A `<response>` can hold several `<propstat>`. **Only properties of a 2xx propstat are used**
  (the property a server cannot supply, for example `getcontentlength` of a collection or
  `creationdate` on servers that lack it, comes back in a 404 propstat and must not overwrite the
  rest). A propstat without `<status>` is kept.
- A response that ends inside a `<response>` is an error (`truncated PROPFIND XML`), not a short
  list; malformed XML is `Io`.
- The answer must be a 2xx; the body is read whole before parsing, and a listing is delivered to the
  sink in one batch.
- A folder is a `<resourcetype>` that contains `<collection>`.

How an entry becomes a `FileItem` (`to_file_item`):

| Field | From |
| --- | --- |
| name | **the last segment of the `<href>`**, percent-decoded, never `displayname` (a server may omit it or disagree with the path); the root is `/` |
| type | `Directory` for a collection, otherwise `File`. WebDAV has no link type |
| size | `getcontentlength`; 0 for a folder or when missing / unparsable |
| modified | `getlastmodified`, RFC 2822 (`Tue, 01 Jul 2025 10:00:00 GMT`), with an ISO 8601 fallback |
| created | `creationdate` (#1748), ISO 8601. **The Unix epoch is dropped as "no value"** |
| attributes | always 0 |

Dates carry their own offset, so unlike FTP there is no zone guess. A date before 1970 is dropped.
`creationdate` is an optional property (RFC 4918 §15.1); adding it to the request did not break
`PROPFIND` on wsgidav or Nextcloud. Nextcloud returns it for collections with the value
`1970-01-01T00:00:00Z`, which `parse_creation_date` discards; without that every folder would be
listed as created in 1970.

An `<href>` is an absolute path or an absolute URL (IIS sends the latter) and is reduced to a
server path by `href_to_server_path`. In a listing the entry whose path equals the requested folder
(`normalize_server_path`, which does **not** decode, so a folder named `100%20off` is compared
correctly) is dropped: `Depth: 1` includes the collection itself (RFC 4918 §9.1).

### 9.3 New files and writing

`create_file` sends `PUT` with `Content-Length: 0` and `If-None-Match: *` (RFC 7232 §3.2). If the
name exists the server answers `412` and leaves the file alone; `put_empty` maps that to
`AlreadyExists` (#2627). `supports_exclusive_create` is therefore `true`, and *New File*, checksum
file creation and text conversion treat what `create_file` reserved as their own. **This
guarantee is the server's**: one that ignores `If-None-Match` empties an existing file. It was
confirmed on wsgidav and Nextcloud.

`open_write` is a plain `PUT` of the whole file in one request. Plain WebDAV has no upload session,
and Nextcloud's chunked upload is not used. The body is not held in memory ([§7](#7-threads)). When
the size is known `Content-Length` is stated, because some NAS devices and older IIS do not accept
a chunked request body (a comment in `WebDavWriter::start`); otherwise `reqwest` falls back to
chunked. `requires_create_before_write` is `false`: the file does not need to exist. A missing parent
collection gives `409` → `InvalidPath`.

Cancel is checked before each `write`; a cancelled upload returns `ErrorKind::Other`
(`Interrupted` would make `write_all` retry forever) and drops the sending side of the channel
(`WebDavWriter::abort`). **Dropping it ends the body normally instead of aborting the request**
(`ChunkStream` returns `None`), so the server may store what it has received. Measured against
wsgidav 4.3.5 on 2026-10-31: 1,000 bytes written, then cancelled — the file existed afterwards with
those 1,000 bytes and `GET` answered `200`, both without a size (chunked) and with
`Content-Length: 10000`. A writer dropped without `flush` finalizes the same way.

### 9.4 Copy and move

`supports_native_transfer` is `true` because both `COPY` and `MOVE` are implemented, so a copy or
move **inside one connection** is a server-side request with no download or upload.
`use_native_transfer` requires the same file system instance (`Arc::ptr_eq`): two WebDAV servers, or
the same server registered again with another credential, go through the shared cross-file-system
streaming path (copy = download + upload, move = copy + delete).

Because the job layer does not resolve conflicts on the native path, **the file system does**
(`transfer_resolving_conflict`):

1. `COPY` / `MOVE` with `Overwrite: F`. If it completes, done.
2. On `412` (`CopyMoveOutcome::DestinationExists`) the conflict resolver is asked. The comparison
   shown in the dialog costs two `PROPFIND` `Depth: 0` (source and destination); once the user has
   chosen "for all", that step is skipped.
3. *Overwrite* reads the kind of both sides (two `PROPFIND` `Depth: 0`) and, when both are files,
   sends the same request again with `Overwrite: T`. With a folder on either side nothing more is
   sent: both items stay, the item is listed with the reason, and the transfer goes on (#3423). The
   server deletes the destination first when it gets `Overwrite: T`, whatever it is (RFC 4918
   §9.8.4 / §9.9.3; measured on wsgidav for `COPY` and `MOVE`). A kind that cannot be read stops the
   transfer, also when the `207` has no `resourcetype` in a 2xx `propstat`. *Skip* leaves the item (it is not
   reported as copied); *Cancel* stops the job; *Keep both* tries candidate names from
   `resolve_duplicate_name`, each with `Overwrite: F`, at most `KEEP_BOTH_MAX_ATTEMPTS` = 100.

An `Overwrite: T` that still gets `412` is an error. Items are handled one by one; progress is
counted in items, not bytes, and the cancel flag is read between items. The call does not report
the destination names it chose, so a native copy or move is not recorded for Undo.

**This design depends on the server honoring `Overwrite: F`** (RFC 4918 §10.6 requires it). A server
that ignores it overwrites the destination and answers `2xx`, and the user is never asked. It was
verified on wsgidav and Nextcloud (`live_copy_conflict_respects_skip_and_overwrite`).

### 9.5 Delete

`DELETE` is permanent and, on a collection, takes everything below it (RFC 4918 §9.6) in one
request. `delete_items` returns no trashed items, so the file system records nothing for Undo.
`supports_permanent_delete` is `true`. Items are deleted one by one, a partial failure reports what
was deleted (#1764), and `Shift+Delete` is the same operation.

`supports_virtual_trash` is `true` (#1434): a normal delete sets the items aside in Virtual Trash
while `[file_operations] virtual_trash_days` is above 0, as for SFTP
([SFTP §9.3](sftp.md#93-delete)). **The exception is Nextcloud and ownCloud.** WebDAV cannot be
asked whether the server has a trash bin, so `has_server_trashbin` recognises it by the path: any
server path that contains `/remote.php/` (compared in lower case). There `DELETE` already moves the
item to the server's trash, and a Virtual Trash copy would download everything first for nothing, so
`supports_virtual_trash` is `false` and a normal delete is a plain `DELETE`.

### 9.6 Timestamps and attributes

- **Nothing can be changed.** `timestamp_change_support` is not overridden and stays
  `TimestampSupport::None`, so the timestamp dialog is closed for WebDAV. `getlastmodified` is a
  protected property (RFC 4918 §15.7), `PROPPATCH` is not implemented, and `update_timestamps`
  answers `Unsupported` if it is ever reached.
- Modified and created times are shown as the server reports them ([§9.2](#92-listing-and-lookup-propfind)).
- Windows attribute bits do not exist; `set_attributes` does nothing.

### 9.7 Names

- Paths are percent-encoded per segment when a URL is built (`encode_path`, which is
  `encode_url_path`): everything except letters, digits and `-._~` is escaped, `+`, `#`, `&`, spaces
  and non-ASCII included, and `/` is kept. An empty path becomes `/`. The `Destination` URL is built
  the same way. An `<href>` is decoded per segment, so a segment that fails to decode stays encoded
  without failing the listing; `%2F` decodes to a separator.
- `name_equivalence` is `Exact` (#970): names that differ only in case are different items. Some
  servers treat paths case-insensitively; declaring `Exact` makes a conflict with a name that differs
  only in case visible before the request, and the `412` of `MOVE` stays the safety net.
- The request URL always names the port (`https://host:443/…`); the URL given to other applications
  omits the default port ([§10](#10-opening-an-item-and-external-open)).

---

## 10. Opening an item and external open

`FileExecuteController::open_directly` (reached from `Enter`, double-click, `X` and *Open*) checks
the capabilities of the file system in a fixed order. WebDAV has no shell capability but has
`as_web_openable`, so **the temporary-copy route used for SFTP and FTP ([SFTP §10.1](sftp.md#101-opening-an-item))
does not apply**: the item is not downloaded. `web_open_uri` decides what is opened:

- If the file name is an Office document (`office_uri::is_office_document`) and `document_url`
  succeeds, the URL is wrapped in an Office URI (`ms-excel:ofe|u|<url>`, …) and the desktop
  application opens the file directly.
- Otherwise `browser_url` is given to the default handler, normally the browser.

Both URLs are the same string, `WebDavClient::web_url`:
`domain::cloud_web_url::webdav_web_url` — `https` or `http` by `secure`, host, the port **unless it is
the default of that scheme** (443 for HTTPS, 80 for plain; 80 on HTTPS is kept), the path
percent-encoded per segment. **Credentials are never included.** The path copy command uses the
same function. Neither method touches the network.

`document_url` is allowed only for a connection Office is known to open (`office_can_open`):

| Connection | Office | Why |
| --- | --- | --- |
| plain HTTP, anonymous | yes | Office sends `OPTIONS`, `LOCK`, `GET`, `PROPFIND`, `UNLOCK` and opens it in Protected View |
| plain HTTP, Basic or Digest | no | Office does not send credentials and gives up at `401` |
| HTTPS, anonymous, chain valid for Windows (`platform_trusted`) | yes | same sequence as plain |
| HTTPS, anonymous, accepted only by TOFU | no | Office ends the TLS handshake; the server sees no request |
| HTTPS, Basic or Digest | no | Office passes TLS and never sends `Authorization` |

The rows come from the table in `filesystem.rs` and were observed in the running application
(#1030, #1035). `ShellExecuteW` reports success as soon as the URI is handed over, so a failure
cannot be detected afterwards; this is why only combinations known to work are offered, and
everything else falls back to the browser, which asks for credentials on a `401` and warns about a
certificate it does not trust. The decision uses only values fixed at connection time.

`[[open_rules]]` do not apply (a WebDAV row is not an OS path). The *Edit* command (`E`) fetches
the file, lets the user change it and writes it back, by the same "fetchable remote" predicate as
for SFTP and FTP.

---

## 11. Server compatibility

Behavior that shaped the code. It is recorded in comments in the source and in the header of
`live_server_test.rs`; none of it is re-measured by CI. On 2026-10-31 (#2827) the ten `live_*` tests
were run again and passed against wsgidav 4.3.5 (plain, self-signed HTTPS, Digest-only plain) and
Nextcloud 33 (plain, `/remote.php/dav/files/alice`); on that Nextcloud, `PROPFIND` of `/` answered
`405` while `/remote.php/dav/files/alice` and `/remote.php/webdav` answered `207`, and a `DELETE`d
file appeared in `/remote.php/dav/trashbin/alice/trash`. The Apache and IIS rows were not
re-measured.

| Server or situation | Behavior | Handled by |
| --- | --- | --- |
| wsgidav 4.3.5 (plain, self-signed HTTPS, Digest-only plain) | all ten `live_*` tests pass (2026-10-31); with Digest-only HTTPS only the seven tests that existed on 2026-07-23 are recorded as passing; collection `DELETE` without `/` answers `204` with no redirect; `COPY` / `MOVE` without `Depth` copy the whole tree; `MOVE` of a collection with `Depth: 0` is `400`; an existing destination with `Overwrite: F` is `412` | [§9.1](#91-mapping) |
| Nextcloud 33.0.6 under `/remote.php/dav/files/<user>/` | all `live_*` tests pass; `creationdate` of a collection is the Unix epoch; `DELETE` goes to the server trash | [§9.2](#92-listing-and-lookup-propfind), [§9.5](#95-delete) |
| Apache `mod_dav` | a collection requested without `/` is redirected; `Location` may be `http://` behind a TLS-terminating proxy; escaping of `( ) + , &` differs from ours; Digest nonce lifetime 300 s by default | [§8.2](#82-redirects), [§4](#4-authentication) |
| IIS | `<href>` may be an absolute URL; older versions do not accept a chunked request body | [§9.2](#92-listing-and-lookup-propfind), [§9.3](#93-new-files-and-writing) |
| Apache with `AuthDigestNcCheck On` | `nc` must arrive in order; parallel transfers assembled at the same time may not | [§12](#12-limitations) |
| Digest-only server (`accept_basic: false`) | the first request gets `401` and is repeated once with Digest | [§4](#4-authentication) |

---

## 12. Limitations

- No locking (`LOCK` / `UNLOCK`): a file locked by another client answers `423`, shown as permission
  denied ([§8.3](#83-errors)). Office does lock when it opens a file directly ([§10](#10-opening-an-item-and-external-open)).
- No versioning (DeltaV), no `PROPPATCH`, no search (`SEARCH`), no ACL and no quota properties.
- No Nextcloud or ownCloud extension: no chunked upload, sharing API, trash bin browsing or change
  notification. Large files travel in one `PUT`, and a transfer that fails starts again from the
  beginning (no `Range`).
- One user per scheme, server and port ([§2](#2-addresses-and-endpoint-identity)).
- The base path is not remembered and does not confine navigation: `Up` can reach `/`, which a
  server such as Nextcloud may refuse ([§2](#2-addresses-and-endpoint-identity)).
- No CA verification: after a certificate renewal, requests fail until the user connects through the
  dialog again ([§5](#5-https-and-certificate-verification-tofu)).
- The design relies on `Overwrite: F` and `If-None-Match: *` being honored; a server that does not
  honor them overwrites silently ([§9.3](#93-new-files-and-writing), [§9.4](#94-copy-and-move)).
- `405` is reported as `AlreadyExists` whatever the method ([§8.3](#83-errors)).
- Cancelling an upload, or an upload whose writer is dropped without `flush`, can leave the part
  already sent on the server as the file ([§9.3](#93-new-files-and-writing)).
- A base path pasted with percent-escapes is not decoded and fails the credential check
  ([§3.2](#32-flow)).
- Several transfers assembled at once may use `nc` values out of order, which a server with strict
  `nc` checking rejects; serializing them was judged too costly (`authorized_request`).
- A listing is read whole into memory and shown in one batch ([§9.2](#92-listing-and-lookup-propfind)).
- The size of a native copy or move is not reported in bytes, only items ([§9.4](#94-copy-and-move)).
- The timestamps cannot be changed ([§9.6](#96-timestamps-and-attributes)).
- Links have no representation: every item is a file or a folder.
- Office can open a file directly only on an anonymous connection ([§10](#10-opening-an-item-and-external-open)).
- Not covered by tests in CI: TLS end to end and Digest against a real server ([§13](#13-tests)).

---

## 13. Tests

| Test | Server | Runs in CI | Covers |
| --- | --- | --- | --- |
| unit tests in `client` | `mockito` | yes | URL building and escaping, `href` handling, Basic header, redirect retry and its conditions, `COPY` / `MOVE` headers (`Depth` absent, `Overwrite`, `Destination` follows the source), Digest learning, same-nonce stop, `nc`, `refresh_auth_for_transfer`, retirement, `If-None-Match` |
| unit tests in `digest` | none | yes | challenge parsing, algorithm choice, RFC 7616 / RFC 2617 / RFC 2069 test vectors |
| unit tests in `propfind` | none | yes | prefixes, 404 propstats, absolute `href`, `creationdate` and the epoch, truncated and malformed XML, dates |
| unit tests in `error`, `transfer`, `repository`, `connections` | `mockito` where HTTP is needed | yes | status → `AppError`, redirect message, writer states and cancel, profile store, registration, restart, retirement, `forget` removing the certificate record |
| unit tests in `filesystem` | `mockito` | yes | one request per item, conflict resolution (overwrite, skip, keep both, cancel), `412` → `AlreadyExists`, `try_exists`, the Office matrix (`office_can_open`), Nextcloud trash path |
| `webdav_connect_dialog`, `cert_tofu`, `cloud_web_url`, `virtual_path`, `connect_dialog_for` | none | yes | input validation, the trust store and verifier and whether a certificate record is shared with another profile (`cert_tofu`), URL for other applications, parsing and display, routing of an unconnected address |
| `webdav_filesystem::live_server_test` (`live_*`, fourteen tests) | any WebDAV server named by `NEXTFILER_WEBDAV_*` | no (`#[ignore]`) | listing, base path, create / upload / copy / move / delete, collection copy and move with children, addressing of special names, conflict choices, large file streaming, Digest negotiation, the Office link verdict, exclusive create |

There is no in-process WebDAV or TLS server. `mockito` serves plain HTTP only, so the TLS paths are
tested by injecting a captured certificate (`set_captured_cert_for_test`) and by the live tests.

The live tests need a server and exit successfully, checking nothing, when `NEXTFILER_WEBDAV_HOST`
is unset. The variables are described at the top of `live_server_test.rs`:

| Variable | Meaning |
| --- | --- |
| `NEXTFILER_WEBDAV_HOST` | host name; required |
| `NEXTFILER_WEBDAV_PORT` | port; default 443, or 80 with `NEXTFILER_WEBDAV_PLAIN` |
| `NEXTFILER_WEBDAV_PATH` | base path; default `/` |
| `NEXTFILER_WEBDAV_USER`, `NEXTFILER_WEBDAV_PASS` | credentials; without a user the connection is anonymous |
| `NEXTFILER_WEBDAV_PLAIN` | when set, `webdav://` instead of `davs://` |
| `NEXTFILER_WEBDAV_EXPECT_DIGEST` | when set (to any value), the Digest test requires the switch to Digest |
| `NEXTFILER_WEBDAV_EXPECT_OFFICE_LINK` | `1` or `0`: the expected verdict of `document_url` |

```
cargo test --lib webdav_filesystem::live_server_test -- --ignored --nocapture
```

The write tests create a working collection under the base path and remove it afterwards. The
configurations recorded in the file header are wsgidav 4.3.5 (plain, self-signed HTTPS, and both
Digest-only) and Nextcloud 33 over plain HTTP under `/remote.php/dav/files/<user>`.
