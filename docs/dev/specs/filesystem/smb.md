# SMB Connection Specification

The specification of NextFiler's access to SMB/CIFS network shares.
A connection is established with Win32 `WNetAddConnection2W`, and credentials are encrypted with Windows DPAPI and persisted.

SMB is the first user of the common credential abstraction ([`docs/dev/specs/auth/credentials.md`](../auth/credentials.md)),
and the connection information is saved as a generic `ConnectionProfile` + `Credential`.

---

## 1. Architecture overview

```
Presentation layer
  SmbConnectDialog          User input (server, share, credentials)
  command_handler/network   Dispatch of connection operations

Application layer
  SmbConnectionService      Add, remove, and reconnect a connection

Infrastructure layer
  SmbConnectionManager      SMB connection through Win32 WNetAddConnection2W
  SmbConnectionRepository   Persistence of connections. A thin adapter that delegates to the generic stores:
    ├─ JsonConnectionProfileStore   JSON persistence of the connection profile (non-secret)
    └─ DpapiCredentialStore         DPAPI-encrypted storage of the credentials (secret)
```

Implementation files:
- [`src/infrastructure/smb_filesystem.rs`](../../../../src/infrastructure/smb_filesystem.rs) — connection management
- [`src/infrastructure/smb_filesystem/connection.rs`](../../../../src/infrastructure/smb_filesystem/connection.rs) — Win32 implementation
- [`src/infrastructure/smb_connection_repository.rs`](../../../../src/infrastructure/smb_connection_repository.rs) — persistence (adapter to the generic stores + migration from the old format)
- [`src/application/smb_connection_service.rs`](../../../../src/application/smb_connection_service.rs) — use cases
- [`src/domain/credential.rs`](../../../../src/domain/credential.rs) / [`src/domain/connection_profile.rs`](../../../../src/domain/connection_profile.rs) — common abstractions
- [`src/infrastructure/credential.rs`](../../../../src/infrastructure/credential.rs) — generic store

---

## 2. Authentication flow

### 2.1 New connection

The dialog is opened **after posting `AppMessage::ShowModalDialog(ModalDialogKind::SmbConnect { .. })`** (#1940). Both the menu arm and Enter in the address bar are in the middle of holding `&mut WindowState`, and `run_modal_loop` would overlap that borrow.

```
NetworkHandler::post_modal(ModalDialogKind::SmbConnect { .. })   <- menu / KeyboardHandler::preflight_unc (§9.3)
    ↓ delivery (no borrow is alive at this point)
NetworkHandler::open_smb_connect()
    ↓
SmbConnectDialog::show()
    ↓ SmbConnectResult (server, share, credential: Option<Credential>, save_credentials)
SmbConnectionManager::connect()        <- Win32 WNetAddConnection2W
    ↓ success
SmbConnectionService::add()
    ├─ Save the ConnectionProfile to connections/smb.json (user name, domain, etc.)
    ├─ If save_credentials=true
    │   └─ SmbConnectionRepository::save_credential()
    │          └─ Encrypt Credential::UsernamePassword with CryptProtectData
    │             → %APPDATA%/nextfiler/smb_{server}_{share}.dat
    └─ Otherwise ("do not save" or no credentials)
        └─ SmbConnectionRepository::delete_credential()   <- delete the old .dat of the same connection target (§4.2, #2480)
```

- **Where to navigate after success**: a route that came from the address bar / the Go to Location dialog navigates to the depth that was entered. However, when the dialog was used to
  rewrite the server / share and connect, the original input points to a different share, so it navigates to the root of the share that was connected
  (`smb_connect_target`. The comparison is case-insensitive, #2503). A menu launch goes to the root of the share that was connected.
- **On failure**: after showing an error dialog, if the failure can be fixed by changing the input, the connection dialog is opened again by **posting it again**
  (`SmbConnectInitial::retry_after`). The classification is `needs_connect_dialog`, the same as the automatic connection of a UNC (`SmbAuthError`,
  access denied 5, unknown share name 67, 1244, 31, #2503). The initial values are the server / share **after the rewrite**, the username /
  domain, and "Save credentials", and the password is empty. The destination to navigate to (`navigate_to`) is carried over as the first input. For other
  failures such as unreachable, an error is shown and it ends. During the period of 31 (the note in §6), "Connect" without credentials becomes 31 again, so in the reopened
  dialog enter credentials or wait a while and retry (the detail text says so).

### 2.2 Manual reconnection (connection management dialog)

`SmbConnectionService::reconnect()` is called only when, in the connection management dialog
([`smb_connections_dialog.rs`](../../../../src/presentation/dialogs/smb_connections_dialog.rs)),
a share is selected and "Reconnect" is pressed.

```
SmbConnectionService::reconnect()
    ↓
SmbConnectionRepository::load_all()    <- get the ConnectionProfile from connections/smb.json
SmbConnectionRepository::load_credential()
    └─ CryptUnprotectData → decrypt Credential::UsernamePassword
        ↓ no credentials → connect with username + empty password (= do not use a password, §3.1) (carried over from the old implementation)
        ↓ no username either → None (connect with the logon session's default credentials, §3.1)
        (The profile is looked up by server / share ignoring case. If a .dat exists it is used regardless of whether
          there is a username. The resolution is saved_credential_impl, the same as the automatic connection of a UNC, #2478)
SmbConnectionManager::connect()        <- reconnect with the restored credentials
    ↓ authentication-type failure (is_smb_auth_failure: SmbAuthError / access denied 5)
Error dialog → SmbConnectDialog::show(SmbConnectInitial::from_profile)
    └─ Fill in server / share / username / domain, and leave the password empty (make the user enter it again)
       Connect → on success SmbConnectionService::add() → update the list
            → for a failure that can be fixed by the input (SmbConnectInitial::retry_after: needs_connect_dialog),
              show it again with the previous input values (cancel returns to the list, #2503)
            → other failures end with an error display
```

67 (unknown share name) and 1244 (the value the NAS on the development machine returned for a share that does not exist, #2491) are not included in authentication-type failures. For a new connection they mean a wrong share name, but for reconnecting a saved connection they mean the share disappeared, and
re-entering credentials does not fix it (#2480). 31 (the remnant of the failure right after 1244, #2497) is not included either. It is not evidence of wrong credentials, and
it goes away in under a minute. Other failures such as unreachable end with an error message.

This exclusion applies only to a failure of the "Reconnect" button itself (a saved connection target). A failure of the input sent from the opened connection dialog
is reopened by the same `retry_after` as §2.1 (including 67 / 1244 / 31), for both "New Connection..." and re-entry — because the user can
fix the share name on the spot (#2503).

The connection dialog is opened **directly nested** with the list dialog as its parent ("New Connection..." goes through the same `prompt_and_connect`).
The list dialog's wndproc does not hold `&mut WindowState`, so the borrow overlap of #1940 does not occur, and
the posting of `ModalDialogKind::SmbConnect` (which takes the main window as its parent and moves the pane after connecting) is not used.

The server / share of the re-entry dialog can also be edited. If you rewrite them and connect, `add` **adds a new row** as a different connection target, and
the original row stays as it is (only "Disconnect & Remove" deletes the settings of the original connection target).

**There is no automatic reconnection at startup** (in the requirements of #135 it is "optional", and it is not implemented).

- UNC tabs are excluded when the session is saved and are not restored (`is_kept` in `layout_controller.rs`). There is no UNC to
  open at startup, so there is no occasion to reconnect either.
- A connection is made with `CONNECT_TEMPORARY` and no drive letter. `CONNECT_TEMPORARY` only means
  "do not remember for the next logon", and the connection itself belongs to the logon session. The app does not disconnect at exit
  (only "Disconnect & Remove" in the connection management dialog calls `disconnect_share`), so **within the same logon, the connection
  can remain on the OS side even if the app is restarted** (an inference from the Win32 contract, not measured). On the other hand, the app-side record of whether it is connected
  (`is_connected`) is in-process only and becomes empty on restart.

When a UNC is opened after a restart, only the entry points of the address bar / Go to Location dialog go through `ensure_smb_connected` and
connect with `SmbConnectionService::auto_connect()` (the reachability pre-check is §8.2):

```
SmbConnectionService::auto_connect()
    ↓ saved credentials (.dat) exist and have not been rejected in this process → connect with those credentials
    │     ├─ success → remember_auto_connected (§4.2)
    │     ├─ the saved ones were rejected (is_saved_credential_rejected: authentication-type failures 86 / 1326 / 5, and
    │     │   account restriction 1327, password expired 1330, disabled 1331, expired 1793, lockout 1909)
    │     │     → record it as a rejected connection target and proceed to "without credentials" below
    │     ├─ 1219 (a connection with other credentials exists to the same server) → proceed to "without credentials" below without recording
    │     └─ any other failure (including 31 / 1244) → return it as it is (do not try a second time)
    ↓ nothing saved (including username only with no password saved) / a rejection is recorded
connect without credentials → on success remember_auto_connected (§4.2)
    ↓ failure
ensure_smb_connected: for needs_connect_dialog (SmbAuthError, access denied 5, unknown share name 67, 1244, 31) the connection dialog, otherwise a notification
```

- The resolution of credentials is `saved_credential_impl`, the same as the initial value of "Save credentials" in "Reconnect" and the re-entry dialog. The profile of the connection
  target is looked up ignoring case, and the .dat is read with that profile (if there is none, a minimal profile of the connection target only).
  The .dat file is decided by the connection target alone, but **an old-format .dat (password only) is assembled with the reader's profile's username /
  domain and written back in the new format** (`SmbConnectionRepository::load_credential`), so
  reading with the minimal profile would permanently migrate it with the username left empty.
- The "username + empty password" substitute of "Reconnect" is not used. `WNetAddConnection2W` without credentials can succeed with the logged-on
  credentials or Credential Manager, and that is given priority.
- Proceeding to "without credentials" when the saved ones are rejected is so that trying the saved ones first does not make a share that previously opened unopenable.
  Expiry, lockout, and the like are not mapped to `SmbAuthError` by `map_wnet_error`, so they are caught by a classification separate from `is_smb_auth_failure`
  (the branch of the "Reconnect" button. Through `needs_connect_dialog` it also enters the classification of the automatic connection and the reopening of the dialog). The reason a second attempt is not made for failures that credentials cannot fix (unreachable, unknown share name 67 / 1244, the remnant of the previous failure 31, etc.) is
  not to double the wait of the UI thread.
- **A rejected saved credential is never sent to that connection target again in the same process** (an in-process record; the connection target is case-insensitive).
  Sending a wrong password every time a UNC is opened could trigger a domain account lockout (a setup where the saved
  username is the same as the logged-on user is common). The record is removed on a successful connection from the connection dialog (`add`) and on a successful
  "Reconnect". The record disappears on restart, so an old saved credential is sent at most once per startup. 1219 is not evidence that the saved credential is
  wrong, so it is not recorded.
- Whether connected with the saved credentials or connected without credentials after the old saved ones were rejected, the existing profile and
  .dat are not rewritten (because this is an entry point that declares nothing, #2480). If there is no profile, one is added (even if only the .dat remains,
  a row appears in the connection list and can be removed with "Disconnect & Remove").

The other entry points such as favorites, history, the tree, and argv do not go through `ensure_smb_connected`, and the listing enumeration
(`LocalFileSystem`) touches the share directly.

### 2.3 When a session is disconnected

**The app does not re-establish the WNet connection.** The listing and file operations of a UNC call Win32 APIs directly through `LocalFileSystem`, and
do not go through `SmbConnectionManager`. A network break such as `ERROR_NETNAME_DELETED (64)` is
shown as a listing enumeration failure, and the displayed location is not dropped, leaning toward "it may exist" (`presence_from_error`). Re-establishing the connection is left to the OS
(the SMB redirector). To re-establish it by hand, use "Reconnect" in the connection management dialog (§2.2).

- Continuing an operation through a transient network error is limited to the reader of an archive over the network and the writing of the extraction destination
  (reopen and continue from where it left off. #2074 / #2081 in [commands.md](../operations/commands.md#extract)). The connection is not re-established.
- Failing without waiting for the OS timeout when the server does not respond applies only to the routes that have the pre-check of §8.2
  (listing enumeration, the automatic connection of a UNC, argv). It does not apply to jobs such as copying or to reading for the preview. Also, because the reachable
  decision is cached for 30 seconds (§8.1), right after a disconnection even a listing may slip through.

### 2.4 Disconnecting and removing

`SmbConnectionService::remove()` deletes the settings with only a log warning even when the disconnection fails (a disconnection error is not notified to the user).

### 2.5 Relation to network drives (drive letter assignment) (#1378)

The connection in this document **has no drive letter** (`lpLocalName` is NULL, `CONNECT_TEMPORARY`). `map-network-drive` / `disconnect-network-drive`, which
assign a share to a drive letter, are a separate feature that calls the OS's standard assignment dialog
(`WNetConnectionDialog1W`) and `WNetCancelConnection2W(CONNECT_UPDATE_PROFILE)` from
[`src/infrastructure/network_drive.rs`](../../../../src/infrastructure/network_drive.rs).

- The credentials go into the OS's Credential Manager and not into `connections\smb.json` or the DPAPI files.
  They also do not appear in the list of the connection management dialog (§2.2).
- Conversely, "Disconnect & Remove" in the connection management dialog does not disconnect network drives (it handles only connections without a drive letter).
- When both connections exist to the same server, the OS refusing with 1219 when trying to connect with different credentials is the same as before (a WNet constraint).

---

## 3. Credential structure

SMB uses the common credential abstraction (see [`docs/dev/specs/auth/credentials.md`](../auth/credentials.md) for details).

### 3.1 Credentials in memory (not persisted)

For SMB it is always `Credential::UsernamePassword` (`None` when there are no credentials).

```rust
// src/domain/credential.rs
pub enum Credential {
    UsernamePassword { username: String, domain: Option<String>, password: String },
    PrivateKey { .. },   // SFTP etc. (unused by SMB)
    SshAgent { .. },     // SFTP agent authentication (unused by SMB)
    AccessKey { .. },    // S3 / S3-compatible (#407. Unused by SMB)
    ApiToken { .. },     // Seafile (#2537. Unused by SMB)
    Oauth(AuthToken),    // Cloud (unused by SMB)
}
```

If `None`, or a kind other than `UsernamePassword`, is passed to `SmbConnectionManager::connect()`,
the username / password are passed to `WNetAddConnection2W` as NULL. **NULL is not anonymous**
([the contract of `WNetAddConnection2W`](https://learn.microsoft.com/en-us/windows/win32/api/winnetwk/nf-winnetwk-wnetaddconnection2w)):

| Argument | Value | Meaning |
|------|----|------|
| `lpUserName` | NULL | The default user name (the process's user context) |
| `lpPassword` | NULL | That user's current default password |
| `lpPassword` | Empty string | Do not use a password |

"Without credentials" in this document means that NextFiler passes no credentials (NULL), and on the OS side
the connection is made with the logon session's default credentials.

### 3.2 Persisted connection profile (no password)

```rust
// src/domain/connection_profile.rs
pub struct ConnectionProfile {
    pub scheme: String,               // "smb" for SMB
    pub host: String,                 // e.g. "fileserver.local" (formerly server)
    pub port: Option<u16>,            // None for SMB
    pub path: Option<String>,         // e.g. "documents" (formerly share)
    pub username: Option<String>,
    pub domain: Option<String>,
    pub display_name: Option<String>, // For UI display (currently unused)
    pub credential_kind: Option<CredentialKind>,
}
```

---

## 4. Persistence schema

### 4.1 Connection profile file

**Path:** `%APPDATA%\nextfiler\connections\smb.json`

```json
[
  {
    "scheme": "smb",
    "host": "fileserver.local",
    "path": "documents",
    "username": "alice",
    "domain": "CORP",
    "credential_kind": "UsernamePassword"
  },
  {
    "scheme": "smb",
    "host": "backup.local",
    "path": "archives"
  }
]
```

- Fields whose value is `None` are omitted (`skip_serializing_if`)
- If the file does not exist, an empty list is returned (nothing is logged). If it exists but cannot be read, a warning is logged and it falls back to an empty list
- If JSON deserialization fails, a warning is also logged and it falls back to an empty list
- Saving (`save_all`) rereads the current file just before writing (#2875). An original that cannot be interpreted is copied to `smb.json.invalid` before writing (if an earlier set-aside copy with different contents exists, it goes to `.invalid.1` and later; nothing is deleted), and when it cannot be copied or cannot be read (an I/O error), it returns an error without writing. This is so that a corrupt file read as an empty list is not overwritten with a single entry, wiping out the other saved connections
- A write is written out completely to a temporary file in the same folder and then swapped in (even if it crashes midway, either the old or the new version remains)

**Migration from the old format:** When `connections\smb.json` has not been created and the old `%APPDATA%\nextfiler\smb_connections.json`
exists, it is migrated to the new format automatically on first access (`{server, share, ...}` → `ConnectionProfile`).
The old file is not deleted.

### 4.2 Encrypted credentials file

**Path:** `%APPDATA%\nextfiler\smb_{server}_{share}.dat` (binary)

The file name key is generated by `ConnectionProfile::credential_key()`, which sanitizes `scheme` / `host` / `path` by
the following rules into `smb_{host}_{path}` (identical to the old implementation):

| Input character | After conversion |
|---------|-------|
| Alphanumerics, hyphen | As is |
| Anything else (`.` `/` `\` space, etc.) | `_` |

Examples:
- `"fileserver.local"` + `"docs"` → `smb_fileserver_local_docs.dat`
- `"my-server"` + `"share name"` → `smb_my-server_share_name.dat`

When the `save_credentials` checkbox is off (including a connection without credentials), the credentials file is not created, and
the existing file of the same connection target is **deleted** (`SmbConnectionService::add`. "Do not save" is a declaration of state, and
leaving old credentials would make the next "Reconnect" give them priority and fail again. The same convention as SFTP / FTP, #2480).
The key is decided by the connection target alone and does not include the username, so re-entering with a different username deletes the same file.

When the automatic connection of a UNC (`ensure_smb_connected` → `auto_connect`) succeeds without credentials, it does not go through `add` and is recorded with
`SmbConnectionService::remember_auto_connected`. **If a profile for the same connection target already exists, nothing is done**
(the username and the .dat are both kept). "Same" compares the server name and share name **ignoring case** (`\\SRV\DOCS` and
`\\srv\docs` are the same share, and the .dat also points to the same file under Windows file name comparison). If there is none, it only adds the profile, and
the credential deletion route (`add`) is not taken. The user has declared nothing about credentials just by opening a UNC, and when a connection without credentials succeeds through a connection left on the OS side or
the logon credentials, saved passwords must not be deleted (#2480).

When the connection dialog is reopened for re-entry, the initial check of "Save credentials" follows whether the .dat exists for that connection target on the first
"Reconnect", and follows the previous input from the second time on. This is so that merely pressing the default does not change a connection that had chosen to save
into "do not save".

---

## 5. DPAPI encryption

It uses the Windows Data Protection API (`CryptProtectData` / `CryptUnprotectData`).
The cryptographic primitives are gathered in [`src/infrastructure/dpapi_crypto.rs`](../../../../src/infrastructure/dpapi_crypto.rs)
and shared by OAuth tokens, BYO secrets, and SMB credentials.

| Property | Content |
|------|------|
| Encryption scope | Only the same user on the same computer can decrypt |
| UI | `CRYPTPROTECT_UI_FORBIDDEN` — no dialog is shown |
| Entropy | None (no additional entropy is used) |
| Internal format | Binary made by turning `Credential::UsernamePassword` into adjacently tagged JSON and encrypting it with DPAPI |
| On decryption failure | Returns an `AppError`. `load_credential()` converts this to `None` as a fallback |

**Migration from the old password format:** The old implementation saved the password as JSON with it packed into `AuthToken.access_token`.
When it cannot be parsed as the new format (`Credential`), `load_credential()` reads it as the old `AuthToken`
format, combines it with the connection profile's username/domain to restore a `UsernamePassword`, and
writes it back in the new format (the file name does not change).

After a machine migration or a user profile migration, the encrypted file becomes undecryptable.
In that case, delete the `.dat` file and enter the credentials again from the connection dialog.

---

## 6. Error handling

The return value of Win32 `WNetAddConnection2W` is converted to an `AppError` by `map_wnet_error()`
([`src/infrastructure/smb_filesystem/connection.rs`](../../../../src/infrastructure/smb_filesystem/connection.rs)).

| Win32 error code | Constant name | AppError variant |
|------------------|--------|-------------------|
| 5 | `ERROR_ACCESS_DENIED` | `SmbConnectionError` |
| 31 | `ERROR_GEN_FAILURE` | `SmbConnectionError` (the remnant of the previous failure. A dedicated detail text is attached. See the note below) |
| 53 | `ERROR_BAD_NETPATH` | `SmbConnectionError` (server unreachable) |
| 64 | `ERROR_NETNAME_DELETED` | `SmbConnectionError` (session disconnected) |
| 67 | `ERROR_BAD_NET_NAME` | `SmbConnectionError` (unknown share name) |
| 121 | `ERROR_SEM_TIMEOUT` | `SmbTimeout` |
| 1231 | `ERROR_NETWORK_UNREACHABLE` | `SmbConnectionError` (network unreachable) |
| 1244 | `ERROR_NOT_AUTHENTICATED` | `SmbConnectionError` (unknown share name or not authenticated. As with 67, it is not mapped to `SmbAuthError`. See the note below) |
| 86 | `ERROR_INVALID_PASSWORD` | `SmbAuthError` (wrong password. Measured with `\\localhost\C$`, #2480) |
| 1326 | `ERROR_LOGON_FAILURE` | `SmbAuthError` |
| Other | — | `SmbConnectionError { win32_code: Some(n) }` |

Note on 1244 (#2491): the NAS on the development machine, when connected without credentials to a share that does not exist, returned 1244 rather than 67 (Windows
`\\localhost` gives 67). On the same NAS, a share that exists went through without credentials, and with a fictitious user 86 came back first regardless of whether the share existed.
The value when connecting with credentials to a share that does not exist, and the value when connecting without credentials to a share that exists in a configuration that does not allow guest connections, are
unmeasured.

Note on 31 (#2497): after a failure without credentials to the NAS on the development machine (1244), for a little under a minute, an attempt without credentials to the same server name
was answered immediately with 31 (`ERROR_GEN_FAILURE`) without going to the server (with an attempt every 30 seconds, 1244 and 31 came back alternately, and an attempt answered with 31 does not extend this
period). It is 31 even if the share name differs, and a host name and an IP are counted separately. It is unrelated to whether an existing `net use` connection exists.
Even during the period of 31, an attempt with credentials reached the server (86 with a fictitious user). 31 is a generic failure that is also returned for other causes, so
the detail text conveys the observed cause and the remedy (specify credentials, or wait about a minute). During this period, even pressing "Connect" in the connection dialog opened from an automatic connection
without credentials still gives 31 again (it is fixed when credentials are entered or when the period passes).

### Error display in the UI

- A failure of a connection sent from the connection dialog (the menu / address bar / Go to Location dialog / "New Connection..." and re-entry of the connection list) →
  for `needs_connect_dialog` (authentication-type plus 67 (unknown share name), 1244, 31), the error dialog is shown and then the connection dialog is
  shown again (`SmbConnectInitial::retry_after`, #2503). The initial values are the previous input's server / share / username / domain and "Save credentials"
- The automatic connection of a UNC (`ensure_smb_connected`) is also routed to the connection dialog by the same `needs_connect_dialog` (§2.2). It is a new connection target, so
  the share name can be fixed, and an attempt with credentials gets through even during the period of 31
- A failure of the "Reconnect" button of the connection list itself opens the re-entry dialog only for authentication-type failures (`is_smb_auth_failure`: `SmbAuthError` and access denied 5).
  67 / 1244 / 31 are not added (for a saved connection target they mean the share disappeared or the remnant of the previous failure, and
  re-entering credentials does not fix them)
- Other errors → show the error dialog and end

---

## 7. Known constraints

| Constraint | Detail |
|------|------|
| Windows only | `WNetAddConnection2W` is a Win32 API. It does not work on Linux or macOS |
| No automatic reconnection by the app | The app does not re-establish the WNet connection, either at startup or when the session is disconnected (`ERROR_NETNAME_DELETED`). Re-establishing is left to the OS (the SMB redirector), and the only way to re-establish from the app is "Reconnect" in the connection management dialog (§2.2 / §2.3) |
| Password decryption on the same machine only | A DPAPI constraint. Re-entry is needed after a machine migration |
| Reachability is checked on TCP 445 only | Shares that open through a route that does not pass 445 — SMB on 139 (NetBIOS) only, SMB over QUIC (UDP 443), WebDAV picked up by WebClient with a spelling that has neither `@` nor `DavWWWRoot` — are judged unreachable and cannot be opened if 445 does not respond within the budget. The pre-check is turned off with `[network] reachability_timeout_ms = 0` (§8) |
| `display_name` unused | `ConnectionProfile.display_name` is for a future UI extension. It is currently always unset |
| Persistence failure is silent | If saving the JSON fails in `SmbConnectionService::add()`, no error is shown and the connection is kept |
| Corrupt JSON is treated as an empty list | If `connections\smb.json` is corrupted, it looks as if all the connection settings were lost (no automatic repair) |

---

## 8. Reachability pre-check (#1376)

Applying `GetFileAttributesW` / `FindFirstFileW` / `WNetAddConnection2W` to the UNC of an unreachable IP
blocks for about 21 seconds the first time (a re-query right after returns immediately from the SMB redirector's negative cache).
A host whose name cannot be resolved fails in about 1.3 seconds, so it is not a target. So before touching the share, a connection to the server's
TCP 445 is attempted within a budget (default 2500ms, `[network]` in [Settings](../operations/configuration.md)).

Implementation: [`src/infrastructure/network_reachability.rs`](../../../../src/infrastructure/network_reachability.rs)

### 8.1 Decision

| Result | Condition | Handling |
| --- | --- | --- |
| `Reachable` | A connection to any address succeeded, or was refused (`ConnectionRefused`) | Proceeds as before (whether SMB is possible is up to the OS) |
| `Unreachable` | The connection to **all** the resolved addresses got no response for the whole budget (timeout), or the host/network is unreachable | Fails immediately with `AppError::NetworkUnreachable` (Recoverable = toast) |
| `Unknown` | Not a target, name resolution failed, the budget was used up by name resolution alone, any other error, or disabled (budget 0) | Proceeds as before |

- **Do not collapse "unknown" into "unreachable"** (the same policy as the three values of `PathPresence`). It stops only when it has been
  confirmed that there is no response.
- **The meaning of running out of budget differs by stage.** Running out of budget in name resolution is `Unknown` (not a single connection was tried), and running out of the connection
  budget is `Unreachable` (there was no response).
- **Addresses are tried in parallel.** Even in an environment where the name resolves to both IPv6 and IPv4 and only 445 on IPv6 is dropped,
  it is reachable if IPv4 gets through (trying one at a time in order would use up the budget on the first and call it unreachable without trying the rest).
  At most the first 8 are tried in parallel, and when **untried addresses remain beyond that, it is
  `Unknown` even if every one tried got no response** (the rest might get through, so it does not assert unreachable).
- The target hosts are a UNC (`\\server\…` / `\\?\UNC\server\…`) and a network drive (only when `GetDriveTypeW` gives
  `DRIVE_REMOTE`, resolved to a UNC with `WNetGetUniversalNameW`, or with `WNetGetConnectionW` if that fails).
  `tsclient` (RDP drive redirection), `wsl$` / `wsl.localhost` (9P), a host containing `@` (the WebDAV
  redirector), and a share name of `DavWWWRoot` (WebDAV picked up by WebClient on port 80) are not SMB and so are not targets.
- The result is cached process-wide per host (reachable 30 seconds, unreachable 10 seconds, unknown 10 seconds).
- Windows resends the SYN even when refused, and it takes about 2.05 seconds until the refusal comes back. The default budget is set to
  2500ms to exceed this.

### 8.2 Where it is applied

| Route | Thread | Handling |
| --- | --- | --- |
| Listing enumeration (`Navigator::list_for_request`. All of navigation, back / forward, refresh, a new tab, activation of a background tab, etc.) | Worker | Decided before normalization (`canonical_physical`); if unreachable, it does not proceed to the enumeration |
| Post-processing of an enumeration failure (`report_listing_failure_with`) | UI | When it is `NetworkUnreachable` and the displayed path is over the network, the self-disappearance check of the displayed path (`GetFileAttributesW`) is not called. Because as a result of failing fast, if the negative cache is still cold when it gets here, the UI would stop for about 21 seconds. If the displayed one is local the check is fast, so it is called as before |
| Initial enumeration at startup (`apply_initial_listing`) | UI (WM_CREATE) | A network path skips the synchronous enumeration and shows "Loading", leaving it to the reopen after the HWND is fixed (asynchronous, with the decision above) |
| Existence check at startup (the `startup_tabs` probe) | Main | A network path is not checked and is taken as "exists". A missing one is left to the failure handling of the asynchronous enumeration |
| Classification of argv (`command_from_args`) | Main (before the window) | If unreachable, it does not call `is_dir()` and treats it as a folder. A second instance that forwards the command first sends the hosts it found unreachable (`IpcHint::UnreachableHosts`, a separate pipe message), and the first instance records them in its own cache (`note_unreachable`) — the cache is per process, so without this the first instance spent the budget again and the failure appeared after twice `reachability_timeout_ms` (#3055). Only `Unreachable` is handed over: an `Unknown` verdict (slow name resolution, an exhausted budget) is decided again by the first instance, so for such a host the wait can still add up to twice the budget. A delivered hint may hold the first instance's single pipe instance until its receive loop starts, so the command that follows waits for a busy pipe (up to 30 seconds) instead of giving up after the usual one second of retries. An older first instance cannot parse the hint and drops it; the command that follows is handled as before. A network argument with an archive-extension component (`\\host\share\a.zip`, `…\a.zip\x.txt`) is decided **whatever the command** (#3171) — `--new-window` never reaches `is_dir()`, and `ShowItems` stops at the first file — so that the archive check below finds the verdict cached |
| Archive check of an argv / IPC path, the startup folder and the address bar (`LocalSchemeProvider::is_archive_file`) | UI | Decided before `get_item` (`FindFirstFileW`); if unreachable, the component is not an archive, so the path stays physical and its listing fails at once with `NetworkUnreachable` (#3171). Without it, `-n \\host\share\a.zip` showed no window for about 21 seconds, and a running window that received such an argument stopped responding as long (measured with a stopped stack). The verdict is usually cached by the classification above; for a fixed startup folder the UI waits at most the budget before the window appears. A reachable or undecided host is looked up as before |
| Tab icon (`icon_helper::get_tab_icon`. Every time a tab is added) | UI | A path over the network does not apply `SHGetFileInfoW` to the real object; a drive root gets the standard network drive icon, and anything else a generic folder icon from attributes only. A query of the real path is routed by the shell through `WNetGetResourceInformationW` to each network provider (including WebDAV's WinHTTP), and when unreachable it does not return for about 21 seconds (this is where the whole window stopped for restored tabs and argv tabs; measured with a stopped stack). The reachability decision is not applied (because the UI would wait per tab even for the decision's budget) |
| Automatic connection at the entry points that open a UNC (`preflight_unc` → `ensure_smb_connected`. Address bar, Go to Location dialog, a share row of the listing, §9.3) | UI | If not connected, the decision is made before `WNetAddConnection2W`, and if unreachable it notifies and ends (the UI waits at most for the budget). **For a host that cannot be decided (name resolution is slow) and a host that refuses 445 (about 2 seconds until the refusal comes back), that wait is added before the connection** — it is not repeated every time by re-entering, thanks to the decision cache |

Tree expansion (`TreeExpansionJob`) is not a target (it runs on a worker and does not stop the UI).

How an enumeration failure is shown is as before: for the displayed location (a new tab, refresh), an error placeholder;
for navigation to another location, the original listing is kept and only a notification is shown (#897).

---

## 9. Network browsing (#1489)

You can follow the shell's "Network" node at the end of the tree → server (`\\HOST`) → share (`\\HOST\share`).

### 9.1 Host discovery is left to the shell

The list of hosts is the shell's "Network" folder (`::{F02C1A0D-…}`, `NETWORK_SHELL_PARSING_NAME`)
enumerated with `ShellFileSystem` (the same as Explorer's "Network". Discovery is handled by the OS's Function Discovery
= WSD / NetBIOS and so on). The approach of walking the workgroup with `NetServerEnum` or `WNetOpenEnum` depends on SMB1's
Computer Browser, and on Windows 11 `net view` waits 9.9 seconds and gets 6118
(`ERROR_NO_BROWSER_SERVERS_FOUND`) (measured), so it is not used.
How `ShellFileSystem` enumerates it is in [Shell Namespace](shell.md) §3.

When network discovery is disabled (Public profile, etc.), the shell's enumeration is 0 entries.

#### Supplementing known servers (#2561)

At the end of the shell's enumeration result, servers the user already uses are supplemented as `\\HOST` rows
(`known_network_hosts.rs`. Injected at startup with `ShellFileSystem::with_network_hosts` and called only for the enumeration of exactly the Network
folder). The production `ShellFileSystem` is a single instance, and the listing, tree expansion,
the tree's synchronous refetch, and the breadcrumb flyout all go through the same enumeration, so the supplement appears the same on every route.

- Sources: the saved SMB connections (`host` in `connections\smb.json`), and the server part of `lpRemoteName` of WNet's connected
  (`WNetOpenEnumW(RESOURCE_CONNECTED)` = assigned drives and drive-letterless `net use`) and
  remembered (`RESOURCE_REMEMBERED` = persistent assignments waiting to reconnect) resources.
  The latter two only read the local connection table and do not go out to the network (different from the workgroup walk of
  `RESOURCE_GLOBALNET` avoided in 9.1). The time taken is about 11ms the first time and about 1ms afterwards (measured, 4 saved and 3 connected).
- Only WNet resources of the SMB (LanMan) provider (`lpProvider` matches `WNetGetProviderNameW(WNNC_NET_LANMAN)`)
  are taken. Resources of WebDAV (`\\host@SSL\…`) and Remote Desktop (`\\tsclient\…`) also have the form of
  a server name, but `ServerShareFileSystem`, which opens `\\HOST`, enumerates SMB shares, so they are not listed.
  The provider name is a display name, so it is not held as a constant but looked up at run time, and if it cannot be looked up, the ones from WNet are not taken.
- The supplemented rows are only listed and not touched (the enumeration does not stop even for an unreachable server). Their icons are treated as virtual
  (`resolves_as_virtual`) because `\\HOST` is handled as a relative path, and are not passed to the shell API.
- Duplicates are removed ignoring case of the host name, and **the spelling the shell returned is preferred** (the shell often
  returns uppercase NetBIOS names). An IP / FQDN and a NetBIOS name cannot be judged to be the same, so they become separate rows.
- When the shell's enumeration itself fails, nothing is supplemented and it is an error as before.

When both the shell and the known servers are 0 entries, the placeholder `NoNetworkHosts`
(`placeholder-no-network-hosts`) shows that discovery may be disabled and the way to open directly by entering `\\servername` in the address bar
(to distinguish it from an empty folder).

### 9.2 A server's share list (`ServerShareFileSystem`)

A read-only FS that handles only `\\HOST` (no share name)
([`src/infrastructure/server_share_filesystem.rs`](../../../../src/infrastructure/server_share_filesystem.rs)).
It enumerates disk shares with `WNetOpenEnumW(RESOURCE_GLOBALNET, RESOURCETYPE_DISK)`, and the rows are `\\HOST\share`
folders. IPC$ and hidden shares (ending in `$`) are not returned by WNet. Measured: 8ms for a known NAS, and for a nonexistent host
1707 after about 2.7 seconds. The listing is fetched by a job (worker) and not called on the UI thread (`refresh_tree_path`, the refetch of hidden files in the tree,
also skips `\\HOST`).

- Rust's `std::path` does not make `\\HOST` a `Prefix::UNC` (`is_smb()` is false; treated as relative). The shape decision uses
  `virtual_path::unc_server_root` as the single source, and the router (`ServerSharesSchemeProvider`, before Local),
  the tree-expansion fallback, normalization (`normalize_path_buf` does not fold it into `\server`), and root-relative joining
  (`PathResolver::normalize`) all look at it.
  The argv / IPC entry points (`classify_paths_with` / `show_items_target` in `single_instance`) look at it too, before `is_dir`:
  `\\HOST` on the command line opens the share list itself, not "the item `HOST` in the parent `\`" (the current drive root) (#3057).
- Parent / child: the parent of `\\HOST\share` is `\\HOST`, and the parent of `\\HOST` is the Network node (this revises the "a share root has no parent" of #2107).
  The parent of a WSL share root is `wsl://` as before.

### 9.3 Connecting before opening a share (`preflight_unc`)

The entry points where the user explicitly opens a UNC — the address bar, the Go to Location dialog, and a row of the listing (`open_directory_listing_item`) —
all go through `KeyboardHandler::preflight_unc`. The decomposition of a share is `unc_share_parts`, the same as the listing's decision
(it also accepts `\\?\UNC\…`).

| Input | Handling |
| --- | --- |
| `\\HOST` | Navigate as is (no connection is needed. The enumeration is in the background) |
| A share root / below a share | `ensure_smb_connected` (the decision of §8 → automatic connection). If credentials are needed, post `SmbConnect` and navigate to the depth of the input after connecting |
| Anything else (`\\` alone, etc.) | Notify `unc-path-missing-share` |

The listing lets through only rows of **exactly the share root** (`unc_share_root`. WSL excluded). Folders under it
pass through on the premise that the share can already be opened.

**A tree selection does not go through it.** A change of selection happens even just by passing through with the arrow keys, so for every unconnected share the reachability decision and
the connection would run on the UI thread, and for a share that needs credentials the connection dialog would appear on every pass. If a
share opened from the tree cannot connect, it becomes the listing's error display (the enumeration is a background job).

The tree's follow (`sync_tree_to_current`) does not expand the Network node, the same as a section heading.
When `\\HOST` is not among the children of Network (entered as an IP or FQDN, discovery disabled, the shell returns a different spelling), the
Network is not refetched and the highlight is simply not applied.

`\\HOST` is, like a share root, a "root location" (`is_root_location`) and is not a target of delete, rename, or transfer.
