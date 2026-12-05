# FTP / FTPS Specification

How NextFiler reads and writes files on an FTP server, in plain text or over TLS (#871). The
implementation is `src/infrastructure/ftp_filesystem.rs` and `ftp_filesystem/`, built on the
connection file system base (#890, `src/infrastructure/connection_filesystem.rs` and
`connection_filesystem/pool.rs`). Certificate trust is `src/infrastructure/cert_tofu.rs`, shared
with WebDAV over HTTPS. The connect dialog is `src/presentation/dialogs/ftp_connect_dialog.rs` and
the connection flow is `src/presentation/dialogs/connect_flow.rs`.

> [!IMPORTANT]
> Four things set FTP apart from the other connection file systems.
>
> 1. **FTPS is explicit only.** `ftps://` connects to the normal FTP port and upgrades with
>    `AUTH TLS`. Implicit FTPS (TLS from the first byte, usually port 990) is not supported
>    ([§5](#5-ftps-and-certificate-verification-tofu)).
> 2. **The server's certificate is pinned on first use, not checked against a CA.** Self-signed
>    and in-house certificates connect the same way as public ones
>    ([§5](#5-ftps-and-certificate-verification-tofu)).
> 3. **There is no stat command.** Every single-item lookup lists the parent folder with `LIST` and
>    parses the text the server sends ([§9.2](#92-listing-and-lookup)).
> 4. **Creating a new file empties an existing one of the same name.** FTP has no exclusive
>    create, so features that must not touch an existing file refuse to run on FTP
>    ([§9.3](#93-new-files)).

The user-facing description is in [Cloud Storage and Network Setup](../../../user/cloud-setup.md#ftp--ftps).

---

## 1. Structure

```
Presentation
  FtpConnectDialog          host / port / username / password / FTPS / anonymous / save credentials
  ConnectFlow::connect_ftp  dialog → certificate check (FTPS) → credential check → register
  ConnectionsDialog         Manage Connections: New / Edit / Disconnect / Delete (#1329)

Application
  FtpSchemeProvider         resolves VirtualPath::Ftp to the holder's file system

Infrastructure
  FtpConnections            one per process: certificate store, repository, file system cache
  ConnectionFileSystem<FtpProvider> + ConnectionPool<FtpProvider>
                            FileSystem / WritableFileSystem over a pool of sessions (#890)
  FtpProvider               ConnectionProvider: one call per protocol operation
  session                   connect, TLS upgrade, login, error mapping
  transfer                  FtpReader / FtpWriter: data connection ↔ std Read / Write
  repository                profile JSON + DPAPI credential file
  cert_tofu                 TrustedCertsStore and the rustls verifier (shared with WebDAV)
```

| Crate | Version | Role |
| --- | --- | --- |
| `suppaftp` | 13.1.0 | FTP client, synchronous API, `rustls-aws-lc-rs` feature for TLS |
| `rustls` | (through `suppaftp`) | TLS for the control and data connections |

`suppaftp` itself is pure Rust and its TLS reuses the `aws-lc-rs` already in the dependency tree
(shared with rustls and reqwest). That brings a C dependency, `aws-lc-sys`, which the project
accepted in #3353.

---

## 2. Addresses and endpoint identity

```
ftp://<user>@<host>:<port>/<path on the server>     plain text
ftps://<user>@<host>:<port>/<path on the server>    explicit TLS
```

`VirtualPath::Ftp { host, port, user, path, secure }` (see
[Virtual paths](../../architecture/virtual_path.md)). Both schemes default to port 21. `user@` and
the path are optional; the path is percent-decoded per segment. The last `@` before the path ends
the user name, so a user name that is an e-mail address works
(`ftps://alice@example.org@ftp.example.net/pub` is user `alice@example.org` on
`ftp.example.net`). The bracketed IPv6 form is not supported by the parser. The provider receives
the server path as
`VirtualPath::fs_boundary_path()` and only normalizes `\` to `/` (`to_remote_path`); passing the
canonical URL there instead is a caller bug, caught by `debug_assert_server_path` in debug builds.

**An endpoint is `(scheme, host, port)`. The user name is not part of it** (`endpoint_profile`, the
single source of the identity). Consequences:

- `ftp://h:21` and `ftps://h:21` are two endpoints, with two profiles and two credentials, even
  though they reach the same server.
- One endpoint holds one profile and one credential. Connecting to it as another user through the
  dialog overwrites the earlier one.
- An address whose user name differs from the saved connection's is "not connected" (#3337): it is
  not resolved to the saved connection, and the connect dialog opens filled in from the address. An
  address without a user name uses the saved connection. The names are compared exactly, case
  included, so `Alice@host` does not use a connection saved as `alice` even on a server that ignores
  case. Several saved rows for one endpoint (only possible by editing the file by hand) are refused
  as not connected (`ConnectionNotRegistered`) whatever the address's user, because they share the
  endpoint's one credential: connecting again leaves one row, while the advice of
  `ConnectionAmbiguous` (add the user name) could not choose one. `FtpConnections::resolve` chooses
  the row with `select_endpoint_profile` (`infrastructure::connection_filesystem`).
- The credential key is `<scheme>_<host>_p<port>` (`ConnectionProfile::credential_key`, characters
  other than letters, digits and `-` become `_`), for example `ftps_example_com_p21`.

The certificate record is keyed differently, by `host:port` only ([§5](#5-ftps-and-certificate-verification-tofu)).

---

## 3. Connecting

### 3.1 Entry points

All entry points end in `ConnectFlow::connect_ftp`:

| Entry point | Route | Initial values in the dialog |
| --- | --- | --- |
| *Network > Connect to FTP Server...* | `ModalDialogKind::FtpConnect` → `NetworkHandler::open_ftp_connect` | none: port 21, *Use FTPS* on |
| An `ftp://` or `ftps://` address typed in the address bar or in the go-to dialog, for an endpoint that `FtpConnections::resolve` cannot resolve | `KeyboardHandler::connect_dialog_for` (#2720) → `ModalDialogKind::FtpConnect` → `open_ftp_connect` | host, port and user from the address; *Use FTPS* follows the scheme, so `ftp://` opens with it off |
| *Manage Connections > New > FTP / FTPS...* and *Edit* | `ConnectFlow::connect` | *Edit*: host, port, user and *Use FTPS* of the saved profile |

`connect_dialog_for` does not look at the kind of resolve error: any `Err` opens the dialog.

The dialog never fills in a password or the *Anonymous connection* box. *Edit* of an anonymous
connection therefore opens with the user name `anonymous` and an empty password; the user ticks
*Anonymous connection* again (or types a password).

### 3.2 Flow

`ConnectFlow::connect_ftp`:

1. `FtpConnectDialog` collects host, port, user, password, *Use FTPS (TLS) (recommended)*, *Anonymous
   connection* and *Save credentials* (`collect_result`). Host and user are trimmed (tabs and
   full-width spaces included, #2510); the password is kept as typed. An empty port means 21; `0`
   and values above 65535 are rejected. With *Anonymous connection* the user and password boxes are
   disabled and ignored ([§4](#4-authentication)). With *Use FTPS* off, a warning that plain FTP is
   not encrypted is shown.
2. **Certificate check (FTPS only)** — `FtpConnections::probe_cert` connects, upgrades to TLS,
   captures the server certificate during the handshake and disconnects before logging in
   ([§5](#5-ftps-and-certificate-verification-tofu)). An unknown or changed certificate asks the
   user; *No* ends the flow.
3. **Credential check** — `probe_auth` opens one full session (connect, TLS for FTPS, `USER` /
   `PASS`, `TYPE I`) and closes it with `QUIT`. A wrong password fails here, before anything is
   saved.
4. `register` saves the profile, saves or deletes the credential ([§6](#6-what-is-saved)), builds
   the file system and caches it under the credential key. It does not connect. If the endpoint is
   already cached with the same user name and credential, it returns the cached file system
   instead; otherwise it replaces it and retires the old one ([§8.1](#81-the-pool), #2877).
5. The pane navigates to `/` of the endpoint. The first listing opens the first pooled session.

A failure in steps 2–4 is shown as *FTP Connection Error* with the localized error and ends the
flow; the dialog does not reopen.

### 3.3 After a restart

`FtpConnections::resolve(host, port, secure)` returns the cached file system, or builds one from
the saved profile and credential. If either is missing it returns `ConnectionNotRegistered`; an
address typed by the user then leads to the dialog ([§3.1](#31-entry-points)). A connection saved
without credentials — anonymous ones included — therefore needs the dialog again after every
restart.

---

## 4. Authentication

`session::authenticate`. FTP accepts a user name and password only.

| Dialog choice | Credential | Sent |
| --- | --- | --- |
| user name + password | `UsernamePassword` | `USER <name>` / `PASS <password>` |
| *Anonymous connection* | `UsernamePassword { anonymous, anonymous@nextfiler }` | `USER anonymous` / `PASS anonymous@nextfiler` |

- The user name comes from the profile; if that is empty, from the credential.
- An anonymous connection is an ordinary credential with fixed values, saved like any other
  ([§6](#6-what-is-saved)). The address shows the user `anonymous`.
- `authenticate` also accepts no credential at all and logs in anonymously, but no current route
  passes `None`: the dialog always builds a credential and `resolve` refuses a profile without one.
- Any other `Credential` kind (key, agent, token, OAuth, …) fails with `AuthenticationError("FTP
  requires a username/password or anonymous login")`.
- After login the session switches to binary mode (`TYPE I`) once; files are never converted as
  text.

A rejected login (`530`) becomes `AuthenticationError` with `error-detail-credentials-rejected` and
the server's reply text ([§8.3](#83-errors-and-reconnection)).

---

## 5. FTPS and certificate verification (TOFU)

**Explicit TLS.** `session::establish` opens the control connection in plain text, reads the
`220` greeting and, for `ftps://`, sends `AUTH TLS`, performs the TLS handshake, then `PBSZ 0` and
`PROT P` (`suppaftp`'s `into_secure`). `PROT P` makes every data connection TLS too, so listings
and file contents are encrypted as well as the password. All of this happens before `USER`, so the
password never crosses the network in plain text on an `ftps://` connection.

The TLS configuration is `cert_tofu::build_tofu_tls_config`: rustls with the aws-lc-rs provider (`http_client::crypto_provider`) and
its safe default protocol versions, and a custom `ServerCertVerifier` (`TofuCertVerifier`):

- The leaf certificate is identified by its **SHA256 fingerprint over the DER**, written
  `SHA256:` followed by upper-case hex (not the base64 form SSH uses).
- **The verifier itself checks no CA chain and no host name**; the fingerprint replaces both. The
  handshake signature is still verified, so a server must hold the private key of the certificate
  it shows. Windows' verification is the other way in (next item).
- FTPS passes `WindowsChainVerifier` (`ftp_filesystem/session.rs:establish`), as WebDAV does. During
  the handshake Windows says whether the chain is valid **for this host name**, and the answer is
  stored in `CapturedCert::platform_trusted` (#1035, #3223). A certificate Windows verifies is
  accepted whatever the record says (`New`, `Match` or `Mismatch`), `Strict` included, so a
  renewed public certificate raises no warning. The chain is judged on every full handshake, the
  data connections' included, so an expiry or a cached revocation counts at once. The check does not
  go to the network: AIA is not fetched, revocation is read from the cache only and an unknown
  status passes. No public key is pinned: `certbot` creates a new key at each renewal by default.
- Fingerprints are stored per `host:port` in `%APPDATA%\nextfiler\ftp_trusted_certs.json` (plain
  JSON; a fingerprint is not secret). WebDAV uses its own file, so trusting a host for one protocol
  does not trust it for the other.

A certificate Windows verifies for the host is accepted in every row, with no dialog; the dialog
records its fingerprint unless the status is `Match`. A fingerprint recorded this way carries the
`WIN:` prefix (`WIN:SHA256:HEX`, `ACCEPTED_BY_WINDOWS_PREFIX`) because the user never approved it;
it is never a reason for `Strict` to accept the certificate. A user's approval stays a plain
`SHA256:HEX`. Existing records are not rewritten. The table is for a certificate Windows cannot
verify.

| Status | Meaning | Normal connection (`Strict`) | Dialog |
| --- | --- | --- | --- |
| `New` | no record for `host:port` | rejected: `unknown server certificate (not yet trusted)`; accepted if Windows verifies it | *Verify FTPS Server Certificate*: the host, the subject, the issuer (`self-signed` when the certificate is truly self-signed: same issuer and subject name and a signature that verifies with its own key) and the fingerprint; none if Windows verifies it |
| `Match` | same as the record | accepted | none |
| `AcceptedByWindows` | the record is marked `WIN:` (Windows accepted it without a prompt, the user did not approve it) and the certificate is the same | accepted if Windows verifies it, otherwise rejected: `server certificate is no longer verified by Windows (accepted without a prompt before)` | the first-use prompt, whose default button is always **No**; none if Windows verifies it |
| `Mismatch { stored }` | differs from the record | rejected: `server certificate mismatch (possible man-in-the-middle)`; accepted if Windows verifies it | the warning with both fingerprints, the subject and the issuer; the default button is **No** (#3222; for `New` it is Yes, or No while the records could not be read, #3277); none if Windows verifies it |

The verifier's rejection travels through the socket, so it reaches the caller as
`AppError::Io` of kind `InvalidData` carrying the message above (measured against pyftpdlib), not
as an authentication error. `InvalidData` is not a disconnect kind, so the pool does not retry it.

The scheme has to match what the server offers (measured against pyftpdlib):

| Address | Server | Result |
| --- | --- | --- |
| `ftps://` | no TLS | `500 Command "AUTH" not understood.` → `Io(Other)`; the certificate probe fails, the dialog shows the error |
| `ftp://` | TLS required | the server refuses the login; the error depends on its reply ([§8.3](#83-errors-and-reconnection)): pyftpdlib's `550 SSL/TLS required on the control channel.` → `Io(Other)`, a server that answers `530` (vsftpd can) → `AuthenticationError` |

The probe (`probe_cert`, mode `CaptureOnly`) accepts any certificate so that the handshake
completes without a credential, records what it saw, sends `QUIT` and disconnects. On *Yes* to a
`New` or `Mismatch` certificate, `trust_cert` records the presented fingerprint, replacing the old
one. Writing the record, a failed write (the certificate is then trusted for this session only,
`trust_for_session`, #2876), and an unreadable `ftp_trusted_certs.json` (set aside as
`.invalid`, #2875) behave exactly as the SFTP host key store; see
[SFTP §5](sftp.md#5-host-key-verification-tofu).

Every other connection — the credential check, the pool, a restart — uses `Strict`. A certificate
that changes after the dialog (a renewal included) therefore makes listings fail until the user
connects through the dialog again and accepts the new one. Typing the address again does not open
the dialog, because `resolve` still succeeds for the saved endpoint; the user has to go through
*Network > Connect to FTP Server...* or *Edit* in Manage Connections.

**One record, two schemes.** The record key has no scheme, so `ftp://h:21` and `ftps://h:21` share
it (only `ftps://` ever reads it). *Delete* in Manage Connections removes the record for that
`host:port` unless another saved profile still uses the same host and port
(`trust_record_is_shared_with_other_profile`). Without that check, editing a connection from
`ftp://` to `ftps://` on port 21 — which keeps the port — would delete the certificate just
accepted for the new connection when the old profile is removed.

---

## 6. What is saved

`repository::FtpConnectionRepository` delegates to the shared stores described in
[Credentials](../auth/credentials.md).

| File | Contents | Protection |
| --- | --- | --- |
| `%APPDATA%\nextfiler\connections\ftp.json` | the profiles of both schemes: scheme (`ftp` / `ftps`), host, port, user name, credential kind | none (no secret) |
| `%APPDATA%\nextfiler\<scheme>_<host>_p<port>.dat` | the credential: user name and password | DPAPI, tied to the Windows account |
| `%APPDATA%\nextfiler\ftp_trusted_certs.json` | certificate fingerprints ([§5](#5-ftps-and-certificate-verification-tofu)) | none |
| `%APPDATA%\nextfiler\ftp_trusted_certs.json.invalid` (`.invalid.1`, …) | a copy of a certificate file that could not be parsed | none |

*Save credentials* is a statement of state, not "do nothing": clearing it **deletes** an existing
`.dat` (`register`). Otherwise an edit that clears the box would keep reconnecting with the old
password after a restart.

*Delete* in Manage Connections (`ConnectionRegistry::forget`) disconnects, deletes the credential,
removes the certificate record ([§5](#5-ftps-and-certificate-verification-tofu)) and only then the
profile. If one of the first steps fails, the profile stays, so the row stays in the list and the
user can try again; every step can be repeated.

---

## 7. Threads

`suppaftp`'s synchronous API is used, so — unlike SFTP — there is no runtime and nothing to bridge:
every operation runs on the thread that calls it. The `ConnectionProvider` contract passes the
session as `&Session` while `suppaftp` needs `&mut`; `FtpSession` wraps the stream in a `RefCell`.
The pool lends a session to one thread for one operation at a time, so the borrow never conflicts
(a re-entrant borrow would panic rather than race).

Calls from the UI thread block it for as long as the server takes. The connect dialog's checks
([§3.2](#32-flow)) do this on purpose and can wait up to the time limits of [§8.2](#82-time-limits).

---

## 8. Sessions, time limits and reconnection

### 8.1 The pool

FTP uses the same `ConnectionPool` as SFTP — lazy sessions, up to 4 idle, no cap on sessions in
use, leases for transfers, *Disconnect* / *Delete* retiring the pool (#1593) and re-registration
replacing the file system and rebinding tabs (#2877). See [SFTP §8.1](sftp.md#81-the-pool).

One session is one control connection. Each transfer and each `LIST` opens its own data
connection, in **extended passive mode** (`EPSV`, `Mode::ExtendedPassive`): one port, IPv6-capable
and stable through NAT. Plain `PASV` and active mode (`PORT`) are not used. A transfer holds its
session (and so its control connection) for the life of the stream, because FTP cannot send other
commands on a control connection while a transfer is running.

### 8.2 Time limits

| Limit | Value | Applies to |
| --- | --- | --- |
| Connect timeout, dialog | 20 s (`CONNECT_TIMEOUT`) | TCP connect of the certificate probe and the credential check |
| Connect timeout, pool | 30 s (`pool::DEFAULT_TIMEOUT`) | TCP connect of a session opened by an operation |
| Operation timeout | 30 s (`OP_TIMEOUT`) | every read and write on the control socket and on each data socket |

The data connection's TCP connect uses the same connect timeout. The operation timeout is a socket
read / write timeout: it bounds a silence of 30 s, not the length of a transfer, so a large file
that keeps moving is never cut off. There is no keepalive (`NOOP`) on idle sessions; a pooled
session that the server closed while idle fails on its next use and is reconnected as below.

### 8.3 Errors and reconnection

| From | Becomes |
| --- | --- |
| socket error, including a timeout | `AppError::Io` with the original `ErrorKind` |
| certificate rejected by the verifier during the handshake | `Io(InvalidData)` with the verifier's message ([§5](#5-ftps-and-certificate-verification-tofu)) |
| other TLS setup error reported by `suppaftp` (`SecureError`) | `AuthenticationError("FTPS TLS error: …")` |
| `530` (not logged in) | `AuthenticationError` with `error-detail-credentials-rejected` and the reply text |
| `550` | by the reply text (below) |
| any other unexpected reply | `Io(Other)` with the status and the reply text |
| a reply that cannot be parsed | `Io(InvalidData)` |

`550` covers "not found", "permission denied" and, for `MKD`, "already exists" with one code.
`classify_550` reads the English reply text (#2139):

| Reply text contains | Becomes |
| --- | --- |
| `permission`, `denied`, `not allowed` | `PermissionDenied` |
| `no such`, `not exist`, `not found`, `cannot find`, `can't find` | `PathNotFound` |
| `exist` (after the above) | `AlreadyExists` |
| anything else, including a non-English reply | `Io(Other)` |

The last row is deliberate. `PathNotFound` is the only error that `try_exists` turns into "certainly
absent", which permanently drops tags of the item and closes a folder shown in a pane; a server that
refuses access in German must not cause either. The match is on substrings, so a file name in the
reply can mislead it (`nonexistent.dat not found` contains `exist`, but the not-found idioms are
checked first).

`is_fatal_disconnect` is the default `is_disconnect_io_error` (`ConnectionReset`,
`ConnectionAborted`, `BrokenPipe`, `UnexpectedEof`, `TimedOut`, `NotConnected`). Reads and writes
drop the session and every idle one; reads then retry once on a new connection, writes and
transfers do not; the rules are the same as for SFTP, see
[SFTP §8.3](sftp.md#83-errors-and-reconnection).

**A session left out of sync is not reused** (#2908). A failure that stops `suppaftp` partway
through a reply leaves the rest of it on the control connection, and the next command would read
it as its own reply: measured against a mock server, the next `MKD` failed on the stale `226`
and the one after that succeeded on the stale `257` of the previous `MKD`. Such failures are a
reply that cannot be parsed (`BadResponse`), a reply over 256 KiB, and a TLS error on the control
connection; all three become `Io(InvalidData)`, which is not a disconnect kind, so the pool alone
would take the session back. Every command therefore goes through `FtpSession::run`, which marks
the session broken on any failure other than `UnexpectedResponse` (a complete reply such as `426`
or `550`, which keeps the connection in step), and `FtpProvider::is_reusable` keeps a broken
session out of the pool. A broken session sends no further command: `run` fails at once with
`NotConnected`, so an operation that sends several commands stops instead of reading the
leftovers. The recursive delete returns the original error when its first `DELE` breaks the
session, rather than taking the failure for a folder and going on to `LIST`.

The rule leans to the safe side: a failure after a complete reply that still is not
`UnexpectedResponse` — an `EPSV` reply whose address cannot be parsed, or a data connection that
cannot be opened — also closes the session, so on a network where data connections never get
through, every attempt opens and logs in a new session.

---

## 9. Operations

### 9.1 Mapping

| Operation | FTP |
| --- | --- |
| list | `LIST <dir>`, parsed line by line ([§9.2](#92-listing-and-lookup)); `.` and `..` are dropped. Sorted folders first, then by name ignoring case (`finalize_listing`) |
| stat | `LIST <parent>` and a match on the name ([§9.2](#92-listing-and-lookup)); `/` is answered without a request |
| canonicalize | none (`Ok(None)`): the input path is used as is |
| read | `RETR` → `FtpReader` |
| write | `STOR` → `FtpWriter`. An existing file is replaced |
| new folder | `MKD` |
| new file | `STOR` of zero bytes ([§9.3](#93-new-files)) |
| rename | `RNFR` + `RNTO` to a sibling (rename in place only) |
| delete | recursive ([§9.5](#95-delete)) |
| remove an empty folder | `RMD`; a folder with children fails with `550` on the major servers (vsftpd, ProFTPD, pyftpdlib, IIS; #2029) |
| set the modified time | `MFMT` ([§9.6](#96-timestamps-and-attributes)) |

**Transfers.** The reply that ends a transfer (`226`) comes on the control connection after the
data connection closes, and it is the transfer's result: a `426` or `550` there means the file is
incomplete.

- `FtpReader` reads the data connection to its end and then calls `TransferStream::finish`, which
  reads that reply. A failure is returned from `read` instead of the end of the file, so a cut-off
  download is never taken for a complete one.
- `FtpWriter` writes the data connection and finishes it in `flush` (through `finish_upload`,
  [§9.3](#93-new-files)). The shared transfer loop
  always calls `flush`, so a server-side failure is returned from it. A writer dropped without
  `flush` still tries to finish and logs a failure. `FtpWriter` reports progress after each chunk
  and checks the cancel flag before each write.
- Cancel, an I/O error, or a reader dropped before the end **discard** the transfer (`discard`):
  both the data and the control socket are shut down before the stream is dropped, and the session
  is poisoned. Without the shutdown, `suppaftp` 13 would wait in `drop` for the closing reply —
  up to the 30 s operation timeout on a server that never sends one (#2767). A cancel returns
  `ErrorKind::Other`: `Interrupted` would make `write_all` retry forever, and a disconnect kind
  would trigger a reconnection.

There is no resume (`REST`): a failed transfer starts again from the beginning.

### 9.2 Listing and lookup

`LIST` returns text meant for people. Each line goes through `suppaftp::list::ListParser`: the
POSIX `ls -l` form first, then the DOS / IIS form (`parse_list_line`).

- **The listing skips** lines that neither parser accepts.
- **The lookup counts them** (`stat_from_listing`, #2162). If the name is found, it is returned.
  If not, the result is `PathNotFound` only when every line was parsed; one unparsable line makes
  it `Io(InvalidData)` (`error-detail-existence-unconfirmed`) and logs the raw line. The reason is the same
  as for `550` in [§8.3](#83-errors-and-reconnection): a server whose format NextFiler cannot read
  must not make an existing item count as gone.
- Blank lines are ignored. The `total N` summary that `ls`-based servers (busybox ftpd and others)
  put first is ignored only when the same listing has a POSIX line; a listing of only `total 12`
  cannot be told from a bare file name `total 12` and counts as unparsable.
- `MLSD` / `MLST`, the machine-readable listing, are not used: vsftpd does not support them.

What a listed item carries:

| Field | From the `LIST` line |
| --- | --- |
| type | `d` → `Directory`, `l` → `Symlink`, anything else → `File` |
| size | the size column (for a link, the length of the target text) |
| modified | the date column, **read as UTC**, to the minute; for an entry older than about 6 months `ls` shows the year instead of the time, and the time becomes 00:00 |

The server sends its own local time and says nothing about the zone, so a server not running in
UTC shows times shifted by its offset. The year is filled in by `suppaftp`: a date without a year
that would lie more than 180 days in the future is put in the previous year.

### 9.3 New files

`create_file` sends `STOR` with no data. If the name exists, **the existing file is replaced by an
empty one**. FTP has no "create only if absent", so `supports_exclusive_create` stays `false`
(`ftp_does_not_declare_exclusive_create`, #2627). What that changes:

- *New File* (`CreateFileJob`) picks a free name from a check of the folder first
  (`resolve_unique_name`); a file created by someone else between that check and the `STOR` is
  emptied.
- **Checksum file creation and text conversion refuse to run on FTP** (`Unsupported`): both treat
  only what `create_file` reserved as their own, which only holds with an exclusive create.

**Every upload ends through `finish_upload`** (`transfer.rs`) — `create_file` (`put_with_stream`
with nothing written) and `FtpWriter`'s flush or drop alike — which writes an empty buffer before
`TransferStream::finish` (#2901). Before closing a TLS data connection, suppaftp 13.0.0 half-closes
it and reads until the server closes its side (the drain), but only once something was written. A
`STOR` that sent no data still finished the handshake and sent `close_notify` when the stream was
dropped, but then closed the socket with the server's session tickets unread, so the OS answered
with a reset (RST). pyftpdlib 2.2.0 (`tls_data_required`) never sent the `226` after that reset, so
*New File* and copying a 0-byte file to an `ftps://` folder failed after the 30 s operation timeout
(measured 2026-10-31). The empty write completes the handshake and sets suppaftp's "written" flag,
so the connection is drained and closed without a reset; on plain FTP it writes nothing. The
regression tests live in `transfer`'s unit tests (`create_file`'s one too, to share the server):
`empty_ftps_upload_finishes_cleanly` and `create_file_over_ftps_finishes_cleanly` run against an
in-process FTPS server that answers `426` when the data connection is reset or ends without
`close_notify`, and `live_empty_upload_over_ftps` runs against a real server.

### 9.4 Copy and move

FTP has no server-side copy. `supports_native_transfer` stays `false` (opting in needs both
`copy_one` and `move_one`), so a copy or move — even inside one server — goes through the shared
cross-file-system transfer: copy = download + upload, move = copy + delete. Only rename in place
(`F2`) uses the server's `RNFR` / `RNTO`. A same-server move through `RNFR` / `RNTO` and server-to-
server transfer (FXP) are not implemented.

### 9.5 Delete

The protocol has no trash, so `supports_permanent_delete` and `supports_virtual_trash` are `true`
(#1434): a normal delete sets the items aside in Virtual Trash while `[file_operations]
virtual_trash_days` is above 0; `Shift+Delete`, or a retention of `0`, deletes permanently. The
rules are the same as for SFTP ([SFTP §9.3](sftp.md#93-delete)).

`delete_recursive` **tries `DELE` first**. If it succeeds, the item was a file. If it fails, the
item is treated as a folder: its `LIST` is read, each child is deleted the same way, and then
`RMD`. The type is not taken from `LIST <path>`, because vsftpd and ProFTPD answer `LIST <file>`
with that file's own line. A failing `LIST` here is the real error (missing, no permission) and is
returned. A symbolic link is removed by `DELE` like a file, so the target is not touched.

### 9.6 Timestamps and attributes

- **Modified time only** (`TimestampSupport::ModifiedOnly`, #1828). FTP has no command for the
  created or the access time.
- `MFMT <YYYYMMDDHHMMSS> <path>` is an optional extension; the time is sent in **UTC**, to the
  second (fractions are dropped). Success is `213`.
- Whether it works depends on the server. Measured in #1828: vsftpd does not implement `MFMT` at all
  (`500 Unknown command.`); pyftpdlib sets it on files and refuses folders with `550 … is not
  retrievable`. The declaration stays `ModifiedOnly` anyway, because `None` would also close the
  feature on servers that support it, and there is no way to know before sending.
- A `500`, `502` or `504` reply becomes `Unsupported` (the server lacks the capability, it is not a
  failure of the route) and the reply is logged. Other replies are mapped as in
  [§8.3](#83-errors-and-reconnection). The timestamp dialog (#939) reports the failure; keeping a
  folder's time after a copy (#1486) is best-effort and only logs it.
- Windows attribute bits do not exist; `set_attributes` does nothing.

### 9.7 Names

- Paths are sent as UTF-8, and `LIST` lines are decoded as UTF-8 with invalid bytes replaced by
  `U+FFFD` (`suppaftp`'s `Utf8Encoding`). No `OPTS UTF8 ON` is sent and no other encoding can be
  chosen. A name stored in a legacy code page is shown garbled, and because the replaced spelling
  is what goes back to the server, it cannot be opened, renamed or deleted.
- `name_equivalence` is `Exact`, as for every connection file system: names that differ only in
  case are different items. A server on Windows may still resolve both spellings to one item;
  `aliases_same_entry` (#2804) checks the parent listing and treats two spellings as one item unless
  both appear as separate entries. A line the listing skipped can make a real spelling look absent;
  that errs toward "same item", which skips the copy instead of overwriting the source.
- `canonicalize` has no FTP command, so a copy onto the source through a symbolic link is not
  detected (#2805 works for SFTP only).

---

## 10. Symbolic links and opening an item

- A `LIST` line of type `l` becomes `FileType::Symlink`. It is never a folder (`is_dir()` is
  `false`), so the listing shows it among the files.
- Opening an item follows the same route as for SFTP ([SFTP §10.1](sftp.md#101-opening-an-item)):
  a link is first resolved by a background job; any other file is fetched to a read-only temporary
  copy and opened with the associated application (#2880), and *Edit* (`E`) is what writes
  changes back.
- For a link, the job calls `get_item`, which is the parent's `LIST` again and does not follow the
  link. The job therefore cannot learn the target's kind: on success the row keeps the file route,
  and a link to a folder cannot be entered by `Enter`. A failed lookup is reported naming the link.
- Delete removes the link ([§9.5](#95-delete)).

---

## 11. Limitations

- No implicit FTPS (port 990) ([§5](#5-ftps-and-certificate-verification-tofu)).
- No active mode (`PORT`) and no plain `PASV`: a server or firewall that allows only those cannot be
  used ([§8.1](#81-the-pool)).
- No CA verification: after a certificate renewal, listings fail until the user connects through
  the dialog again and accepts the new certificate
  ([§5](#5-ftps-and-certificate-verification-tofu)).
- One user per scheme, server and port ([§2](#2-addresses-and-endpoint-identity)).
- *New File* can empty a file of the same name created at the same moment; checksum files and text
  conversion are not available ([§9.3](#93-new-files)).
- No server-side copy or move, no FXP and no resume ([§9.4](#94-copy-and-move),
  [§9.1](#91-mapping)).
- Times come from `LIST` in the server's zone but are read as UTC, so they are shifted by the
  server's offset; they are to the minute or, for old
  items, to the day ([§9.2](#92-listing-and-lookup)).
- Only the modified time can be changed, and only where the server has `MFMT`
  ([§9.6](#96-timestamps-and-attributes)).
- UTF-8 names only ([§9.7](#97-names)).
- A link to a folder cannot be entered ([§10](#10-symbolic-links-and-opening-an-item)).
- *Edit* asks for the password again, and for anonymous connections the *Anonymous* box again
  ([§3.1](#31-entry-points)).

---

## 12. Tests

| Test | Server | Runs in CI | Covers |
| --- | --- | --- | --- |
| unit tests in `session`, `provider`, `transfer`, `connections`, `repository`, `ftp_connect_dialog`, `cert_tofu` | none | yes | `550` classification, `LIST` lookup rules, `MFMT` time format and error mapping, discard without waiting, empty uploads over FTPS (`FtpWriter` and `create_file`) ending without a reset, registry and certificate-record sharing, dialog input, the trust store |
| `ftp_filesystem::live_server_test` (`live_plain_ftp_*`, `live_ftps_*`) | `test.rebex.net` (public, read-only) | no (`#[ignore]`) | plain FTP and explicit FTPS end to end: register, listing, lookup, download, certificate probe and trust |
| `ftp_filesystem::live_server_test` (`live_update_modified_time_*`, `live_remove_empty_dir_*`) | any writable server named by `NEXTFILER_FTP_*` | no (`#[ignore]`) | `MFMT` on files and folders, `RMD` of a non-empty folder |
| `ftp_filesystem::live_server_test` (`live_empty_upload_over_ftps`) | a writable explicit-FTPS server named by `NEXTFILER_FTP_*` plus `NEXTFILER_FTP_SECURE=1` | no (`#[ignore]`) | `create_file` and a 0-byte upload finish within 2 s (#2901) |

The unit tests in `transfer` stand up small scripted servers in the test itself (one that never
sends the transfer reply, and an explicit-FTPS one built on rustls); anything beyond those scripts
is checked by the live tests. For a writable server, pyftpdlib is enough
(`python -m pyftpdlib -p 2121 -w -d <dir>`; for FTPS, a script that starts `TLS_FTPHandler` with a
certificate); see the comment at the top of `live_server_test.rs` for the variables, then:

```
cargo test --lib ftp_filesystem::live_server_test -- --ignored --nocapture --test-threads=1
```
