# SFTP Specification

How NextFiler reads and writes files on an SSH server over SFTP (#539, agent authentication #949).
The implementation is `src/infrastructure/sftp_filesystem.rs` and `sftp_filesystem/`, built on the
connection file system base (#890, `src/infrastructure/connection_filesystem.rs` and
`connection_filesystem/pool.rs`). The connect dialog is
`src/presentation/dialogs/sftp_connect_dialog.rs` and the connection flow is
`src/presentation/dialogs/connect_flow.rs`.

> [!IMPORTANT]
> Three things set SFTP apart from the other connection file systems.
>
> 1. **The server's identity is pinned on first use.** The host key's SHA256 fingerprint is
>    recorded when the user accepts it, and every later connection must present the same key
>    ([§5](#5-host-key-verification-tofu)).
> 2. **The protocol crate is async, the file system contract is not.** `russh` runs on a runtime
>    that the SFTP holder owns, and every call is bridged with `block_on` from whichever thread
>    asks — including the UI thread ([§7](#7-runtime-and-threads)).
> 3. **There is no server-side copy.** A copy or move inside one server is a download followed by
>    an upload ([§9.2](#92-copy-and-move)).

The user-facing description is in [Cloud Storage and Network Setup](../../../user/cloud-setup.md#sftp).

---

## 1. Structure

```
Presentation
  SftpConnectDialog         host / port / username / authentication method / save credentials
  ConnectFlow::connect_sftp dialog → host key check → credential check → register
  ConnectionsDialog         Manage Connections: New / Edit / Disconnect / Delete (#1329)

Application
  SftpSchemeProvider        resolves VirtualPath::Sftp to the holder's file system
  ConnectionManagerService  lists saved connections of every connection file system

Infrastructure
  SftpConnections           one per process: runtime, known hosts, repository, file system cache
  ConnectionFileSystem<SftpProvider> + ConnectionPool<SftpProvider>
                            FileSystem / WritableFileSystem over a pool of sessions (#890)
  SftpProvider              ConnectionProvider: one call per protocol operation
  session                   connect, host key check, authentication, error mapping
  agent                     SSH agent connection (#949)
  host_key                  KnownHostsStore (no russh types; unit-testable)
  transfer                  SftpReader / SftpWriter: async file ↔ std Read / Write
  blocking                  SftpRuntime and block_on from any thread (#1324, #2350)
  repository                profile JSON + DPAPI credential file
```

| Crate | Version | Role |
| --- | --- | --- |
| `russh` | 0.66.0 | SSH transport, key exchange, authentication, agent client |
| `russh-sftp` | 4.0.0 | SFTP v3 client over an SSH channel |

Both are pure Rust themselves, but `russh` 0.66.0 uses its default `aws-lc-rs` backend, the same
`aws-lc-rs` that rustls uses (`http_client::crypto_provider`). That is a C dependency
(`aws-lc-sys`), which the project accepted for the whole TLS / SSH stack in #3353.

---

## 2. Addresses and endpoint identity

```
sftp://<user>@<host>:<port>/<path on the server>
```

`VirtualPath::Sftp { host, port, user, path }` (see [Virtual paths](../../architecture/virtual_path.md)).
The path is the absolute path on the server; the provider receives it as
`VirtualPath::fs_boundary_path()` and only normalizes `\` to `/` (`to_remote_path`). Passing the
canonical URL there instead is a caller bug, caught by `debug_assert_server_path` in debug builds.

**An endpoint is `(host, port)`. The user name is not part of it** (`endpoint_profile`, the single
source of the identity; `ConnectionProfile::same_endpoint`). Consequences:

- One server holds one profile and one credential. Connecting to the same server as another user
  through the dialog overwrites the earlier one.
- An address whose user name differs from the saved connection's is "not connected" (#3337): it is
  not resolved to the saved connection, and the connect dialog opens filled in from the address. An
  address without a user name uses the saved connection. The names are compared exactly, case
  included, so `Alice@host` does not use a connection saved as `alice` even on a server that ignores
  case. Several saved rows for one endpoint (only possible by editing the file by hand) are refused
  as not connected (`ConnectionNotRegistered`) whatever the address's user, because they share the
  endpoint's one credential: connecting again leaves one row, while the advice of
  `ConnectionAmbiguous` (add the user name) could not choose one.
  `KeyboardHandler::endpoint_is_connected` passes the address's user to `SftpConnections::resolve`,
  which chooses the row with `select_endpoint_profile` (`infrastructure::connection_filesystem`).
- The credential key is `sftp_<host>_p<port>` (`ConnectionProfile::credential_key`, characters
  other than letters, digits and `-` become `_`). The same server on port 22 and port 2222 are two
  endpoints with two credentials and two host keys.

---

## 3. Connecting

### 3.1 Entry points

All entry points end in `ConnectFlow::connect_sftp`:

| Entry point | Route | Initial values in the dialog |
| --- | --- | --- |
| *Network > Connect to SFTP Server...* | `ModalDialogKind::SftpConnect` → `NetworkHandler::open_sftp_connect` | none (port 22) |
| An `sftp://` address typed in the address bar or in the go-to dialog (`ModalDialogKind::GoTo`), for an endpoint that `SftpConnections::resolve` cannot resolve | `KeyboardHandler::connect_dialog_for` (#2720) → `ModalDialogKind::SftpConnect` → `open_sftp_connect` | host, port and user from the address |
| *Manage Connections > New > SFTP...* and *Edit* | `ConnectFlow::connect` | *Edit*: host, port and user of the saved profile |

`connect_dialog_for` does not look at the kind of resolve error: any `Err` opens the dialog.

The dialog never fills in the authentication method or a secret. *Edit* therefore opens with
*Password* selected, and the user enters the credential again even to keep the same one.

### 3.2 Flow

`ConnectFlow::connect_sftp`:

1. `SftpConnectDialog` collects host, port, user, the authentication method and its fields, and
   *Save credentials* (`collect_result`). Host, user and key path are trimmed; password and
   passphrase are kept as typed (spaces are part of them). An empty port means 22; `0` and values
   above 65535 are rejected.
2. **Host key check** — `SftpConnections::probe_host_key` connects, captures the key during the key
   exchange and disconnects before authenticating ([§5](#5-host-key-verification-tofu)). An unknown
   or changed key asks the user; *No* ends the flow.
3. **Credential check** — `probe_auth` opens one full session (connect, authenticate, open the
   `sftp` subsystem) and drops it. A wrong password fails here, before anything is saved. Without
   this step the file system would be created lazily, the first listing would fail in the
   background, and the wrong credential would already be saved.
4. `register` saves the profile, saves or deletes the credential ([§6](#6-what-is-saved)), builds
   the file system and caches it under the credential key. It does not connect. If the endpoint is
   already cached with the same user name and credential, it returns the cached file system
   instead; otherwise it replaces it and retires the old one ([§8.1](#81-the-pool),
   #2877).
5. The pane navigates to `/` of the endpoint. The first listing opens the first pooled session.

A failure in steps 2–4 is shown as *SFTP Connection Error* with the localized error and ends the
flow; the dialog does not reopen.

### 3.3 After a restart

`SftpConnections::resolve(host, port)` returns the cached file system, or builds one from the
saved profile and credential. If either is missing it returns `ConnectionNotRegistered`; an
address typed by the user then leads to the dialog ([§3.1](#31-entry-points)). A connection saved without credentials therefore
needs the dialog again after every restart.

---

## 4. Authentication

`session::authenticate`. SFTP needs a credential: anonymous login and OAuth are not supported, and
any other `Credential` kind fails with `AuthenticationError`.

The user name comes from the profile; if that is empty, from the credential (`resolve_user`). An
empty result is an error.

| Method | Credential | What happens |
| --- | --- | --- |
| Password | `UsernamePassword` | `authenticate_password` |
| Private key file | `PrivateKey { key_path, passphrase }` | `load_secret_key` reads the key file with the passphrase, then `authenticate_publickey` (below) |
| SSH agent | `SshAgent { username }` | the agent signs; the private key never enters the process ([§4.1](#41-ssh-agent)) |

For a private key file:

- The dialog's `collect_result` turns an empty passphrase into `None`.
- russh 0.66.0 is built with its default features. The parser (`keys::format::decode_secret_key`)
  recognizes OpenSSH, PKCS#1 / PKCS#5 RSA, PKCS#8 and SEC1 EC PEM keys and PuTTY `.ppk` files:
  `key-encryption` carries passphrase-protected keys and `.ppk`, and `key-ecdsa` the EC keys.
  Passphrase-protected OpenSSH keys and ECDSA keys are pinned by the tests
  `a_passphrase_protected_key_loads` and `an_ecdsa_key_loads` in
  `src/infrastructure/sftp_filesystem/server_test.rs`; the default algorithm set (classic and
  hybrid) by `the_default_algorithms_include_the_classic_and_hybrid_ones`.
- Since russh 0.66 the algorithms are cargo features, so turning the default features off
  silently drops them (no compile error; the connection would just fail to negotiate).
- A load failure is `AuthenticationError` with `error-detail-private-key-load-failed`.
- For an RSA key the best hash the server accepts (`rsa-sha2-256` / `-512`) is chosen.

A server that rejects the credential gives `AuthenticationError` with
`error-detail-credentials-rejected`.

### 4.1 SSH agent

`agent::connect_agent` tries these routes in order and uses the first one that answers:

1. The named pipe in `SSH_AUTH_SOCK`, if set (1Password, gpg4win and WSL bridges publish theirs
   here).
2. The OpenSSH for Windows pipe `\\.\pipe\openssh-ssh-agent` (skipped if it equals the first).
3. Pageant.

- **A route counts only after it answers a request.** Opening the stream is not enough:
  `AgentClient::connect_pageant` succeeds even when Pageant is not running and the first request
  then fails with *early eof*. `connect_endpoint` lists the identities once before returning.
- **The time limit is split between the routes.** The total (the connect timeout, [§8.2](#82-time-limits))
  is divided by the number of routes, so a route that hangs cannot use up the time of a working
  route behind it.
- When no route answers, the error lists every route with its reason, so the user can tell which
  agent to start.

`session::authenticate_with_agent` then tries the agent's identities in the agent's order, like
`ssh`:

- Listing the identities has the time limit; signing does not. A key added with `ssh-add -c` makes
  the agent ask the user, and waiting for that answer is correct.
- A server rejection moves on to the next identity. **A signing failure stops** (the user declined
  the agent's prompt, the key was removed): russh leaves the authentication state machine half way,
  so a further attempt on the same connection cannot be trusted.
- An agent with no identity gives an error that says to add one with `ssh-add`.

The dialog's credential check ([§3.2](#32-flow) step 3) keeps the UI thread waiting for this, which
is why the agent round trips have a limit at all.

---

## 5. Host key verification (TOFU)

`host_key::KnownHostsStore`, `session::ClientHandler::check_server_key`.

- The server's public key is identified by its **SHA256 fingerprint** (`SHA256:…`).
- Fingerprints are stored per `host:port` in `%APPDATA%\nextfiler\known_hosts.json` (a JSON object,
  plain text: a fingerprint is not secret). It is not OpenSSH's `known_hosts` file, which NextFiler
  neither reads nor writes.
- A host certificate is always rejected. It is only offered when the client asks for certificate
  algorithms, which russh does not by default and NextFiler does not configure; there is no trusted
  CA to check it against.

| Status | Meaning | Normal connection (`Strict`) | Dialog |
| --- | --- | --- | --- |
| `New` | no record for `host:port` | rejected: `error-detail-host-key-unknown` | *Verify SFTP Host Key*: the fingerprint and *Are you sure you want to continue connecting?* |
| `Match` | same as the record | accepted | none |
| `Mismatch { stored }` | differs from the record | rejected: `error-detail-host-key-mismatch` | the warning with both fingerprints; the default button is **No** (#3222; for `New` it is Yes, or No while the records could not be read, #3277) |

The probe (`probe_host_key`, mode `CaptureOnly`) accepts any key so that the handshake completes
without a credential, records what it saw, and disconnects. On *Yes* to a `New` or `Mismatch` key,
`trust_host_key` records the presented fingerprint, replacing the old one. `KnownHostsStore::insert`
writes the file first and updates the in-memory table only after the write succeeds. If writing
`known_hosts.json` fails, the dialog tells the user that the key could not be saved and that it is
trusted for this session only (the server is asked about again after a restart), and the connection
continues with the key trusted through a session-only slot that never touches the file
(`trust_for_session`, #2876). When the store already refuses writes because the file could not be
read (see below), the prompt has said so in advance, and no second message follows.

Every other connection — the credential check, the pool, a restart — uses `Strict`. A key that
changes after the dialog therefore makes listings fail until the user connects through the dialog
again.

*Delete* in Manage Connections removes the record for that `host:port` (and no other port).

**An unreadable `known_hosts.json`** (#2875). The file is read once, when the process starts. Only a
missing file counts as "no records". When the file exists but is not valid JSON (a write cut off by a
crash, a hand edit), it is copied to `known_hosts.json.invalid` before anything else can overwrite
it; an earlier copy with different content is never overwritten, the new one goes to
`known_hosts.json.invalid.1` and so on. If it cannot be read at all, or the copy fails, the store
refuses every write and removal for the rest of the process and leaves the original alone. Either
way the store starts empty, so every host is `New`, and a key that changed can no longer be told
apart from a first connection. To say so, the *Verify SFTP Host Key* prompt for a `New` key gets one
more paragraph: the records could not be read, a host trusted before may be presented as new, and
where the unreadable file was kept (or that accepting will not be saved this session). A prompt with
the note also defaults to **No**, for both kinds of problem, so that Enter alone does not accept a key
that may have changed (#3277); without the note the default stays Yes. The note keeps
appearing in later sessions as long as a set-aside copy exists, even after the main file has been
rewritten: a host recorded only in the copy is still `New`. Deleting the copy ends it.

Writes go through a temporary file in the same folder
and a rename, so a crash leaves either the old or the new file, never a truncated one. FTPS and
WebDAV certificate trust (`*_trusted_certs.json`) behave the same way, including the write-failure
handling above.

---

## 6. What is saved

`repository::SftpConnectionRepository` delegates to the shared stores described in
[Credentials](../auth/credentials.md).

| File | Contents | Protection |
| --- | --- | --- |
| `%APPDATA%\nextfiler\connections\sftp.json` | the profiles: scheme, host, port, user name, credential kind | none (no secret) |
| `%APPDATA%\nextfiler\sftp_<host>_p<port>.dat` | the credential | DPAPI, tied to the Windows account |
| `%APPDATA%\nextfiler\known_hosts.json` | host key fingerprints ([§5](#5-host-key-verification-tofu)) | none |
| `%APPDATA%\nextfiler\known_hosts.json.invalid` (`.invalid.1`, …) | a copy of a `known_hosts.json` that could not be parsed, kept before it is overwritten ([§5](#5-host-key-verification-tofu)) | none |

What the credential file holds depends on the method:

| Method | Saved |
| --- | --- |
| Password | user name and password |
| Private key file | user name, the **path** of the key file and the passphrase. The key itself is not copied: moving or deleting the file breaks the saved connection |
| SSH agent | user name only |

*Save credentials* is a statement of state, not "do nothing": clearing it **deletes** an existing
`.dat` (`register`). Otherwise an edit that clears the box would keep reconnecting with the old
secret after a restart.

---

## 7. Runtime and threads

`SftpConnections` owns one multi-thread tokio runtime with one worker thread, created on first use
(`OnceLock`): a user who never opens `sftp://` starts no thread. It is separate from the
application's runtime. Multi-thread keeps russh's session loop (spawned with `tokio::spawn`)
running between operations, so work such as the `close_nowait` in `File::drop` is processed.

`blocking::block_on` runs a future on that runtime from any thread:

- **Job threads** are plain OS threads outside any runtime, so the runtime is entered directly.
- **The UI thread** always drives a runtime (`#[tokio::main]`). Calling `Runtime::block_on` there
  panics, and a panic cannot unwind through the Win32 FFI, so the process aborts (#1324). Routes
  that reach SFTP from the UI thread include clipboard copy (#874), dragging out of NextFiler (#597)
  and the connect dialog's checks. `block_on` detects the runtime with `Handle::try_current()` and
  moves the call to a scratch thread.

The same applies to dropping the runtime (#2350). The last reference can be dropped inside
`#[tokio::main]` at exit, where a normal drop panics; `SftpRuntime`'s `Drop` uses
`shutdown_background` in that case.

`SftpReader` and `SftpWriter` decide per chunk for the same reason: `open_read` has callers in many
layers, and "never on the UI thread" cannot be guaranteed.

---

## 8. Sessions, time limits and reconnection

### 8.1 The pool

`ConnectionPool` (`connection_filesystem/pool.rs`) serves one endpoint:

- **Lazy**: no session until the first operation.
- **Reuse**: a healthy session goes back to the pool after each operation; at most 4 idle sessions
  are kept (`DEFAULT_MAX_IDLE`), more are closed. The number of sessions in use at once is not
  capped: each operation that finds no idle session opens a new one. Before taking a session back
  the pool asks the provider (`ConnectionProvider::is_reusable`, #2908); a session the provider
  calls unusable is closed even when the error was not a disconnect. SFTP keeps the default
  (`true`); FTP uses it ([FTP §8.3](ftp.md#83-errors-and-reconnection)).
- **Transfers hold a session** for the life of the stream (`acquire_lease`). Dropping a healthy
  reader or writer returns it; an I/O error calls `SessionLease::poison` so a broken session is
  not reused. The file is closed before the session is returned (field order in `SftpReader` /
  `SftpWriter`).
- **Retire** (#1593): *Disconnect* and *Delete* in Manage Connections remove the file system from
  the cache and call `ConnectionPool::retire`. Idle sessions are closed and every later operation —
  including those of tabs and jobs that still hold the file system — fails with
  `FileSystemRetired`. Sessions on loan are not taken away (a transfer is not cut in the middle);
  they are closed when returned. Opening the endpoint again builds a new pool.
- **Re-registering** (#2877): connecting again to a cached endpoint with a different user name or
  credential (*Edit* that keeps host and port, or the connect dialog) replaces the cached file
  system and retires the old one as above, so nothing keeps using the old credential. Tabs open on
  the endpoint — in every window (#3058) — are moved to the new file system in place — same folder,
  same history (`FsInvalidationController::rebind_reconnected`); a running job on the old one fails
  at its next operation. When the user name changed, the user part of the address follows it
  (#2886): every location on the endpoint in the tabs' current place, back/forward history and
  closed-tab records is rewritten to the new user, keeping the path on the server. The per-location
  settings keyed by the address — tab colors and names, per-folder views and the remembered cursor
  position — move to the new user's address with it (an entry already saved under the new address is
  not overwritten). Tags, bookmarks and pinned folders keep the old address. FTP and WebDAV behave
  the same; S3, Seafile and MEGA have the user in their identity, so a new user is a different
  endpoint there. Connecting again with the same user name and credential keeps the cached file
  system, so running jobs are not affected; it also keeps the pool and its idle sessions, so it is
  not a way to drop a broken idle session (a disconnection drops them all; reads retry on a new
  session, writes do not —
  [§8.3](#83-errors-and-reconnection)).

### 8.2 Time limits

| Limit | Value | Applies to |
| --- | --- | --- |
| Connect timeout, dialog | 20 s (`CONNECT_TIMEOUT`) | the host key probe and the credential check |
| Connect timeout, pool | 30 s (`pool::DEFAULT_TIMEOUT`) | a session opened by an operation |
| Keepalive | every 15 s, 3 unanswered = error | the SSH transport for the whole session |
| Request timeout | 10 s (the `russh-sftp` default) | each SFTP request: listing, stat, read, write. Counted from when the request is written to the channel; while it waits in the send queue the timer restarts as long as the queue moves, so a request behind a long write pipeline can wait longer than 10 s |

The connect timeout is applied to each stage separately, not as one budget: TCP and the key
exchange, connecting to the agent (shared between its routes), and listing the agent's identities
([§4.1](#41-ssh-agent)). A dialog check with the SSH agent can therefore wait up to about three
times the limit.
Authentication, opening the channel and the subsystem request have no limit of their own; the
keepalive bounds them. `inactivity_timeout` is not used, so idle pooled sessions stay open.

### 8.3 Errors and reconnection

| From | Becomes |
| --- | --- |
| socket error | `AppError::Io` with the original `ErrorKind` |
| `Disconnect`, `HUP`, `SendError`, `ConnectionTimeout` | `Io(ConnectionReset)` |
| `KeepaliveTimeout`, `InactivityTimeout`, `Elapsed` | `Io(TimedOut)` |
| authentication and key errors (`NotAuthenticated`, `NoAuthMethod`, `WrongServerSig`, `Keys`, …) | `AuthenticationError` |
| SFTP `NoSuchFile` / `PermissionDenied` | `PathNotFound` / `PermissionDenied` |
| other SFTP status | `Io(Other)` with the status code |
| SFTP channel lost (`IO`, `UnexpectedBehavior`) / `Timeout` | `Io(ConnectionReset)` / `Io(TimedOut)` |
| connect timeout | `Io(TimedOut)` |
| any other russh error | `InternalError("SSH error: …")` |

`is_fatal_disconnect` is the default `is_disconnect_io_error` (`ConnectionReset`,
`ConnectionAborted`, `BrokenPipe`, `UnexpectedEof`, `TimedOut`, `NotConnected`). On such an error:

- **Reads** (`with_session_read`: listing, stat, existence, `canonicalize`) drop the session
  and every idle one, and retry once on a new connection. If that one fails the same way, the error
  is returned.
- **Writes** (`with_session_write`: create, rename, delete, set time) drop the session and every
  idle one and return the error **without retrying**: if the server finished the operation and only
  the reply was lost, a retry would run it twice or report a false `AlreadyExists` / `PathNotFound`.
- **Transfers** are not retried; the job reports the failure. A failed transfer drops only its own
  session, because a transfer drops its session on any I/O failure, not only a disconnection.

The idle sessions are dropped with the failed one because they share the endpoint: a server
restart or a network change kills them all, and keeping them would make the retry pick one of
them (#3335). The cost is one more connection per healthy idle session the next time it is
needed, when only one session was cut. Sessions on loan are not touched; since one that a parallel
operation returns between the drop and the retry may be dead too, the retry opens a new connection
without looking at the idle list.

Any other error returns the session to the pool and is passed on.

---

## 9. Operations

### 9.1 Mapping

| Operation | SFTP |
| --- | --- |
| list | `read_dir`; `.` and `..` are dropped. Sorted folders first, then by name ignoring case (`finalize_listing`) |
| stat | `metadata` (`SSH_FXP_STAT`) |
| canonicalize | `realpath` ([§10](#10-symbolic-links)) |
| read | `open` → `SftpReader` |
| write | `create` (`CREATE \| TRUNCATE \| WRITE`) → `SftpWriter`. `requires_create_before_write` is `false`, so an existing file is truncated here |
| new folder | `create_dir` |
| new file | `open_with_flags(CREATE \| EXCLUDE \| WRITE)` (O_EXCL), closed empty. An existing file is not truncated (#2627); `supports_exclusive_create` is `true` |
| rename | `rename` to a sibling (rename in place only) |
| delete | recursive ([§9.3](#93-delete)) |
| remove an empty folder | `remove_dir`; a folder with children fails with `SSH_FX_FAILURE` (#2029) |
| set the modified time | `set_metadata` ([§9.4](#94-timestamps-and-attributes)) |

`SftpWriter` reports progress after each chunk and checks the cancel flag before each write. A
cancel poisons the session and returns `ErrorKind::Other`: `Interrupted` would make `write_all` retry
forever, and a disconnect kind would trigger a reconnection. `flush` waits for the server's write
acknowledgements to **detect errors**; it is not what makes the data durable (writes are already
queued before the `CLOSE`, and the shared transfer loop always calls `flush`).

OpenSSH speaks SFTP v3, which reports an O_EXCL collision as the generic `SSH_FX_FAILURE`. For any
status other than `NoSuchFile` / `PermissionDenied`, `create_file` checks with `symlink_metadata`
and turns an existing name into `AlreadyExists`.

### 9.2 Copy and move

SFTP v3 has no server-side copy. `supports_native_transfer` stays `false` (opting in needs both
`copy_one` and `move_one`), so a copy or move — even inside one server — goes through the shared
cross-file-system transfer: copy = download + upload, move = copy + delete. Only rename in place
(`F2`) uses the server's `rename`. A same-server move through POSIX `rename` is a possible later
optimization.

### 9.3 Delete

The protocol has no trash, so `supports_permanent_delete` is `true` and `supports_virtual_trash` is
`true` (#1434): a normal delete sets the items aside in Virtual Trash while
`[file_operations] virtual_trash_days` is above 0 (`VirtualTrashPolicy::from_config`; the size limit
`virtual_trash_max_bytes` also applies). With `0`, a normal delete is a permanent deletion, as
`Shift+Delete` always is. `delete_one` checks the type with `symlink_metadata` (`LSTAT`): a folder is emptied
recursively and then removed, anything else — including a symbolic link — is removed with
`remove_file`. Items are deleted one by one, and a partial failure still reports what was deleted
(#1764).

### 9.4 Timestamps and attributes

- **Modified time only** (`TimestampSupport::ModifiedOnly`, #1828). SFTP v3 attributes have the
  access and modified times and no created time.
- The value is a 32-bit unsigned Unix time: a time before 1970-01-01 00:00:00 UTC or after 2106-02-07 06:28:15 UTC fails
  with `InvalidInput` instead of being clamped.
- `SSH_FXP_SETSTAT` sets all flagged fields together and follows links, so the modified time is
  sent only when nothing else can change. It is refused with `Unsupported` when the target is a
  symbolic link, when the server sends no `permissions` (then `is_symlink()` returns `false` even
  for a link), or when the server sends no access time (the access and modified times travel as a
  pair, and `russh-sftp` would write 0). The attributes are built from `FileAttributes::empty()`:
  `Default` carries `size = 0` and mode `0o777`, which would truncate the file and change its mode.
- Windows attribute bits do not exist; `set_attributes` does nothing.

### 9.5 Names

`name_equivalence` is `Exact`: names that differ only in case are different items. A server on
Windows may still resolve both spellings to one item, so `aliases_same_entry` (#2804) lists the
parent and treats two spellings as one item unless both appear as separate entries. `realpath`
cannot answer this, because it returns the spelling it was given.

---

## 10. Symbolic links

- In a listing, a link is `FileType::Symlink` when the server's `readdir` reports the link itself
  (OpenSSH does). `Symlink` is never a folder (`is_dir()` is `false`).
- `stat`, `read` and the listing of a path go through the server, which follows links.
- Delete removes the link, not its target ([§9.3](#93-delete)). Setting the time refuses a link
  ([§9.4](#94-timestamps-and-attributes)).
- Features that skip links on every file system skip SFTP links too, by `FileType::Symlink`
  (duplicate search, file split, image rotation); the attribute bit alone would miss them, because
  only local items carry `FILE_ATTRIBUTE_REPARSE_POINT`.
- **Copying onto the source through a link** (#2805): before overwriting, `canonicalize_path` asks
  the server's `realpath` for both paths. A destination that is the source under another name is
  skipped. OpenSSH's `realpath` resolves links but does not fold case. A failure falls back to the
  input path.

### 10.1 Opening an item

Opening an item from the file list (`Enter`, a double-click: `listview_notify_handler.rs`
`handle_item_activated`; *Open*: `NavigationHandler::open_focused_item`; `X`:
`FileExecuteController::handle_execute_file`) branches on `item.file_type`. `Directory` navigates
into the folder and `ParentDir` goes up; everything else goes to
`FileExecuteController::open_non_directory_item`.

- **A symbolic link** (`Symlink`, on a file system that cannot hand paths to the shell) is resolved
  first by a background job (#2879, `request_symlink_resolution` → `ShortcutResolveJob` with
  `LinkSubject::Symlink`). The job calls `get_item`, which follows the link (`STAT`):
  - a folder target enters **the link row itself** through the same entry as a folder row
    (`open_directory_listing_item`), so the address keeps the link's path
    (`/upload/2805link`, not `/upload/2805real`) and *Up* returns to the folder holding the link;
  - a file target (or a kind the file system cannot tell) continues to the file route below,
    `open_file_item` — so a link named `.url` / `.lnk` still has its contents resolved;
  - a missing target (`NoSuchFile`) shows `error-symlink-target-not-found`, and any other failure
    `error-symlink-target-unreadable`, both naming the link (the target string is not read).
- **Any other item** goes to `FileExecuteController::open_file_item`. A link file (`.lnk` / `.url`)
  is resolved there first by a background job, whatever the file system
  (`request_link_resolution`), and its target is opened. Otherwise the SFTP file system has neither
  `as_shell_actionable` nor `as_web_openable`, and its items are not OS paths that
  `[[open_rules]]` could pass on (rules still do not apply to a remote row), so the file is
  fetched and opened from a copy (#2880). `Enter`, a double-click, `X` and the context-menu *Open*
  all meet in `FileExecuteController::open_directly`, which — for a file system that is a
  fetchable remote (`is_fetchable_remote`, the same predicate as *Edit* and the diff tool) — has
  `RemoteOpenController::start` submit a fetch job (`FetchPurpose::Open`, `op_type =
  FETCH_FOR_OPEN`, Concurrent lane, with a progress dialog and cancel) that writes the file to
  `%TEMP%\nextfiler-open\<session>\<name>` (name and extension kept by
  `diff_temp::sanitize_file_name`). The total for progress comes from one `get_item` on the source.
  When the fetch succeeds the copy is made **read-only** and opened with the local shell default
  (the associated app), and the `toast-remote-open-read-only` info toast says it is a read-only
  copy and that *Edit* (`E`, #1458) is what writes changes back (where *Edit* cannot write back —
  a nested archive, an archive other than ZIP — `toast-remote-open-read-only-no-write-back` says
  so instead); nothing is written back from the opened copy. The copy is opened with the default
  action whatever its kind, as a local file is, and before it is made read-only it is marked with
  the Mark of the Web (`Zone.Identifier`, `ZoneId=3`, no `HostUrl`, #2896), so a program or a
  script shows the Windows security prompt or SmartScreen before it runs. The zone comes from
  `FileSystem::fetched_copy_zone`: the Internet zone for a remote file system, and for a file
  inside an archive the mark of the physical archive at the root (also through nested archives),
  or none when that archive has none — as Explorer does when it extracts. "None" needs the
  archive to be there with no stream; a root that cannot be read (moved away after entering a
  nested archive, locked) counts as the Internet zone. If the mark cannot be
  written the copy is removed and not opened. Copies fetched for the diff tool and for *Edit* are
  not marked: those tools do not run the file, and Office Protected View would block editing. A
  failed,
  cancelled or unlaunchable open removes its session at once; a successful session is kept, and
  sessions older than 24 hours (`diff_temp::OPEN_STALE_AFTER`) are removed at startup and on every
  open.

The listing is unchanged: a link to a folder is still listed among the files (type *File*, the size
is the length of the link target), because knowing the target kind would cost one `STAT` per link.
The middle-click "open in a new tab" acts on `Directory` rows only and does nothing on a link.

FTP also lists links as `Symlink`, and the job is submitted for them too (only the shell capability
is checked). Its `stat` reads the parent's `LIST` and does not follow the link, so on success the
job cannot tell the target kind and the row keeps the file route after one `LIST` round trip; a
failed lookup is reported naming the link, as on SFTP ([FTP §10](ftp.md#10-symbolic-links-and-opening-an-item)).

Measured against OpenSSH (`atmoz/sftp`) before #2879: `Enter` and the `execute` command (`X`) on a
link to a folder each showed the `error-external-open-unavailable` toast and started no process;
typing the link's path in the address bar opened the target folder.

---

## 11. Limitations

- One user per server and port ([§2](#2-addresses-and-endpoint-identity)).
- No created time; only the modified time can be changed ([§9.4](#94-timestamps-and-attributes)).
- No server-side copy or move ([§9.2](#92-copy-and-move)).
- *Edit* asks for the credential again ([§3.1](#31-entry-points)).
- A file opened with `Enter` is a read-only temporary copy, not the file on the server (changes go
  back through *Edit*, `E`; [§10.1](#101-opening-an-item)).
- No host certificates, and OpenSSH's own `known_hosts` is not shared ([§5](#5-host-key-verification-tofu)).
- No keyboard-interactive authentication (servers that only allow it, such as some one-time
  password setups, cannot be used).

---

## 12. Tests

| Test | Server | Runs in CI | Covers |
| --- | --- | --- | --- |
| `sftp_filesystem::server_test` | an in-process server (russh server + russh-sftp server on loopback) | yes | host key TOFU, password and agent authentication, listing, stat, transfer, writes, delete, timestamps, links, cross-file-system copy |
| `sftp_filesystem::live_server_test`, `connections::tests::live_*` | OpenSSH (`atmoz/sftp` at `127.0.0.1:2222`) | no (`#[ignore]`) | behavior of a real OpenSSH: readdir format, permissions, UTF-8 names, chroot, O_EXCL |
| unit tests in `host_key`, `agent`, `provider`, `connections`, `sftp_connect_dialog` | none | yes | the store, route order and fallback, path helpers, registry operations, dialog input |

The in-process server runs russh's own server, so differences with OpenSSH are checked by the live
tests. To run them, start the development server (see the comment at the top of
`live_server_test.rs`), then:

```
cargo test --lib sftp_filesystem -- --ignored
```
