# MEGA Specification

How NextFiler browses and changes a MEGA (mega.nz) account through the MEGA API, without the MEGA
desktop app (#2536). The implementation is `src/infrastructure/mega_filesystem.rs` and
`mega_filesystem/`. Like Seafile, S3 and WebDAV it is **not** built on the REST cloud base (#689)
nor on the connection file system base (#890): it implements `FileSystem` and `WritableFileSystem`
directly on an asynchronous `reqwest` client. MEGA is end-to-end encrypted — the server holds no
name, attribute or content in plain text — so every listing and every transfer needs keys unlocked
and data decrypted on the device, which fits neither the OAuth + REST-JSON + cursor shape of
`CloudProvider` nor the synchronous, Tokio-free connection base
([FS Implementation Requirements](../../development/filesystem_requirements.md#mega-2536-mapping)).
The connect dialog is `src/presentation/dialogs/mega_connect_dialog.rs` and the connection flow is
`ConnectFlow::connect_mega` in `src/presentation/dialogs/connect_flow.rs`.

> [!IMPORTANT]
> Six things set MEGA apart from the other connection file systems.
>
> 1. **A node is addressed by its handle, never by its name, at every level.** The path is
>    `/<handle>/<handle>/…`, because the server accepts two items with the same name in one folder.
>    The name is only for display ([§2](#2-addresses-and-endpoint-identity), [§7](#7-the-boundary-path-is-a-chain-of-handles)).
> 2. **The whole account is fetched at once.** There is no "list this folder" call: `f` returns every
>    node, NextFiler decrypts them into a tree and then follows changes with `sc`
>    ([§6](#6-the-node-tree)).
> 3. **Decryption happens on the device.** Names, attributes and contents are decrypted with keys
>    derived from the password at sign-in; a download is checked against the file's MAC
>    ([§8](#8-decryption-on-the-device)).
> 4. **The server never refuses a name that is taken.** Creating, renaming, copying, moving and
>    restoring check the destination first ([§9.2](#92-same-names)).
> 5. **Writing to an existing file creates a new node with a new handle.** A path held from before
>    the write keeps working through a successor table, and tags follow the new handle
>    ([§9.5](#95-overwriting-and-the-successor-table), [§10](#10-tags)).
> 6. **Only the session is saved, and deleting a connection closes it on the server.** The password
>    is exchanged for a session and dropped ([§4](#4-what-is-saved)).

"Measured" in this document means observed against a real MEGA account during #2536 (2026-10-21) and
#2757 (2026-10-25) and recorded in the code comments and in the MEGA section of
[FS Implementation Requirements](../../development/filesystem_requirements.md#mega-2536-mapping);
CI re-measures none of it ([§13](#13-tests)). **The
primary source of the protocol is the C++ source of the MEGA SDK**; the doc comment of each function
names the SDK function it follows, and the cryptographic expected values come from the SDK's unit
tests. The user-facing description is in
[Cloud Storage and Network Setup](../../../user/cloud-setup.md#mega).

---

## 1. Structure

```
Presentation
  MegaConnectDialog           email address / password / 2FA code / "Stay signed in (save the session)"
  ConnectFlow::connect_mega   dialog → sign-in (session) → register; reopens the dialog on a rejection or a code request
  ConnectionsDialog           Manage Connections: New / Edit / Disconnect / Delete (#1329)

Application
  MegaSchemeProvider          resolves VirtualPath::Mega to the holder's file system

Domain
  VirtualPath::Mega           user (sign-in name) / path (chain of handles)
  Credential::MegaSession     sign-in name / saved session (base64url)

Infrastructure
  MegaConnections             one per process: sign-in, registration, resolve, ConnectionRegistry
  MegaFileSystem              FileSystem / WritableFileSystem; the node tree and its catch-up
  MegaClient                  `cs` requests and retries, sign-in, session resume, `sc`, transfer HTTP
  tree                        the decrypted node tree, successor table, action-packet application (no HTTP)
  path                        boundary path ↔ node (no HTTP)
  crypto                      AES modes, key derivation, raw RSA, file key, attributes, MAC, chunk boundaries (no HTTP)
  hashcash                    the sign-in proof of work (`X-Hashcash`)
  transfer                    decrypting reader and MegaWriter (encrypted chunk upload)
  error                       negative API codes, HTTP status and reqwest error → AppError
  repository                  profile JSON + DPAPI session file
```

No new crate entered `Cargo.lock`: the direct dependencies added for MEGA (`aes`, `ctr`, `cbc`,
`pbkdf2`, `num-bigint`) were already pulled in at the same versions by other dependencies. An
existing `mega` crate was not used: it does not handle the proof-of-work challenge (HTTP 402 +
`X-Hashcash`), and it panicked on a node without a name — the incident behind the tree never
trusting a server response (`tree.rs`; [§8.1](#81-node-keys-and-attributes)).

---

## 2. Addresses and endpoint identity

```
mega://<sign-in name>/<handle>/<handle>/…
```

`VirtualPath::Mega { user, path }` (see [Virtual paths](../../architecture/virtual_path.md)).
There is **only one scheme and it is always HTTPS**: the API endpoint is fixed to
`https://g.api.mega.co.nz` (`MEGA_API_BASE`), so there is no host, no port and no plain-HTTP
variant. **The whole authority is the sign-in name** (an email address, written with its `@` as it
is). `parse_mega` trims it and lowercases it — MEGA does not distinguish case in sign-in names — and
does not percent-decode it. An empty sign-in name (`mega://`, `mega:///…`) means "the only
registered MEGA connection"; with several registered it is an ambiguity error, the same rule as an
empty Seafile user. `path` is `/` (the root of the Cloud Drive) or a chain of 8-character base64url
node handles; empty segments are dropped so a round trip lands on the canonical form.

The **endpoint identity is the fixed host `mega.nz` plus the sign-in name**, so several accounts can
be connected at once. `endpoint_profile` is the single source of that identity:

| `ConnectionProfile` field | Value |
| --- | --- |
| `scheme` / `host` / `port` | `mega` / `mega.nz` / none |
| `username` | the normalized sign-in name (display and matching in `resolve`) |
| `path` | `u` + the lowercase hex of the UTF-8 sign-in name |

The sign-in name has to be in `path` because `ConnectionProfile::credential_key` is built only from
`scheme/host/port/path`; without it every MEGA account would share one DPAPI file. It is hex-encoded
because `credential_key` folds every character other than alphanumerics and `-` into `_`, so the raw
`a.b@x`, `a_b@x` and `a+b@x` would collide and one account's registration would overwrite another's
session.

The display name and the path segment differ **at every level** (Seafile differs only at the library
level). The display name comes from `get_display_name`, which looks only at the tree already fetched
so that drawing never communicates; before the first fetch the handle is shown. The address bar
shows the handles, path completion is off at every level, and an alias cannot take a sub-path
(`AliasSubpathUnsupported`) ([Address bar](../ui/address_bar.md)). A child path is always built from
the boundary path of the listing row (`sibling_from_fs_path`), never by joining a name onto the
parent — joining would produce `/<h>/report.txt`, a path that names nothing.

---

## 3. Connecting

### 3.1 Entry points

"Connect to MEGA..." in the Network menu, the command palette (`mega-connect`), "New" in Manage
Connections, and typing `mega://` into the address bar when the account is not connected (the
dialog opens instead) ([commands](../operations/commands.md#mega-connect)). The dialog has no server,
port or HTTPS fields.

### 3.2 Flow

`ConnectFlow::connect_mega`:

1. The dialog collects the email address, the password, an optional two-factor code and
   *Stay signed in (save the session)* (on by default).
2. `MegaConnections::login` signs in ([§3.3](#33-sign-in)) on a throwaway client with the
   **interactive retry policy** (`RetryPolicy::interactive`: 3 attempts, one proof-of-work round
   capped at 30 seconds), because the UI thread is waiting.
   - Success → a `Credential::MegaSession` ([§4](#4-what-is-saved)).
   - The account needs a code and none was sent → a message, and the dialog reopens with the
     password kept and the focus on the code field.
   - The server rejects the address, the password or the code → a translated message
     (`mega-connect-error-rejected`) and the dialog reopens with the password cleared.
   - Any other failure → an error message and the flow ends.
3. `MegaConnections::register` resumes the new session once more as a check, then saves the profile
   and, if *Stay signed in* is on, the session; if it is off, any previously saved session file is
   **deleted** (the checkbox states what is saved, so an old session must not keep reconnecting).
4. The tab opens `mega://<sign-in name>/` (the root of the Cloud Drive).

The password goes no further than `login`: it is never a `Credential`, never reaches `register` and is
never written anywhere.

### 3.3 Sign-in

`MegaClient::login` follows the SDK's `login` / `login2`:

1. `us0` returns the account version (1 or 2). Version 2 also returns a salt; versions other than
   1 and 2 are refused.
2. Key derivation (on a blocking thread — it is deliberately slow):
   - v2: PBKDF2-HMAC-SHA512, 100,000 iterations, 32 bytes. The first half is the password key, the
     second half is sent as `uh`.
   - v1: `prepare_key_v1` (65,536 rounds of AES over the password, packed the way the web client
     packs UTF-16) is the password key; `stringhash64` of the lowercased address is `uh`.
3. `us` sends the address, `uh`, a random 16-byte session key `sek`, and `mfa` when a code was given.
4. The response `k` decrypted with the password key is the **master key**. For an account with an
   RSA key pair, `privk` decrypted with the master key is the RSA private key, which raw-decrypts
   `csid`; the first 43 bytes are the session ID (`sid`). `sid[16..27]` must equal the user handle
   `u` of the response, or the sign-in fails with an error (the SDK's guard against a session of
   another account being slipped in). For an account without RSA (`tsid`), the sid is `tsid` and the
   password is correct only if ECB-encrypting its first 16 bytes with the master key gives its last
   16 bytes.

| Answer | Outcome |
| --- | --- |
| `-9` (ENOENT) from `us0` or `us` | rejected |
| `-26` (EMFAREQUIRED) without `mfa` | a code is required |
| `-26` with `mfa` | rejected (wrong code) |
| `privk` that does not parse, a failed `tsid` check | rejected (wrong password) |
| a sid that does not belong to `u` | error (the flow ends; the dialog is not reopened) |
| `-16` (EBLOCKED) and other codes | error |

A wrong password is usually detected locally: the master key decrypts to garbage, and the RSA key
built from it does not parse.

### 3.4 Proof of work

Any `cs` request can be answered with HTTP 402 and `X-Hashcash: 1:<easiness>:<timestamp>:<token>`.
`hashcash::solve` looks for a 4-byte nonce such that the first 4 bytes (big-endian) of
`SHA-256(nonce || token × 262,144)` (12 MiB) are at or below the threshold derived from the
easiness, splitting the nonce space over up to 8 threads (each holds a 12 MiB buffer). The request is
resent with the **same `id` and body** and `X-Hashcash: 1:<token>:<nonce>`. Limits: by default 120
seconds per search and up to 3 searches per request (so a request can search for up to 360 seconds);
with the interactive policy 30 seconds and 1 search. A challenge was
not observed in the measurements, including sign-in.

### 3.5 After a restart

Resolving `mega://…` **does not communicate** — scheme resolution runs on the UI thread from the
address bar, back / forward and `connect_dialog_for`. `MegaConnections::resolve` returns an FS that
holds the saved session (`MegaFileSystem::with_pending_session`); the first operation, on a worker
thread, resumes it ([§4.1](#41-resuming-a-session)). If the resume is refused as expired, the FS marks
itself expired and fails with `Unauthorized`; the next `resolve` drops it from the cache, retires it
and returns `Unauthorized`, which the address bar reads as "not connected" and turns into the connect
dialog. **The saved session is not deleted** on expiry, so a transient failure cannot lose it; a new
sign-in overwrites it.

---

## 4. What is saved

| Data | Where | Form |
| --- | --- | --- |
| Profile (non-secret) | `connections/mega.json` | `JsonConnectionProfileStore`, the fields of [§2](#2-addresses-and-endpoint-identity) |
| Session | `<credential_key>.dat` | `DpapiCredentialStore`, `Credential::MegaSession { username, session }` |

`session` is the base64url of `MegaSession::to_blob`, the SDK's `dumpsession` format:
`0x01 || AES-ECB(sek, master key) || sid` (60 bytes), or the old `master key || sid` (59 bytes) when
the server returned no `sek`. The blob is a secret in itself and lives only in the DPAPI file. The
sid, the master key, the RSA key and `sek` never reach `Debug` output or the log (`Debug` is written
by hand), and reqwest errors drop their URL (`without_url`) because the URL carries the sid and
upload tokens. See [Credentials](../auth/credentials.md).

A **MEGA session belongs to one sign-in**: unlike Seafile's API token, which is the same for every
client of a user, each `us` creates a separate session. That is why:

- **Delete** in Manage Connections closes the session on the server with `sml` (best effort, on a
  background thread that the UI does not wait for; offline the deletion still finishes at once). It
  uses the connected client if its session was resumed, otherwise it resumes the saved session first.
  Then the FS is retired and the session file and the profile are deleted, in that order; if deleting
  the session file fails, the profile is kept so that a row does not vanish while a live session
  remains.
- **Disconnect** only retires the FS: the saved session stays and the server session stays open, so
  the next navigation reconnects.
- **Re-registering the same account** — "Edit" closed without changes, or signing in again — keeps
  the existing `MegaFileSystem` and hands it the new session (`adopt_session`, #2885). Comparing
  credentials would always differ because every sign-in yields a new session, and replacing the FS
  would retire the instance a running job is holding. Only an FS already known to be expired is
  replaced. A late `-15` from a request sent with the old session is ignored by session generation,
  so it cannot mark the new session expired. The old session is not closed on the server.

### 4.1 Resuming a session

`MegaClient::resume_session` sends `us` with the saved sid in the URL and only a **new random `sek`**
in the body. Decrypting the stored `AES-ECB(sek, master key)` with the `sek` of the response — the one
the server kept from sign-in — returns the master key, and `privk` decrypted with it returns the RSA
key; a key that does not parse means the stored master key is stale and is `Unauthorized`. `-15`
(ESID) is `Unauthorized`. Measured: the server's `sek` does not rotate on resume (8 resumes in a row
all passed), so one saved blob keeps working.

Within one FS, operations that arrive while the session is being resumed wait for that single
resume (it holds the lock while communicating and cannot be cancelled); a failed resume is retried on
the next operation.

---

## 5. Requests, retries and errors

### 5.1 `cs`

Every command goes as a **JSON array of commands** in `POST https://g.api.mega.co.nz/cs?id=<id>&sid=<sid>`.
`id` is a 10-letter lowercase sequence number. **A retry resends the same `id` and the same body**,
and the server uses the `id` for idempotency, so a creation or a move is not executed twice.

| Response | Handling |
| --- | --- |
| an array | one result per command; a negative element is that command's failure |
| a single negative number | `-3` (EAGAIN) exponential backoff, `-4` (ERATELIMIT) backoff of at least 0.9 s; any other code is **distributed as the failure of every command** (the SDK's `servererror`) |
| HTTP 500, a connection failure, a timeout | exponential backoff and resend |
| HTTP 402 + `X-Hashcash` | solve and resend ([§3.4](#34-proof-of-work)) |
| any other HTTP failure | an error, not retried |

`RetryPolicy::default()` (workers): 8 attempts, 250 ms doubling to at most 8 s plus up to 50 %
jitter. `RetryPolicy::interactive()` is used **only for a throwaway client** the UI waits on (sign-in
and the check in `register`); the FS always gets the default policy, or transfers would give up as
early as the dialog does. Connect timeout 20 s; read timeout 30 s without data (not a limit on a whole
transfer).

### 5.2 Error mapping

`cs` answers HTTP 200 even on failure; the code decides the kind and the wording is not carried
(`mega_filesystem/error.rs` is authoritative):

| Code | Meaning | `AppError` |
| --- | --- | --- |
| `-6` | ETOOMANY | from `sc`: "`sn` is too old", fetch the whole tree again ([§6.2](#62-catching-up-with-sc)); otherwise `MegaError` |
| `-9` | ENOENT | `PathNotFound` |
| `-11` | EACCESS | `PermissionDenied` |
| `-12` | EEXIST | `AlreadyExists` |
| `-15` | ESID | `Unauthorized` (sign in again) |
| `-14` | EKEY | `MegaError` (integrity error) |
| `-16` | EBLOCKED | `MegaError` (blocked) |
| `-17`, `-24`, `-29` | storage quota | `MegaError` (quota exceeded) |
| others | — | `MegaError("<code name>")` |

Transfers: HTTP 509, or `e: -17` from `g`, is the **transfer quota**, with the remaining seconds
(`X-MEGA-Time-Left` / `tl`) in the message; 404 / 410 are `PathNotFound`, 403 `PermissionDenied`. A
dropped connection or timeout keeps its `io::ErrorKind`, as in the other HTTP file systems.

---

## 6. The node tree

### 6.1 Fetching

MEGA has no call that lists one folder. `f` (`c: 1`, `r: 1`) returns **every node of the account**
and a sequence number `sn`; `MegaTree::from_fetch` decrypts them into a tree indexed by handle, with
a child list per parent in fetch order. `ca: 1` is **not** sent: it allows a server-side cache, and
measured, the cached tree lacked a node created just before.

| Node kind (`t`) | Meaning | Shown |
| --- | --- | --- |
| 0 / 1 | file / folder | yes, under the root |
| 2 | the Cloud Drive root | as `/`, named after the sign-in name |
| 3 | the Vault (Backups) | no |
| 4 | the Rubbish Bin | no (used for deletion) |

Measured cost (`--release`): 73 nodes 1.3 s, 10,000 nodes 3.3 s, 50,000 nodes 7.6 s for the request
and JSON parsing, and 0.3 ms to 60 ms for decryption — **the time is in the transfer and parsing,
not the cryptography**.

### 6.2 Catching up with `sc`

After the first fetch, any access that finds `DEFAULT_SC_POLL_INTERVAL` (10 s) passed since the last
attempt pulls `POST /sc?sn=<sn>&sid=<sid>` (empty body) and applies the action packets (#2757):

| Packet | Applied as |
| --- | --- |
| `t` (`t.f`, and `t.f2` for versions) | an unknown handle is added; a known one is **only re-parented** (its attributes are kept, so the echo of a create does not undo a rename made right after it) |
| `u` | the attributes (`at`) are decrypted into the name and time; `ts` into the creation time |
| `d` | scheduled for removal at the end of the batch — a move arrives as `d` (`m: 1`) followed by a `t` of the whole moved subtree, which takes it off the schedule |
| others (`ua`, `fa`, `ph`, `s`, `s2`, `k`, …) | ignored |

Measured: `sc` **answers at once even when nothing changed** (about 0.9 s), with `{"w": "<wait URL>"}`
and no `sn`; a response that carries packets has no `w`, and the `w` arrives with the **next**
request. NextFiler does not go to the wait URL. A response without `ir: 1` counts as drained (the
SDK's rule); up to 8 responses are pulled per catch-up. Applying a batch twice changes nothing.

- If another thread is already catching up, an access proceeds with the tree at hand instead of
  queueing behind it.
- If one of NextFiler's own operations wrote the tree while a `sc` response was outstanding, it pulls
  once more — the outstanding response predates the operation and could roll it back for a moment.
- If the tree was replaced by a full fetch while waiting, the response is discarded.

Fallbacks to a full `f`: `sc` answers `-6`; or `sc` keeps failing and `DEFAULT_TREE_TTL` (30 s) has
passed since the last successful catch-up (within the TTL the tree at hand is used). `-15` marks the
session expired.

**Strict catch-up** (`reload_tree`) is used right before a check that must not miss another client's
change — restoring from the trash ([§9.7](#97-delete-and-the-rubbish-bin)). It ignores the interval,
waits for any catch-up in progress, pulls until it receives the `w`, and falls back to `f` when it
cannot drain or `sc` fails.

### 6.3 One's own operations

Create, rename, move, delete and upload put their result into the tree straight from the response,
so they show at once without waiting for `sc`; their echoes arrive later and apply idempotently. The
tree lock is held only to read or replace the tree, never while communicating — two threads may
fetch `f` at once, which is tolerated. The listing is **not refreshed automatically**: a change from
another device appears when the list is read again after the poll interval (`F5`, navigating back).

---

## 7. The boundary path is a chain of handles

Measured: **the server accepts a folder and a file, or two folders, with the same name in the same
parent**. A name cannot identify a node, so the boundary path is `/` or `/<h1>/<h2>/…`, the handles
in order from directly under the root (`path.rs`). Every segment before the last must be a handle and
must actually be the child of the previous one (`walk`); a mismatch is `PathNotFound`, a segment
that is not handle-shaped `InvalidPath`. `\` is accepted as a separator.

**The last segment is looked up more leniently** (`find_last`), in this order:

1. a node with that handle under the parent;
2. if handle-shaped, the successor that replaced it in an overwrite ([§9.5](#95-overwriting-and-the-successor-table));
3. the first child whose name matches exactly (case-sensitive).

The job layer composes the destination of a new file as `<parent's chain>/<name>` (MEGA declares
`requires_create_before_write() == false`), records it, and looks it up again after writing; a remote
edit writes back to the path it fetched from. Both must keep resolving after the handle changed.
`resolve_for_write` reads the last segment the same way and returns `Existing` (an overwrite) when it
finds a node, otherwise `New` with the segment as the name — so an unknown handle-shaped string that
is in no successor table is created as a name (`IMG_0001` is a real 8-character name).

An item's own path is always rebuilt from the resolved node's actual chain (`handle_chain`), never
copied from the input. `name_equivalence` is `Exact`, and `resolve_existing` returns the **first**
child with the name.

---

## 8. Decryption on the device

### 8.1 Node keys and attributes

A node's `k` is a list `<user or share handle>:<key>/…`; NextFiler takes **only the entry of its own
user handle**. A key up to 43 base64url characters is AES-ECB under the master key (32 bytes for a
file, 16 for a folder); a longer one is RSA-encrypted and is raw-decrypted with the session's RSA key.
A file key unpacks into an AES key, a CTR nonce and the meta MAC.

The attributes `a` are AES-CBC (zero IV) under the node's key: a `MEGA{…}` JSON whose `n` is the name
and, for files, `c` a fingerprint that carries the modification time. The listed modification time is
the time from `c`, or the node's creation time `ts` without it; the creation time is `ts`.

**The server response is not trusted.** A node whose key or attributes cannot be decrypted is kept
with no key or no name — a node without a name is shown under its handle — and never panics. A node
**without a key** cannot be read, renamed or copied (`MegaError`), and a server-side copy of a folder fails as a whole if any node
beneath has no key (the SDK too aborts with `EKEY`). Keys shared from other users are out of scope.

### 8.2 Reading

`g` (`g: 1`, `ssl: 2`, no `v`) returns a temporary URL. The content is fetched as one ranged GET
`<url>/0-<size-1>` through `spawn_streaming_download` and decrypted with **AES-128-CTR** as it
streams. Each chunk's CBC-MAC is computed on the plaintext and folded into the meta MAC; **only when
the whole file has been read** is it compared with the meta MAC of the node key, and a mismatch fails
the read (the SDK fails it with `EKEY`). Measured: the MACs matched. A body that ends short is
`UnexpectedEof`, so truncated content is never handed over as complete.

- `open_read_bounded` (previews and other reads of the beginning) fetches only the first `limit`
  bytes. When that range stops short of the end of the file the MAC is **not** checked, since it needs
  the whole file; when `limit` reaches the size, the whole file is read and checked as above.
- A 0-byte file returns empty without any request.
- HTTP 429 from the storage server is retried after 0.5 s, up to 4 attempts, as in the SDK.

### 8.3 Chunks

A file is split at the SDK's chunk boundaries: 128 KiB, then growing by 128 KiB per chunk for 8
chunks (128 K … 1 M, 4.5 MiB in all), then 1 MiB each, the last cut at the size
(`chunk_boundaries`). The MAC of each chunk starts from `nonce || nonce`.

---

## 9. Operations

### 9.1 Mapping

| `FileSystem` / `WritableFileSystem` | MEGA |
| --- | --- |
| `list_directory` | the children of the node in the tree (files and folders only) |
| `get_item` / `try_exists` | the tree; `try_exists` folds only `PathNotFound` and `InvalidPath` into `false` |
| `open_read` / `open_read_bounded` | `g` + ranged GET + CTR ([§8.2](#82-reading)) |
| `open_write` | `u` + chunk POSTs + `p` at `flush` ([§9.4](#94-writing)) |
| `create_dir_impl` | `p` with a new folder node |
| `create_file` | a 0-byte upload ([§9.3](#93-new-files-folders-and-renaming)) |
| `rename` | `a` (attributes re-encrypted with `n` replaced) |
| `copy_items` / `duplicate_item` | `p` that recreates the subtree on the server ([§9.6](#96-copy-move-and-duplicate)) |
| `move_items` | `m` |
| `delete_items` | `m` to the Rubbish Bin ([§9.7](#97-delete-and-the-rubbish-bin)) |
| `delete_items_permanently` | `d` |
| `restore_trashed` | `m` back to the original parent |
| `update_timestamps` / `set_attributes` | unsupported |

`supports_native_transfer`, `supports_exclusive_create`, `supports_permanent_delete`,
`supports_trash_restore` and `reports_landed_identity` are `true`; `requires_create_before_write` is
`false`. There is no `as_web_openable` (no share links) and no `as_searchable`: search is the
recursive walk of `ConnectionSearchBackend` ([Search backends](../../development/search_backends.md)).
`remove_empty_dir` is not implemented (#2785): both `d` and a move to the bin take everything
beneath, so "fail if not empty" cannot be kept, and a source folder emptied by a move that folds the
hierarchy stays.

### 9.2 Same names

The server never refuses a taken name, so NextFiler checks the destination in the tree **before**
sending, by exact, case-sensitive comparison (`name_taken`):

- Creating a folder or a file, renaming and duplicating fail with `AlreadyExists`.
- Copy and move go to the conflict dialog ([§9.6](#96-copy-move-and-duplicate)).
- Restoring from the bin fails with `AlreadyExists` ([§9.7](#97-delete-and-the-rubbish-bin)).

The check reads the tree at hand, which may be up to the poll interval behind another client; only a
restore forces a strict catch-up first. A name that slips in through a race is not overwritten — the
item is created next to it.

### 9.3 New files, folders and renaming

- A folder is a `p` node with a random key, `{"n": name}` encrypted under it, the key wrapped with the
  master key, and the placeholder handle `AAAAAAAA` that the server replaces.
- `create_file` uploads 0 bytes as a **new, separate node** (no `ov`), and returns the new handle's
  path. Measured: 0 bytes takes one empty POST that returns the completion token at once.
- `rename` replaces only `n` in the decrypted attributes, keeping everything else (such as `c`), and
  writes them back with `a`. The handle does not change. A case-only rename is a different name;
  renaming to the current name does nothing.

### 9.4 Writing

`u` needs the **total size first**. With a size hint the writer streams; without one it spools into
an unnamed temporary file (deleted by the OS when closed, even after a crash) and streams at `flush`.
Each chunk ([§8.3](#83-chunks)) is MACed, CTR-encrypted under a random key and nonce, and sent as
`POST <upload URL>/<offset>`. One sending thread posts the chunks **one at a time, in order**; up to 4
encrypted chunks wait for it, and beyond that the writer blocks (back-pressure). A chunk is tried up
to 3 times (2 resends) on a communication failure — MEGA accepts a resend to the same offset — but
not on a negative-code or unreadable response. An intermediate chunk answers empty (or `0`); the last answers the
**completion token**. `flush` then sends `p` with the token as `h`, the file key (key, nonce and meta
MAC packed and wrapped with the master key) and `{"n": name}` — only then does the file exist.

**Drop does not commit.** On a cancel or a read failure the common layer drops the writer without
calling `flush`; the sender stops and `p` is never sent, so nothing appears at the destination and an
overwritten file is left as it was. `p` is sent without `v: 4`: measured, that makes the server answer
`{"e":[],"fh":[]}` without the new node.

### 9.5 Overwriting and the successor table

Writing to an existing file sends `p` with `ov: <old handle>`. Measured: this creates a **new node
with a new handle**, and the old node disappears from `f` — `sc` shows it kept as a version (`t.f2`)
whose parent is the new file, so it is never listed.

A path held from before the write would then name nothing. `MegaFileSystem` records
`old handle → new handle` in a successor table, both in the tree and on the FS side so that it
survives a full re-fetch, and the last segment of a path resolves through it ([§7](#7-the-boundary-path-is-a-chain-of-handles)).
That keeps working:

- the job layer's `VerifyPair` (post-copy verification) and `Copied` record (Undo, verified move),
  built before the write;
- a remote edit writing back to the path it fetched from, again and again.

The table lives **in the FS instance that wrote**; another instance (after a restart, or a second
connection to the same account) cannot resolve the old handle. `open_write` on a handle-shaped
segment that is no longer in the tree and has no successor treats it as a new name.

`landed_identity` (#2763) tells the job layer which node a write created: each thread's last
`open_write` leaves a slot that the `p` response fills, and the job — on the same worker thread,
before its next write — takes the new handle from it. It is keyed by **thread, not path**, because two
writes to the same path can run in different lanes, and an 8-character name such as `Makefile` has
the shape of a handle.

### 9.6 Copy, move and duplicate

Within one account the job uses the native route (`supports_native_transfer`):

- **Copy** sends one `p` that recreates the subtree under the destination (the SDK's
  `putnodes_prepareCopy`): parents before children, the children's `p` set to their original parent's
  handle, which the server maps to the new nodes. A file re-wraps **its own key**; a folder gets a
  new random key; the attributes are re-encrypted, the top's name replaced, and `rr` dropped.
- **Move** sends `m` (the handle does not change), then `a` if the name changes. A move within the
  same parent is only a rename.
- **Duplicate** is a copy under a new name; a taken name is `AlreadyExists`.

Before anything is sent, a transfer onto itself or into its own subtree is refused. When the
destination has the name, the conflict dialog decides:

| Choice | Effect |
| --- | --- |
| Skip / Cancel | the item is left / the job stops |
| Keep both | the next free name `x (1)` (`resolve_duplicate_name`) |
| Overwrite (files only) | **land first, then move the old destination to the bin** |
| Overwrite involving a folder | `OverwriteUnsupported` |

The overwrite order means the content survives a failure at any point: if moving the old file to the
bin fails after the new one landed, the error says the transferred item remains on the server
(`landed_remains`). A move reports its real destination `/<destination chain>/<handle>`, pushed at
the moment it lands so that a later failure does not drop it ([§10](#10-tags)); a copy reports none,
because every node beneath gets a new handle. Progress is counted in items. A move within the same
cloud file system stays out of Undo (`build_transfer_record`).

Between MEGA and another file system, or between two MEGA accounts, the job streams through
`open_read` and `open_write`.

### 9.7 Delete and the Rubbish Bin

A normal deletion is **`m` to the Rubbish Bin** (measured to work). For each item it returns a
`TrashedItem` whose key is the **canonical chain at deletion time**, `/<chain>/<handle>`, built
**before** the move (afterwards the node is no longer under the Cloud Drive). `m` keeps the handle,
so the last segment is the node and the rest is the original parent. The key is not the input path,
whose last segment may have been a name or an old handle. Measured: a plain `m` to the bin does
**not** set the attribute `rr` (the web client sets it itself), so NextFiler keeps the original parent
in its own key (#2756).

`Z` (`restore_trashed`) first catches up strictly ([§6.2](#62-catching-up-with-sc)), then for each key:

| State | Result |
| --- | --- |
| at its original chain already (restored elsewhere) | success, nothing sent |
| gone from the bin, elsewhere outside the bin, the original parent gone, or the parent moved to the Vault or another non-bin place | `PathNotFound` → *gone* (the record is dropped) |
| the original parent is in the bin | failure; the record stays, and `Z` works once the parent is restored |
| the original parent was moved within the Cloud Drive | failure; the record stays |
| another node with the name under the original parent | `AlreadyExists` |
| otherwise | `m` back to the original parent |

A restore to a parent that has moved is refused even though `m` by handle would succeed: the history
holds only the old chain, so the following `Y` could not resolve it (PR#2770 review). Deletion goes
item by item and stops at the first failure, reporting what was done before it (#1764); restoring
goes on with the remaining items after a failure and returns the first error. A permanent deletion
(`d`, `Shift+Delete`) bypasses the bin and returns no key. Undo behaviour across file systems is in
[Undo / Redo](../../architecture/undo_redo.md) and [Keyboard](../operations/keyboard.md).

### 9.8 Timestamps and attributes

Not supported: the API cannot set an item's modification time (it lives in the content fingerprint),
and there are no file attributes. `timestamp_change_support` is `None`, so the Properties dialog
disables the date fields, and a copy to MEGA carries no modification time — `c` is not written.

---

## 10. Tags

Tag keys for MEGA are `mega://<sign-in name>/<chain of handles>`, so they follow the handle, not the
name ([Tags](../ui/tags.md)). A key cannot be derived by joining a name onto the destination
(`transferred_identity_key` returns `None` for MEGA); each route that changes the handle reports the
real one instead:

| Route | How the key follows |
| --- | --- |
| Rename within MEGA | the handle does not change; nothing to do |
| Move within the same MEGA FS (#2755) | `move_items` returns `/<destination chain>/<handle>`; `natively_moved_identity_key` builds the key, and the keys beneath move by prefix, except those of files that are certainly gone from the source, which stay (#3471). `try_exists_each` answers that by handle only, so a sibling whose name is spelled like the handle does not count |
| Copy or move into MEGA from another FS (#2763) | the job re-reads each written file with `landed_identity` and records the folders it creates; the top and **each item beneath** get their own new-handle key (`streamed_into_handles_changes`) |
| Undo / Redo that recreates items in MEGA, or carries them out of MEGA (#2764) | the old handle key is re-pointed to the new handle in the results (`relanded_handle_key`, `descendant_flat_landings`), choosing the longest matching landing |
| Copy or move out of MEGA to another FS (#2764, #2780) | only the top's key is moved by prefix; the keys beneath (handles, which the destination's names cannot replace) are built from the landings the job recorded for each descendant. A child split out by Flatten / Lift finds its source key by appending its handle chain relative to the top, not the names (#2780) |
| Copy within MEGA (server-side) | not carried — the copy gets new handles for every node and reports none of them, so no key can be built |

"Native" is decided by whether the source and destination are **the same FS instance**, not by the
shape of the path: a streamed landing's composed path `/<chain>/Document` looks exactly like a handle.

---

## 11. Threads

| Work | Thread |
| --- | --- |
| Sign-in, the check in `register` | UI thread (synchronous, interactive retry policy) |
| Scheme resolution | UI thread, no communication ([§3.5](#35-after-a-restart)) |
| Session resume, tree fetch, `sc`, file operations | the job's or listing's worker thread, through `block_on_async` |
| Key derivation, proof of work | a blocking Tokio task (the proof of work on up to 8 threads) |
| Upload chunks | a sending thread per writer with its own current-thread runtime |
| `sml` on deleting a connection | a detached thread `mega-close-session` |

`retire()` (disconnect, delete, an expired session found by `resolve`) makes every operation started
afterwards fail with `FileSystemRetired` and drops the decrypted tree, so a tab or job still holding
the `Arc` cannot start new work with the session or the keys. A reader or writer opened before it
runs to its end (a writer's `flush` still sends `p`).

---

## 12. Limitations

- Not shown: the Rubbish Bin, the Vault (Backups), incoming shares. A node shared from another user
  has no usable key ([§8.1](#81-node-keys-and-attributes)).
- No share links, no folder sharing, no server search, no automatic refresh of an open listing
  ([§6.3](#63-ones-own-operations)).
- No overwrite involving a folder; no merging into an existing folder of the same name.
- No timestamps or attributes ([§9.8](#98-timestamps-and-attributes)).
- A copy within MEGA does not carry tags ([§10](#10-tags)).
- A successor table is per FS instance; an old handle does not resolve in another instance
  ([§9.5](#95-overwriting-and-the-successor-table)).
- A full `f` can take seconds on a large account; changes made while it is outstanding by this FS
  are replaced by the fetched tree until the next catch-up.
- No resume of an interrupted download or upload.

---

## 13. Tests

| Test | Server | Runs in CI | Covers |
| --- | --- | --- | --- |
| `crypto_tests` (20) | none | yes | AES modes, v1 / v2 key derivation, raw RSA and the sid, the file key, attributes, chunk MAC and meta MAC, chunk boundaries, base64url — expected values from the SDK's unit tests |
| `hashcash_tests` (7) | none | yes | challenge parsing, threshold, solving, deadline and cancel |
| `error_tests` (5) | none | yes | code, HTTP status and reqwest error mapping |
| `path_tests` (13) | none | yes | chains, same names, the lenient last segment, successors, `resolve_for_write` |
| `tree_tests` (17) | none | yes | building from `f`, broken nodes, chains and ancestors, successors, action packets (`t` / `u` / `d`, moves, versions, idempotence) |
| `client_tests` (43) | `mockito` | yes | the `cs` shapes and retries with the same `id`, proof of work, sign-in v1 / v2 / `tsid` / 2FA outcomes, the sid-user check, session blob and resume, `sc`, `g` / `u` / `p` and quota errors |
| `transfer_tests` (17) | `mockito` | yes | decrypting reader and MAC check, bounded read, 429 retry, chunked upload, spooling, completion token, drop and cancel without commit |
| `filesystem_tests` (69) | `mockito` | yes | listing, same-name checks, writing and overwrite successors, `landed_identity`, copy / move / duplicate and conflicts, delete, restore states, `sc` catch-up, races and fallbacks, expiry and `adopt_session` |
| `connections_tests` (17), `repository` (2) | `mockito` for sign-in and resume | yes | endpoint identity and colliding names, saving only the session, *Stay signed in* off deletes it, resolve without communication, expiry, re-registration that keeps the FS, `disconnect` and `forget` with `sml` |
| `connect_flow` (2 MEGA tests), `virtual_path` (MEGA tests), `item_location`, `tag_follow` | none | yes | dialog reopening, parsing and display, building child paths from the row, tag keys for each route of [§10](#10-tags) |
| `mega_filesystem::live_server_test` (`live_*`, 9 tests) | the real MEGA | no (`#[ignore]`) | same names and duplicate refusal, upload and download with the MAC, rename / move / copy, overwrite through `open_write`, delete → restore → permanent delete, restore refused on a name conflict, `sc` following another client, packet shapes, a large tree |

`mockito` serves plain HTTP only, so TLS and the real server's quirks are covered only by the live
tests. They use **a session saved by the app**, never a password: connect once with "Connect to
MEGA...", then

```
set NEXTFILER_MEGA_LOGIN=<the email address used in the app, or * for the only registered connection>
cargo test --lib mega_filesystem::live_server_test -- --ignored --nocapture --test-threads=1
```

Without the variable they exit successfully, checking nothing. They work only inside
`nf-live-<time>-<pid>-<tag>` created under the Cloud Drive root and remove it by permanent deletion
afterwards, even on a panic; they read the saved session but change no profile. Measuring the
proof-of-work and key derivation is slow in a debug build; the timings above were taken with
`--release`.
