# pCloud Access Specification

Detailed specification of NextFiler's access to the pCloud file system (#2534).

> [!IMPORTANT]
> pCloud is **ID-based** storage like Box / Google Drive, but it differs from the other clouds in the following three points.
>
> 1. **Errors always come back with HTTP 200, and the `result` in the body (0 = success) decides success or failure.** The HTTP status alone must not be used to judge.
> 2. **For each account only one of the regions (`api.pcloud.com` / `eapi.pcloud.com`) works.**
>    A correct token sent to the other one also comes back as "invalid token" (2094).
> 3. **Authentication uses the token (implicit) flow**, and the user does not need to register credentials (it works with only the embedded public `client_id`).

> All measurements were taken on 2026-10-20 with a real account (US region). The places where the documentation and reality disagree
> are collected in [§8](#8-pitfalls-found-by-measurement).

---

## 1. Components of the file system

### 1.1 Domain model

pCloud sits on `RestCloudFileSystem<P>`, the shared foundation of the simple REST cluster (Dropbox / Box / Google Drive),
and `PCloudFileSystem` is a **type alias** (`pcloud_filesystem.rs`):

```rust
pub type PCloudFileSystem = RestCloudFileSystem<PCloudProvider>;
```

| Type | Location | Purpose |
| --- | --- | --- |
| `PCloudProvider` | `pcloud_filesystem/provider.rs` | The `CloudProvider` implementation. It holds `api_call` / `api_request`, the only entry points for API calls (region resolution and error mapping), plus the unit operations and the policy hooks |
| `PCloudEntry` and others | `pcloud_filesystem/models.rs` | The serde types of `listfolder` / `stat` / `uploadfile` / `getfilelink`, and the assembly and decomposition of `pcloud://` (`extract_id` / `parse_id` / `format_id`) |
| `open_read` | `pcloud_filesystem/reader.rs` | Streaming download from the signed URL that `getfilelink` returned (no authentication header) |
| `PCloudWriter` | `pcloud_filesystem/writer.rs` | The `Write` implementation of the upload. It accumulates into a temporary file and sends it at `flush` as one length-prefixed `PUT uploadfile` |

### 1.2 Base URLs

| Host | Region |
| --- | --- |
| `https://api.pcloud.com` | US |
| `https://eapi.pcloud.com` | EU |

`PCloudProvider` holds `hosts`, the list of candidate base URLs (the default is the two above). `base_url()` returns an **empty string**
(= not pinned), and the product does not use `CloudHttp.base_url`. Only when a non-empty value is passed does it pin to that host
(a test seam: the shared contract harness passes the mock server's URL).

---

## 2. VirtualPath::PCloud

### 2.1 Path representation

```rust
VirtualPath::PCloud { segments: Vec<(String, String)> }   // (id, display name)
```

**The id includes the kind prefix**: `d<folderid>` (folder) / `f<fileid>` (file). The prefix alone tells the kind,
so there is no need to try `files` → `folders` in turn as with Box.

| Location | Example |
| --- | --- |
| Root | `[("d0", "pCloud")]` |
| Folder | `[("d0", "pCloud"), ("d123", "Documents")]` |
| File | `[("d0", "pCloud"), ("d123", "Documents"), ("f456", "a.txt")]` |

`FileItem.path` and the raw path passed to the FS boundary are `pcloud://d123` / `pcloud://f456` (a bare `d123` means the same).
`extract_id` strips `pcloud://` to get the id, and is a no-op on a bare id.

### 2.2 Canonical URL form (`pcloud://`)

`pcloud://d0:pCloud/d123:%E8%B3%87%E6%96%99` (`id:URL-encoded display name` joined with `/`). `pcloud://` alone
and `pcloud://d0`, which has no display name, are completed to the root (`pCloud`). Identity (`PartialEq`) is decided by the id chain only,
and the display name is ignored.

### 2.3 Path operations

| Operation | Behavior |
| --- | --- |
| `parent()` | Drops the last segment. The parent of the root is `cloud://` (matches the tree hierarchy) |
| `is_root_location()` | Decided by **a match with the root id (`d0`)**, not by the number of levels (the listing item `pcloud://f456` is a child even with a single level) |
| `to_fs_path()` / `fs_boundary_path()` | The id of the last segment (`d123` / `f456`) |
| `service_type()` | `ServiceType::PCloud` |
| `is_cloud()` / `is_id_based()` | Both true |
| `resolve_virtual_path` | Completes a single-segment `pcloud://f456` into an `(id, name)` chain by following `parentfolderid` one level at a time up to the root. If it does not reach the root, it does not assemble anything and returns the input as it is |

---

## 3. Authentication (token flow)

### 3.1 Why the authorization code flow is not used

pCloud's authorization code flow **requires `client_secret`** for the code exchange (`oauth2_token`) and has **no PKCE**.
A secret cannot be embedded in the public repository ([authentication specification](../auth/oauth.md)), and we also want to avoid asking the user to
register their own app as with Box. So we use the **token (implicit) flow, which completes with only a `client_id`**.

### 3.2 Flow

1. Open
   `https://my.pcloud.com/oauth2/authorize?client_id=…&response_type=token&redirect_uri=http://localhost:48486&state=…`
   in the browser with the embedded public `client_id` (`PCLOUD_CLIENT_ID`, the official NextFiler app).
   The app registration allows "Allow implicit grant" and the Redirect URI `http://localhost:48486`.
2. Listen on `127.0.0.1:48486` and `[::1]:48486` (both; if either is taken, the sign-in fails before the browser opens, #3218. The port is fixed as the next after Dropbox 48484 / Box 48485. pCloud also matches the redirect URI exactly).
3. **The token comes back in the URL fragment (`#access_token=…`)**, so it never reaches the server. For the query-less
   `GET /` right after the redirect, it returns a **relay page**, and the page's script replaces the history entry with `/` (`history.replaceState`) and posts the fragment as the body of `POST /cb` with `fetch`; no URL carries the token.
   Limit (#3219): the redirect URL `http://localhost:48486/#access_token=…` still stays in the browser history, because a page cannot delete history; this is a limit of the token flow (the code flow needs a `client_secret`, which cannot be embedded).
4. The body of `POST /cb` (or `GET /` with a query) decides the authorization response; `GET /cb…` is ignored. Connections that are not authorization responses, such as `/favicon.ico`, are
   skipped and listening continues (it receives two or more: the redirect and the relay).
5. **A token whose `state` does not match is made a failure** (CSRF protection against someone else sending a token to the port while it is listening).
   A denial (`error=access_denied`) and an error save nothing, so `state` does not matter for them.
6. The deadline is 120 seconds (applied from outside by the caller).

### 3.3 Token lifetime

- pCloud's token has **no refresh token**. The response also has no expiry, so the expiry at save time is **a provisional 1 year**
  (`PCLOUD_TOKEN_LIFETIME`).
- The actual expiry is decided on the server side. Nothing can renew the token, so the session ends in one of two ways, and either way the user
  signs in again ([overview.md §3](../auth/overview.md#3-authservice-token-acquisition-flow)):
  - **At the provisional expiry.** The 10-minute refresh margin does not apply: `get_access_token` hands the token out until it actually
    expires, then drops it from memory and announces the lost session once (#3162); the background refresh keeps it until then too, then
    drops it and reports `error-detail-no-refresh-token` once (#3142). Only the route that drops it first reports it. The stored token is
    kept, and the restore at a later startup clears it (the next one, unless another instance holds the storage then) ([overview.md §5](../auth/overview.md#5-session-restore-at-startup-try_restore_session)).
  - **When the server refuses it first** (a request whose final result is `AppError::Unauthorized`, §5: 2094 / 1000 / 2095 or a 401; a 2094 /
    1000 during the region resolution only moves on to the other host, §4). The provider reports the token it sent
    to `AuthService::reject_unrenewable`, which drops it, clears the stored token while the storage still holds it, and announces the lost
    session once (#3187; [overview.md §4](../auth/overview.md#4-background-refresh-try_background_refresh)). A token whose app access was
    revoked gets 2095, not 2094 (measured 2026-11-22).
- The response's `hostname` (`api` / `eapi`) is **not saved** (§4).
- For the user information, `userinfo` is tried on both hosts in turn, and the `email` of the one with `result: 0` is taken (empty if both fail).
  A failure to fetch it does not make the sign-in fail.

### 3.4 Storage

`STORAGE_KEY_PCLOUD = "pcloud_token"` (DPAPI-encrypted; `pcloud_token.dat`). No credentials are written to `config.toml`
(`[pcloud]` has only `enabled`; [configuration.md](../operations/configuration.md)).

---

## 4. Region resolution

For each account only one of `api.pcloud.com` (US) and `eapi.pcloud.com` (EU) works. **A correct token sent to the other one also comes back as 2094**,
so 2094 alone cannot tell "wrong region" from "really an invalid token".

**The host is not held in the token.** To avoid adding a service-specific field to `AuthToken` and to keep the storage format the same as the other services,
the FS side decides the region from actual requests.

`PCloudProvider::api_request` (`api_call` is a thin wrapper with `put_body = None`) is the **only entry point**, and reads, writes and
the small PUT of an upload all go through the same rule:

| Situation | Behavior |
| --- | --- |
| `CloudHttp.base_url` is non-empty | Pinned to that host (resolution is skipped; a test seam) |
| The host of that token is already resolved | Send **only there**. 2094 / 1000 / 2095 is `Unauthorized` (no retry) |
| Not resolved | Try the candidates in order with **the actual request itself**. On 2094 / 1000, move to the next candidate. 2095 (revoked) is `Unauthorized` at once, whichever host answers it: trying the next host would let that host's network error replace the refusal. The result of the candidate that returned anything else is returned, and that host is **cached per token only on success** (a failure response is not cached, so it cannot pin the token to a wrong region) |
| Every candidate is 2094 / 1000 | `Unauthorized` |

A wrong region is rejected at the authentication stage and has no side effects (measured), so this retry is safe even for creating operations such as `createfolder`.
The synchronous `open_read` / `open_write` use the same resolution (they run `api_call` through `block_on_async`. `open_write` first resolves and caches the
region with `stat`, and the write body, which runs on another thread, sends directly to that host).

---

## 5. Error mapping

pCloud returns **HTTP 200** even for failures. The judgment is made from the body's `result` (and the message `error`), and it is gathered into the single function `map_api_error`.

| `result` | Meaning | `AppError` |
| --- | --- | --- |
| 0 | Success | — |
| 2094 | Invalid token (a wrong region is the same) | `Unauthorized` |
| 1000 | Log in required | `Unauthorized` |
| 2095 | Revoked token (the user removed the app's access; measured 2026-11-22) | `Unauthorized` |
| 2009 | File not found | `PathNotFound("pcloud://…")` |
| 2005 | Directory does not exist | `PathNotFound("pcloud://…")` |
| 2004 | File or folder already exists | `AlreadyExists(<the conflicting name>)` |
| 2006 | Folder is not empty | `PCloudError` (there is no dedicated `AppError`. Treated the same as Box's `folder_not_empty`) |
| 2001 | Invalid name (contains `/`, etc.) | `PCloudError` |
| 2008 | Quota exceeded | `PCloudError` |
| Others | — | `PCloudError("<method>: <result> <error>")` |

- The string carried by `AlreadyExists` is replaced, in the creating operations `create_dir` / `create_file` and in `rename` / `move_one` / `copy_one`, with the
  conflicting **name** (the same mapping as Box's `item_name_in_use` → `AlreadyExists(name)` and Dropbox's `path/conflict`).
- An `Unauthorized` that leaves the region resolution (§4) or an upload of `PCloudWriter` (§7.3; an HTTP 401 or an authentication `result`
  in the body, for the streaming `PUT` and the zero-byte multipart `POST` alike) is the server's refusal of the token, so the provider
  reports that token to `AuthService::reject_unrenewable` (§3.3, #3187).
- Failures of HTTP itself: 401 is `Unauthorized`, and any other non-200 and a dropped connection are `PCloudError("<method>: HTTP … ")`.
- The display key of `AppError::PCloudError` is `error-pcloud` (argument `message`).

---

## 6. Browsing the file system

| Item | Content |
| --- | --- |
| Listing | `GET /listfolder?folderid=<n>&timeformat=timestamp` → `metadata.contents[]`. **No paging** (everything at once), so the cursor is always `None` |
| Elements | `id` (`d…`/`f…`), `name`, `isfolder`, `folderid` / `fileid`, `parentfolderid`, `size` (files only), `modified`, `created` (integers in Unix seconds with `timeformat=timestamp`) |
| Metadata | `GET /stat?fileid=<n>` for a file, `listfolder` with `nofiles=1` for a folder. The name of the root (`"/"` in pCloud) is aligned to the app's spelling `pCloud` |
| Nonexistent id | 2009 for a file, 2005 for a folder (both are `PathNotFound`) |
| Name identity | `NameEquivalence::Exact` (case-sensitive; §8) |

---

## 7. File operations

### 7.1 Implementation status and APIs used

All are `GET` (only `uploadfile` is `PUT`), with `Authorization: Bearer <token>` attached.

| Operation | Method | pCloud API |
| --- | --- | --- |
| Listing | `list_page` | `listfolder` |
| Metadata | `get_metadata` | `stat` (file) / `listfolder?nofiles=1` (folder) |
| Download | `open_read` | `getfilelink?fileid=` → GET `https://<hosts[0]><path>` **without an authentication header** (`Range` gets 206) |
| Create folder | `create_dir` | `createfolder?folderid=&name=` → `pcloud://d<folderid>` |
| Create file | `create_file` | `POST uploadfile?folderid=&nopartial=1&renameifexists=1` (0 bytes, so a multipart with one empty file part; §7.3). If the returned name differs from the requested one, the renamed file is removed with `deletefile` and `AlreadyExists` is returned |
| Upload (overwrite) | `open_write` | Get the parent and name with `stat`, then `PUT uploadfile?folderid=<parent>&filename=<name>&nopartial=1` (overwrites the same fileid) |
| Rename | `rename` | `renamefile?fileid=&toname=&noover=1` / `renamefolder?folderid=&toname=&noover=1` |
| Move | `move_one` | `renamefile?fileid=&tofolderid=&noover=1[&toname=]` / `renamefolder?folderid=&tofolderid=&noover=1[&toname=]` |
| Copy (file) | `copy_one` | `copyfile?fileid=&tofolderid=&noover=1[&toname=][&mtime=]` |
| Copy (folder) | `copy_tree` in the shared layer | Create the container with `createfolder`, then copy what is under it one item at a time with `copyfile` (`copyfolder` is not used) |
| Delete | `delete_one` | `deletefile?fileid=` / `deletefolderrecursive?folderid=` (both go to the trash) |
| Delete an empty folder | `remove_empty_dir` | `deletefolder?folderid=` (2006 if not empty) |
| Change modified time | `update_modified_time` | `copyfile` onto itself (`fileid`, `tofolderid=<parent>`, `toname=<its own name>`, `mtime`, `ctime=<the original creation time>`. The parent, name and creation time come from `stat`. **`noover` is not attached**) |
| Change attributes | `set_attributes` | ❌ Not supported (`Unsupported`) |

### 7.2 Handling of conflicts

Conflicts are **not left to the server; `noover=1` is always attached so that they stop with 2004** (`renamefile` / `copyfile` silently overwrite without it; §8).
Conflict resolution (overwrite, keep both, skip) is the responsibility of the shared foundation, and the check for an existing item of the same name comes in through two entry points:

- copy/move within the same account — the asynchronous `find_existing` (lists the children and matches the name **case-sensitively**).
  An overwrite with a folder on either side is refused: both items stay and the item is listed with the reason (#3423).
- Copying from another FS, numbering a unique name for a new creation (`unique_name::name_exists`), and descending into an existing folder (`ensure_dest_subdir`) —
  the synchronous `resolve_existing`. Its body is a synchronous wrapper of `find_existing`, and it returns the **real id** (`d…` / `f…`) of the item it found.

`resolve_existing` **must be overridden**. The default `Ok(None)`, combined with `requires_create_before_write() == true`,
is taken to mean "nothing exists", numbering does not work, and `createfolder` / `uploadfile` fail with 2004.

### 7.3 Upload

- The body is the **raw bytes of the file** (not multipart). `Content-Length` is required and is stated explicitly
  (reqwest sometimes does not attach the body length header; #1077 / #1080).
- **Only 0 bytes is not sent with `PUT`.** A zero-length `PUT uploadfile` makes the server **not respond for about 2 minutes**
  (the file is created after that. It was found when, in in-app verification, creating a new file hung for 2 minutes, and during that time the following pCloud jobs were made to wait too).
  A `POST` with no body returns 200 immediately but creates nothing. A **`POST` of `multipart/form-data` with one empty file part**
  creates it within 0.7 seconds, and `renameifexists`, overwriting a file of the same name (0 bytes with the same fileid) and UTF-8 names behave the same as with `PUT`.
  The name used is **the `filename` of the file part**, and the `filename` in the query is ignored (measured 2026-10-20).
  Both `create_file` and the overwrite to 0 bytes (`flush` of `PCloudWriter`) send in this form (`empty_upload_form`).
- `PCloudWriter` accumulates writes into a temporary file (`tempfile::tempfile()`) and fixes the length at an **explicit `flush`**, then sends it as one PUT.
  This is because `size_hint` cannot be relied on and chunked transfer cannot be used. Progress is the number of bytes sent, and cancellation is checked at the boundary of each 64 KiB block.
- **Nothing is sent on `Drop`**. If an empty body were sent on a route aborted before writing, the existing file to be overwritten would become 0 bytes.
- The split upload (`upload_create` / `upload_write` / `upload_save`) is not used (out of scope, §9).

### 7.4 Declared values of the policy hooks

| hook | Value | Reason |
| --- | --- | --- |
| `requires_create_before_write` | `true` | An ID-based service. Spelling `{parent}/{name}` does not give a valid id, so the real id is obtained with `create_file` before writing (`open_write` overwrites an existing fileid) |
| `supports_exclusive_create` | `true` | `create_file` escapes to another name with `renameifexists=1`, and if it became another name it cleans up and refuses, so it does not change an existing entity (#2627) |
| `copies_folders` | `false` | `copyfolder` ignores `toname` and mixes the contents into a folder of the same name. The shared layer replaces it with creating the container plus copying what is under it one item at a time |
| `deletes_permanently` | `false` | `deletefile` / `deletefolderrecursive` go to the trash |
| `trashes_restorably` | `false` | The trash's listing and restore APIs cannot be used with an OAuth token (1000). `trash_one` / `untrash_one` are not implemented |
| `timestamp_change_support` | `ModifiedOnly` | Only the modified time can be changed (self-copy). An operation that sets the creation time to a given value is not declared (a self-copy only keeps it by passing `stat`'s creation time again as `ctime`) |
| `server_side_ops_preserve_modified_time` | `false` (default) | Without `mtime`, `copyfile` makes the modified time the time of the copy, so the source's time is fetched and attached. Rename and move do not use the time (§8) |
| `set_attributes` | `Err(Unsupported)` | pCloud has no concept of attributes |
| `name_equivalence` | `Exact` | Case-sensitive |
| `base_url()` | Empty string | `api_call` decides the region (§1.2 / §4) |

### 7.5 Async and threads

The async side of HTTP is bridged to the synchronous `FileSystem` contract with Tokio. The synchronous entries of `open_read` / `open_write` / `resolve_virtual_path` use
`block_on_async`, the download uses `spawn_streaming_download` (a dedicated thread plus its own single-threaded Tokio runtime), and the upload's flush uses
`block_on_async`. None of them runs on the UI thread (they run on a job thread).

---

## 8. Pitfalls found by measurement

2026-10-20, a real account (US). Includes things that differ from the documentation and from common sense.

| Item | Measurement | Handling |
| --- | --- | --- |
| How errors are returned | Always HTTP 200. Judged by the body's `result` | `api_call` looks at `result`. The HTTP status alone is not used to judge (test `result_nonzero_on_http_200_is_error`) |
| Wrong region | Even a correct token gets 2094 on the other host | The resolution rule of §4 |
| `renamefile` | **Silently overwrites an existing file of the same name** (`deletedfileid` in the response). **With `noover=1` it stops with 2004** (not in the documentation, but it works as measured) | Always `noover=1` on rename / move (tests `rename_sends_noover` / `move_sends_noover`) |
| `renamefolder` | 2004 if the same name exists (`noover=1` is attached too) | Same as above |
| `copyfile` | With `noover=1`, 2004 if one exists. Without it, it overwrites. A copy without `mtime` has modified = now | `noover=1`, and attach the source's modified time as `mtime` |
| `copyfolder` | **Ignores `toname`, and mixes the contents if a folder of the same name exists** | Not used. `copies_folders() == false` leaves it to `copy_tree` |
| `uploadfile` | **If the same name exists, it overwrites with the same fileid** (the content, modified and created become new). With `renameifexists=1` it does not overwrite but creates under another name such as `a (2).txt`. With `mtime`, modified (and created) becomes that value. The response's `metadata` / `fileids` are **arrays** | `create_file` uses `renameifexists=1` and, if it became another name, cleans up and refuses. `open_write` uses the same-name overwrite to keep the same fileid |
| Body | Raw bytes, not multipart. `Content-Length` is required. **A zero-length `PUT` gets no response for about 2 minutes** → for 0 bytes, a multipart `POST` with an empty file part | §7.3 |
| Names | **Case-sensitive** (`a.txt` and `A.TXT`, `dirA` and `DIRA` coexist in the same folder). UTF-8 round-trips as is. `/` is 2001, and `:` `*` pass | `NameEquivalence::Exact` |
| `listfolder` | No paging (everything at once). A nonexistent folderid is 2005 | The cursor is always `None` |
| `getfilelink` | `{hosts, path, expires}`. A GET of `https://<hosts[0]><path>` **without an authentication header** returns the body. `Range` gets 206 | `reader.rs` |
| `copyfile` onto itself | `fileid=X&tofolderid=<parent>&toname=<its own name>&mtime=T` **can change modified to T** (the fileid does not change). **Without `ctime`, created becomes now** → passing the creation time obtained with `stat` again as `ctime` keeps it (measured 2026-10-21. PR #2747 review P2). With `noover` it collides with itself and gets 2004 | `update_modified_time` |
| Modified time on rename | Rename does not change modified | `rename` / `move_one` do not use the `modified` argument (even if the source time is fetched because of the `ModifiedOnly` declaration, it is ignored) |
| Delete | `deletefile` / `deletefolderrecursive` go to the trash (success is result 0, deleting again is 2009). `deletefolder` is 2006 if not empty | Deletion is `deletes_permanently() == false` |
| Trash API | `trash_list` / `listtokens` and the like **cannot be used with an OAuth token (1000)** | Restoring from the trash is out of scope |
| Fields of `userinfo` | The documentation's `uid` is actually `userid` | Only `email` is used for display |
| ID | Folder `metadata.id = "d<folderid>"`, file `"f<fileid>"`. The root is `folderid=0`, `id="d0"`, `name="/"` | `pcloud://d…` / `pcloud://f…` |

---

## 9. Out of scope

The following are not implemented (or cannot be used on a real account).

- **Crypto** (encrypted folders)
- **Sharing links** (`pcloud` public links and invitations)
- **Restoring from the trash** (the trash API cannot be used with an OAuth token, 1000)
- **Server-side search** (`supports_search` is false. Recursive traversal remains)
- **Open in browser** (`browser_url`) and **web URL on the clipboard** (synthesizing a web URL in `path_text`. pCloud's web URL has not been measured,
  so it stays as the fallback to the address bar notation)
- **Split upload** (`upload_create` / `upload_write` / `upload_save`). Data is accumulated into a temporary file and sent as one PUT

---

## 10. Settings

`[pcloud]` in `config.toml` has only `enabled` (hidden by default). Sign-in is from "Sign in to pCloud" in the Network menu.
No credential setup is needed. For details see [configuration.md](../operations/configuration.md).
