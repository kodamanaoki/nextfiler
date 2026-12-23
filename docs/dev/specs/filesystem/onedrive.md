# OneDrive Access Specification

Detailed specification of NextFiler's access to the OneDrive (Personal / OneDrive for Business) file system.

---

## 1. Components of the file system

### 1.1 Kinds of OneDrive

NextFiler distinguishes two kinds of OneDrive with the `OneDriveType` enum. The implementation is shared as `OneDriveFileSystem`, and `OneDriveProvider` receives the kind at construction and holds it (the Graph API root is `/me/drive` for both, and the URL decomposition branches on the host name).

| Kind | enum value | Host | Description |
| --- | --- | --- | --- |
| **OneDrive Personal** | `OneDriveType::Personal` | `onedrive.live.com` | Personal storage tied to a Microsoft account |
| **OneDrive for Business** | `OneDriveType::Business` | `{tenant}-my.sharepoint.com` | Storage tied to an organization's Microsoft 365 account |

> [!NOTE]
> OneDrive for Business physically lives on SharePoint's `-my.sharepoint.com` host, but the way it is accessed through the Graph API (`/me/drive/root`) is fundamentally different from ordinary SharePoint (`/sites/{siteId}/drives`), so it is an implementation independent of `SharePointFileSystem`.

### 1.2 Resource hierarchy

**OneDrive Personal**:

```text
Drive (onedrive.live.com)
└── Folder ("Documents", "Pictures", etc.)
    └── Subfolder
        └── File
```

**OneDrive for Business**:

```text
Drive ({tenant}-my.sharepoint.com/personal/{username}/Documents)
└── Folder
    └── Subfolder
        └── File
```

In Business, `/personal/{username}` is the user container, and `Documents` under it (or the library name set by the organization) corresponds to the drive root.

### 1.3 Domain model

OneDrive sits on `GraphFileSystem<P>`, the shared foundation of the Graph twins (OneDrive / SharePoint),
and `OneDriveFileSystem` is a **type alias** (`onedrive_filesystem.rs`):

```rust
pub type OneDriveFileSystem = GraphFileSystem<OneDriveProvider>;
```

Main types:

| Type | Location | Purpose |
| --- | --- | --- |
| `GraphFileSystem<P>` | `graph_filesystem.rs` | The body of the `FileSystem` / `WritableFileSystem` trait implementation (shared). It holds `auth_service` / `reqwest::Client` / `base_url` / `sharing_url_cache` and the provider, and handles the outer loop of delete/copy/move and the 202 Accepted → monitor URL polling |
| `OneDriveProvider` | `onedrive_filesystem.rs` | The `GraphProvider` implementation. It has only OneDrive's specific differences (the `/me/drive` root, the 3 kinds of path decomposition, `1drv.ms` sharing links, and `items/{id}` normalization). It holds `OneDriveType` |
| `OneDriveCtx` | `onedrive_filesystem.rs` | The path resolution context (`{url_prefix, item_path}`). The return value of `GraphProvider::resolve_context()`, in which the `items/{id}` form has already been normalized to a canonical path |
| `OneDriveType` | `onedrive_filesystem.rs` | The enum that holds the Personal / Business kind |
| `GraphWriter` | `graph_filesystem/writer.rs` | The `Write` implementation of the upload (it contains `GraphUploadMode::SimplePut` / `UploadSession`). Shared with SharePoint |
| `CloudStreamingReader` | `cloud_primitives.rs` | The streaming `Read` implementation of the download (shared by the cloud FSs). Created by `spawn_streaming_download()` |

The provider-specific points split out into the `GraphProvider` trait are `resolve_context_impl` (called only through
`resolve_context` / `resolve_context_with`, which go through the gate and are not overridden) / `item_path` / `content_root` / `build_result_path` /
`dest_parent_reference` / `is_sharing_url` / `list_sharing_url` / `should_refresh_on_unauthorized` /
`make_error` / `SERVICE_NAME`, plus `supports_conflict_behavior` / `document_url` /
`browser_url`, which have default implementations (the definition of `GraphProvider` is the authority for the full list).

Internal serde types used to deserialize Graph API responses:

| Type | Location | Purpose |
| --- | --- | --- |
| `GraphResponse<T>` | `graph_api_utils.rs` | A generic wrapper for `{ "value": [...], "@odata.nextLink": "..." }` (shared with SharePoint) |
| `GraphItem` | `graph_api_utils.rs` | File/folder metadata (shared with SharePoint) |
| `GraphMonitorResponse` | `graph_api_utils.rs` | The progress-monitoring response of an asynchronous copy operation (shared with SharePoint) |
| `GraphDriveItem` | `onedrive_filesystem.rs` | Metadata of a shared item (`id` / `webUrl`). OneDrive-specific |

---

## 2. VirtualPath::OneDrive

### 2.1 Path representation

The OneDrive path representation defined in `src/domain/virtual_path.rs`:

```rust
VirtualPath::OneDrive {
    url: String,  // percent-encoded https:// WebURL
}
```

**Personal examples**:

```text
https://onedrive.live.com
https://onedrive.live.com/Documents/Reports/Q1.xlsx
```

**Business examples**:

```text
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Reports/Q1.xlsx
```

As with SharePoint (`VirtualPath::SharePoint`), OneDrive also stores a percent-encoded URL. The input is aligned to one spelling by passing it through `normalize_https_url_for_input` (an idempotent decode→encode conversion of the path segments) (a sharing link skips normalization and is stored as spelled; 2.3). Graph's `{item_path}` is handled decoded, and `graph_api_utils::build_graph_url` (percent-encoding per segment) assembles the URL, while `encode_item_path_for_api` handles the path for API calls.

### 2.2 URL detection logic (`is_onedrive_url`)

A string is treated as `VirtualPath::OneDrive` if it matches any of the following:

- Contains `onedrive.live.com`
- Contains `1drv.ms` (the shortened sharing link for Personal; 3.2.1)
- Contains `{tenant}-my.sharepoint.com` (the `-my.sharepoint.com` pattern). However, one that contains `/sites/` or `/teams/` is false (SharePoint's side)

A string that contains `.sharepoint.com` but not `-my.`, and one that is `-my.sharepoint.com` but contains `/sites/` or `/teams/`, are treated as `VirtualPath::SharePoint`.

### 2.3 Normalization flow on input

A URL typed into the address bar is processed by `VirtualPath::from_string` as follows:

```text
1. Is is_sharepoint_sharing_url(path_str) true (a sharing link of the /:X:/g/ form)?
   → Skip normalization and store OneDrive { url: path_str } as it is
     (to keep normalize_https_url_for_input from breaking /:X:/ into %3AX%3A)
2. normalize_https_url_for_input(path_str)
     Normalizes the path segments with an idempotent decode → encode conversion
3. resolve_onedrive_id_query(normalized)
     Resolves the ?id={resid} query and converts it into a path-based URL (as is on failure)
4. Store as OneDrive { url }
```

### 2.4 Decomposition by parse_onedrive_path

`OneDriveFileSystem::parse_onedrive_path(path)` decomposes a URL into `(url_prefix, item_path)`. `item_path` is the relative path (decoded) used for the Graph API's `/me/drive/root:/{item_path}`.

| Host form | url_prefix | item_path |
| --- | --- | --- |
| `onedrive.live.com` (normal) | `https://onedrive.live.com` | `Documents/folder` |
| `onedrive.live.com/personal/{user_id}/...` (after the browser's ?id= expansion) | `https://onedrive.live.com` | The path after the user ID |
| `{tenant}-my.sharepoint.com/personal/{user}/Documents/...` | `https://{host}/personal/{user}/Documents` | The path after the library name |
| `{tenant}-my.sharepoint.com/my` (portal URL) | `https://{host}` | `""` (treated as the root) |

**An important special case for Business**: `Documents` (or the 3rd path segment) corresponds to the drive root, so it is included in `url_prefix` and excluded from `item_path`. This makes `/me/drive/root` correspond to the library root.

### 2.5 Path operations

| Operation | Behavior |
| --- | --- |
| `to_canonical_url()` | Returns the `url` field as it is (`https://` is the canonical URL) |
| `address_bar_path()` | Decodes the URL's path segments into a human-readable form |
| `parent()` | Removes the last segment of the URL. When it matches `url_prefix`, returns `None` as the parent of the drive root (for Personal, `https://onedrive.live.com` is the root with 0 levels, and for the `/personal/{cid}/…` form the root extends up to `personal/{cid}`; #2790). **`None` for a sharing link** (an opaque locator has no upper level, #1796) |
| `join(child)` | Percent-encodes `child` and appends `/{encoded_child}` to the end of the URL. **`None` for a sharing link** (an opaque locator has nothing under it, #1808) |
| `file_name()` | Returns the last path segment of the URL (decoded) |

---

## 3. Ways to access

### 3.1 Typing a WebURL directly

Type a OneDrive web URL in the address bar to access it.

**Personal**:

```text
https://onedrive.live.com
https://onedrive.live.com/Documents/Reports
```

**Business**:

```text
https://contoso-my.sharepoint.com/my
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Reports
```

**Detection condition** (`is_onedrive_url`): A string containing `onedrive.live.com`, `1drv.ms`, or `{tenant}-my.sharepoint.com` (excluding those that contain `/sites/` and `/teams/`).

**Internal representation**: The path segments are normalized (decode→encode) and then stored as `VirtualPath::OneDrive { url }`.

### 3.2 Access via a sharing link

#### 3.2.1 The shortened sharing link of OneDrive Personal (`1drv.ms`)

A shortened link of the form `https://1drv.ms/f/c/...` can be pasted to access it.

**Detection condition** (`is_sharing_url`): `VirtualPath::is_onedrive_short_link`, which judges by the host (called by `is_sharing_url_impl` in `onedrive_filesystem.rs`). `1drv.ms` is a spelling that can actually exist as an item name, so it is not judged by substring.

**Resolution flow**:

1. Encode the sharing link in base64url (`u!{base64}` form) and pass it to the `shares` endpoint
2. Get the item ID and `webUrl` with `GET /shares/{shareId}/driveItem`
3. Get the item's `parentReference.path` with `GET /me/drive/items/{id}`, convert the `/drive/root:/Documents/Temp` form into `Documents/Temp`, and build the canonical path
   - On failure, fall back to `https://onedrive.live.com/items/{id}` (BackSpace does not work, but the listing is shown)
4. Child items are fetched with `/me/drive/items/{id}/children`
   - `/shares/{shareId}/driveItem/children` is not used because it can return an empty list on consumer OneDrive
5. Cache the sharing link → canonical URL mapping in `sharing_url_cache` (for BackSpace navigation)

#### 3.2.2 Sharing links of OneDrive for Business (the `/:X:/g/` form)

A sharing link generated by "Copy link" on a OneDrive for Business folder on SharePoint (`/:f:/g/`, `/:fl:/g/`, etc.) can be pasted into the address bar to access it.

**Detection condition** (`is_sharing_url`): A string containing `/:` and `:/g/`.

**Resolution flow**:

1. Encode the sharing link in base64url and pass it to the `shares` endpoint
2. Get `webUrl` with `GET /shares/{shareId}/driveItem`
3. Use `webUrl` as it is as the canonical URL
4. Child items are fetched with `/shares/{shareId}/driveItem/children`
5. Cache the sharing link → canonical URL mapping in `sharing_url_cache`

### 3.3 Authenticated session

- Run OAuth 2.0 authentication from the menu "Network → Sign in to OneDrive (Personal)" (`IDM_NET_ODP_LOGIN`, for Personal) or "Sign in to Microsoft 365" (`IDM_NET_M365_LOGIN`, for OneDrive for Business; shared with SharePoint)
- After authentication succeeds, `AuthService` holds the access token
- When navigating to a `VirtualPath::OneDrive`, `Navigator` builds a `OneDriveFileSystem` dynamically

### 3.4 Canonical path resolution of a sharing link (BackSpace navigation)

`resolve_canonical_path()` refers to `sharing_url_cache` and returns the resolved WebURL that corresponds to a sharing link URL. This lets a sharing link be converted into an ordinary parent folder path at the time of `BackSpace` (`go_up`).

---

## 4. Browsing the file system

### 4.1 Getting the list of folders/files

**Graph API endpoints**:

| Case | API |
| --- | --- |
| Directly under the drive root | `GET /me/drive/root/children` |
| Inside a subfolder | `GET /me/drive/root:/{item_path}:/children` |
| By item ID (fallback) | `GET /me/drive/items/{id}/children` |
| Personal sharing link | `GET /me/drive/items/{id}/children` |
| Business sharing link | `GET /shares/{shareId}/driveItem/children` |

**Response mapping**:

| Graph API field | `FileItem` field | Notes |
| --- | --- | --- |
| `name` | `name` | File/folder name |
| `size` | `size` | Number of bytes |
| `folder` (presence) | `file_type` | `Some` → `Directory`, `None` → `File` |
| `lastModifiedDateTime` | `last_modified` | ISO 8601 → `SystemTime` conversion |
| `createdDateTime` | `created` | Creation time (#1748). ISO 8601 → `SystemTime` conversion. It is a default property of a driveItem and no `$select` is attached, so it is returned by any of listing, search and single fetch |
| `webUrl` | `path` (PathBuf) | The path of the child item. If `None`, built as `url_prefix + "/" + item_path + "/" + name` |

**Generating the `..` item**: If `item_path` is not empty (not the drive root), a `..` item of `FileType::ParentDir` is automatically added at the head of the list.

### 4.2 Pagination

Fetching additional pages by the Graph API's `@odata.nextLink` is supported. While `next_link` keeps coming back, requests continue in a loop, and all items are collected before returning.

### 4.3 Canonical path resolution from an item ID

When a URL of the `items/{id}` form (for example one expanded from the browser's `?id=` query) is passed as `item_path`:

```text
1. Get parentReference.path with /me/drive/items/{id}
   → convert "/drive/root:/Documents/Temp" into "Documents/Temp"
2. Convert to url_prefix = "https://onedrive.live.com" and move on to the ordinary path-based processing
```

---

## 5. File operations

`OneDriveFileSystem` (= `GraphFileSystem<OneDriveProvider>`) implements the `FileSystem` trait and the
`WritableFileSystem` trait. The bodies of the trait methods are in the shared foundation, and
`OneDriveProvider` plugs in only the URL root (`/me/drive`), the path resolution, the building of the result path, and the assembly of
the parentReference.

### 5.1 Implementation status

| Operation | Method | Status | Graph API |
| --- | --- | --- | --- |
| List | `list_directory` | ✅ Implemented | `GET /me/drive/root/children`, etc. |
| Existence check | `exists` / `try_exists` | ✅ Implemented | `GET /me/drive/root:/{path}` (`try_exists` returns `Ok(false)` only for 404 and `Err` for other failures, #2139) |
| Get item | `get_item` | ✅ Implemented | `GET /me/drive/root:/{path}` |
| Download | `open_read` | ✅ Implemented | `GET /me/drive/root:/{path}:/content` |
| Upload | `open_write` | ✅ Implemented | `PUT` (≤4 MB) / Upload Session (>4 MB) |
| Rename | `rename` | ✅ Implemented | `PATCH /me/drive/root:/{path}` |
| Delete | `delete_items` / `delete_items_partial` | ✅ Implemented | `DELETE /me/drive/root:/{path}` (goes to the recycle bin). **Only Personal** has `trashes_restorably` (#2713): before deleting, it notes the item id and the id of the original parent with `GET ?$select=id,parentReference`, and together with the resolved item_path makes `{id}|{parent id}|{item_path}` the key (`|` appears in neither names nor ids. The original path of the `items/{id}` form cannot be resolved after deletion, so the original location is verified with this item_path), and `Z` restores it with `POST /me/drive/items/{id}/restore` (body `{}`) in `restore_trashed` (measured 2026-10-21: the id is unchanged, and a folder comes back with its contents). The restore returns the item not to the original parent's id but **to the path at the time of deletion** (measured 2026-10-24, #2775). **If a same-name item exists at the original location, restore passes with 200 and renames the existing one to `a(1).txt`**, so the original path is first `GET`; if a different id is there, `AlreadyExists` is returned without calling restore, and if it is the same id it is treated as success. **Before** the restore, it checks whether the id of the item at the old path of the original parent (`GET root:/{parent's item_path}`, or `GET root` for the root) matches the original parent's id in the key, and if it does not match, it does not call restore and leaves a record with an ordinary error. The wording is split by whether `GET items/{parent id}` is alive (if it is not alive, "not restored"; if it is alive, "the original folder was moved"). Because calling restore would break things: **if a different folder of the same name is at the old path, it returns into it with 200** (measured 2026-10-21 for the case where the parent was also in the recycle bin, and 2026-10-24 for the case where the parent was moved and a different folder was created at the old path). If nothing is at the old path it becomes 404, and the case where the original parent (or an ancestor) was **moved or renamed** also falls under this — if the parent is put back in its original place it comes back with 200, so reading 404 as gone would throw away a record that could be restored. Being at the path does not necessarily mean being the original parent, so the ids are compared. If the original parent is at the old path but restore gets 404, it is `PathNotFound` (it can no longer be restored), as it has vanished from the recycle bin. The case where the original parent has also vanished from the recycle bin also falls under "not restored" and the record remains (v1.0 cannot distinguish them). Business is not declared because restore is 400 `notSupported` |
| Copy | `copy_items` | ✅ Implemented | `POST /me/drive/root:/{path}:/copy` |
| Move | `move_items` | ✅ Implemented | `PATCH /me/drive/root:/{path}` |
| Duplicate | `duplicate_item` | ✅ Implemented | `POST /me/drive/root:/{path}:/copy` |
| Create folder | `create_dir` | ✅ Implemented | `POST /me/drive/root:/{path}:/children` |
| Create file | `create_file` | ✅ Implemented | `PUT /me/drive/root:/{path}:/content` |
| Get Office direct link | `document_url` | ✅ Implemented | Business is the item path itself (no API call) / Personal is `d.docs.live.net` (below) |
| Get browser URL | `browser_url` | ✅ Implemented | Business is the item path itself (no API call) / Personal is `GET /me/drive/root:/{path}?select=id,webUrl` |
| Change timestamps | `update_timestamps` | ❌ Not supported | (not supported by the Graph API) |
| Change attributes | `set_attributes` | ❌ Not supported | (not supported by the Graph API) |
| Delete an empty folder | `remove_empty_dir` | ❌ Not implemented | `DELETE driveItem` removes everything under it, so it cannot satisfy "fails unless empty" (#2029) |
| Search | Server-side search | ✅ Implemented | Graph search (#1301). For details see [search_backends.md](../../development/search_backends.md) |
| Root view | `onedrive-root://` | ✅ Implemented | A read-only synthetic view that bundles Personal / Business (#608). `OneDriveRootFileSystem` (`onedrive_root_filesystem.rs`) enumerates the root of each drive as an item, and when not signed in it shows the placeholders `onedrive-personal://` / `onedrive-business://` |

### 5.1.1 Executing a file (external open, #857 / #858)

A file on OneDrive cannot be executed directly by the OS shell, so `as_web_openable()` provides
`WebOpenableFileSystem`. An Office file is opened directly in desktop Office with the Office URI scheme
(`ms-excel:ofe|u|{direct link}`, etc.), and anything else is passed to the default handler
as a browser URL. The route is shared with SharePoint; for details see
5.1.1 of [sharepoint.md](sharepoint.md) (the implementation of `GraphFileSystem` shared by the Graph twins).

**Differences by kind**: In Business the item path can be used as it is for both purposes, whereas in Personal
`document_url` / `browser_url` are assembled separately (`OneDriveProvider` overrides them).

| Kind | Item path | `document_url` | `browser_url` |
| --- | --- | --- | --- |
| Business | `https://{tenant}-my.sharepoint.com/personal/{user}/Documents/{path}` — an existing URL | The item path itself | The item path itself |
| Personal | `https://onedrive.live.com/{path}` — a navigation locator internal to NextFiler | `https://d.docs.live.net/{CID}/{item_path}` | Graph's `webUrl` |

#### Direct link of OneDrive Personal (#858)

The item path of Personal is only a navigation locator, and the real URL (`?cid={cid}&id={resid}`) cannot be
restored. So for Office we assemble the **WebDAV endpoint**
`https://d.docs.live.net/{CID}/{item_path}`. This is in the same form as the URL that Excel's
"File > Info > Copy Path" returns, and the path part is assembled with the same `build_graph_url` as the item path
(percent-encoding per segment), so it matches byte for byte even for folder names containing
non-ASCII characters.

The CID is resolved with one round trip of `GET /me/drive`, taking `id` as the first candidate and the `cid=`
query of the `webUrl` in the same response as the fallback. It is normalized to **lowercase hexadecimal** to match the notation settled on a real machine
(from an item ID it comes with uppercase plus a suffix, like `155619F8C0A76AC3!123`),
and since it does not change while signed in, it is cached in `OneDriveProvider` to skip the round trip from the second time on.

This direct link cannot be used for the browser (`d.docs.live.net` asks for authentication when opened in a browser),
so `browser_url` fetches Graph's `webUrl` separately.

### 5.2 Downloading a file (`open_read`)

The download is run as streaming on a background thread, from the Graph twins' shared `graph_filesystem/download.rs`, by calling the
cloud FS shared primitive `spawn_streaming_download()` (`cloud_primitives.rs`):

1. Finish path resolution (`resolve_context`) synchronously and build the request
   `GET /me/drive/root:/{path}:/content` (for the drive root, `/me/drive/root/content`)
2. Create a dedicated single-threaded Tokio runtime on the background thread
3. Receive sequentially with `response.chunk()`
4. Send the received chunks to `CloudStreamingReader` via `sync_channel(4)`
5. The caller consumes the chunks with `Read::read()`, and is rate-limited by the actual network speed

This lets `cross_fs_copy_items` report realistic download progress.

### 5.3 Uploading a file (`open_write`)

The Graph twins' shared `GraphWriter` (`graph_filesystem/writer.rs`) switches between
2 upload strategies (`GraphUploadMode`) depending on the file size:

| Size | Strategy | Constant |
| --- | --- | --- |
| ≤ 4 MB | **Simple PUT** | `SIMPLE_UPLOAD_LIMIT = 4 MiB` |
| > 4 MB / unknown | **Upload Session (resumable)** | Chunk = 1.25 MiB (4 × 320 KiB) |

**Simple PUT**:

- Accumulates into a buffer on `write()` calls
- At `flush()`, sends `PUT /me/drive/root:/{path}:/content` as 1 request

**Upload Session** (`createUploadSession` → chunk PUT):

1. At `open_write()`, get the session URL with `POST .../root:/{path}:/createUploadSession`
   - `conflictBehavior: "replace"` is specified inside the `item` object of the session creation body
2. A background Tokio task PUTs the chunks (in units of `SESSION_CHUNK_SIZE`) in order with a `Content-Range` header
3. `write()` blocks on `ack_rx.recv()` after `tx.blocking_send()`, and is rate-limited by the actual upload speed
4. When a chunk fails, it tries up to `MAX_CHUNK_ATTEMPTS = 3` times (the first attempt + 2 retries. Linear backoff: 500ms × the number of attempts)
5. A cancel request (`AtomicBool`) is checked before sending a chunk

### 5.4 Copy operation (`copy_items`)

Server-side copy using the Graph API:

```text
POST /me/drive/root:/{srcPath}:/copy[?@microsoft.graph.conflictBehavior=replace]
{
    "parentReference": { "id": "{destFolderId}" },
    "name": "Copied file.docx"   // only when new_name is specified
}
```

- The item ID of the destination folder is resolved beforehand with `GraphFileSystem::resolve_item_id`
- `conflictBehavior` is passed as a URL query parameter (it is ineffective in the request body)
- `conflictBehavior=replace` is attached **only when the destination has an item of the same name and the user chose to overwrite** (#1102).
  Graph does not accept `replace` for a folder, and rejects it with
  `invalidRequest: overwrite is not supported for folders.` even when the destination has no item of the same name, so attaching it unconditionally makes
  copying or duplicating a folder always fail. On routes without a conflict the query is omitted and it is left to Graph's default `fail`
- **For Personal (Consumer), `conflictBehavior` itself is not supported** ([Graph documentation][copy-doc]:
  "The `conflictBehavior` parameter isn't supported for OneDrive Consumer.").
  `OneDriveProvider::supports_conflict_behavior` returns `true` only when `drive_type == Business`,
  and when the user chose to overwrite on Personal, it is stopped before sending with `AppError::OverwriteUnsupported`.
  The same applies when the same-name item at the destination is a folder (`replace` is for files only)

[update-doc]: https://learn.microsoft.com/en-us/graph/api/driveitem-update?view=graph-rest-1.0
[copy-doc]: https://learn.microsoft.com/en-us/graph/api/driveitem-copy?view=graph-rest-1.0
- If the copy source is the root of the drive itself, it is stopped with `AppError::Unsupported`
  (`graph_filesystem::ensure_not_drive_root`; shared by copy/move, #1102)

**Progress monitoring**: When the Graph API returns `202 Accepted`, the URL in the `Location` header is polled at intervals of up to 1.5 seconds to get `percentageComplete`, which is converted into `ProgressInfo` as a percentage on a fixed scale of `total_bytes=100`.

**Conflict handling**: When copying multiple items, if a file of the same name exists at the destination, the user is asked in a dialog to overwrite or skip.

### 5.5 Move operation (`move_items`)

Move using the Graph API:

```text
PATCH /me/drive/root:/{srcPath}[?@microsoft.graph.conflictBehavior=replace]
{
    "parentReference": { "id": "{destFolderId}" }
}
```

- Runs after resolving the item ID of the destination folder with `GraphFileSystem::resolve_item_id`
- Conflict handling uses the same dialog as copy, and **the overwrite judgment and the can-overwrite guard are also exactly the same shape as copy**
  (#1124). The conflict check is `get_item_async` (one round trip gives "whether it exists" and "whether it is a folder"),
  `conflictBehavior=replace` is attached only when overwrite was decided, and a combination that cannot be overwritten
  (the destination is a folder / Personal Consumer) gets `AppError::OverwriteUnsupported` before sending
- When the move source is the drive root itself, it is the same `AppError::Unsupported` as copy (#1102)

### 5.6 Duplicate operation (`duplicate_item`)

Copy within the same folder (with a file name change): calls `copy_item_async` with `dest_parent = src.parent()` and
`overwrite = false` (the duplicate name has its unique name already resolved, so it does not conflict).

### 5.7 Delete operation (`delete_items`)

```text
DELETE /me/drive/root:/{itemPath}
```

- Bulk deletion of multiple items: runs sequentially in a loop
- If deleting an individual item fails, it stops there and returns the error. The part that could be deleted is returned as the result of `delete_items_partial` (previously it only logged the failure and returned success. #2713)
- Personal (`trashes_restorably`) takes the item id with `GET {item}?$select=id` before deleting each item, and returns `TrashedItem{src: original path, trash: item id}` only when it could be taken for every item

### 5.8 Rename operation (`rename`)

```json
PATCH /me/drive/root:/{itemPath}
{ "name": "New name.docx" }
```

If the folder already has an item of the new name, the service refuses the rename with 409 `nameAlreadyExists` and changes neither item,
so the request names no `conflictBehavior`. The documentation of [driveItem: update][update-doc] does not say this; it was measured on real
Personal and Business accounts (2026-12-23, #3483), where `conflictBehavior=fail` made no difference.
It holds for a file and a folder in every combination and for a name that differs only in case. A change of the case of the item's own name succeeds.

### 5.9 Creating a folder (`create_dir`)

```json
POST /me/drive/root:/{parentPath}:/children
{ "name": "{name}", "folder": {}, "@microsoft.graph.conflictBehavior": "fail" }
```

### 5.10 Creating a file (`create_file`)

Creates an empty file:

```text
PUT /me/drive/root:/{parentPath}/{name}:/content?@microsoft.graph.conflictBehavior=fail
(body: empty)
```

If the same name exists it returns 409 `nameAlreadyExists` and does not change the existing content (`supports_exclusive_create() == true`, #2627.
Confirmed on both Personal and Business by the raw API probe with real accounts, 2026-10-13). `create_file` always attaches `conflictBehavior=fail`, without looking at the copy/move
`supports_conflict_behavior` (`false` for Personal).

On success it returns the `VirtualPath::OneDrive` URL of the new item as a `PathBuf`.

### 5.11 Operations between local and OneDrive

Cross-FS copy between local and OneDrive is possible through `open_read` / `open_write`. `job_manager::cross_fs_copy_items` (called by `CopyJob` / `MoveJob`) combines the source side's `open_read` and the destination side's `open_write` to transfer by streaming.

> [!IMPORTANT]
> A cross-FS move (Move) is not supported. When the destination is a different FS, `move_items` of the `FileSystem` trait cannot be called, and it must be handled in two steps, copy + delete.

---

## 6. Async and thread design

### 6.1 The `block_on_async` helper

The methods of the `FileSystem` / `WritableFileSystem` traits have synchronous signatures, so the internal async implementation is wrapped and called with `block_on_async`:

```rust
fn block_on_async<F, R>(future: F) -> R { ... }
```

- When a Tokio context exists: scope a new thread and run `rt.block_on()` inside it (to avoid deadlock)
- When no Tokio context exists: create a new runtime with `new_current_thread` and run on it

### 6.2 Thread model of the download

`open_read` starts a dedicated background thread that has a single-threaded Tokio runtime, and transfers chunks by streaming over `sync_channel(4)`.

### 6.3 Runtime management of the upload task

`open_write` starts the upload task with `spawn_upload_task()` in `graph_filesystem.rs`.
Both Simple PUT and Upload Session behave differently depending on whether a Tokio runtime exists:

- When a Tokio context exists: `handle.spawn()` on the existing runtime (runtime ownership is `None`)
- When no Tokio context exists: create a runtime with `new_multi_thread` and have `GraphWriter` own it
  (the `_runtime` field of `GraphUploadMode`)

When `GraphWriter` is dropped, the runtime is released at the same time.

---

## 7. Error handling

### 7.1 Error type

`AppError::OneDriveError(ErrorDetail)` — covers all OneDrive-related errors.

### 7.2 Kinds of errors

| Error situation | Cause | Example message |
| --- | --- | --- |
| Authentication not completed | The slot of `CloudSchemeProvider` (`get_slot`) is empty → `not_configured` | `error-detail-service-not-signed-in` (`{$service}`: OneDrive Personal / OneDrive for Business) (`scheme_provider.rs`) |
| Sharing link resolution failed | Invalid link / insufficient permission | `error-detail-server-operation-failed` (`{$detail}` is the operation name and the response body) |
| webUrl not obtained | The shared item has no `webUrl` | `error-detail-cloud-no-web-url` |
| Item ID resolution failed | A nonexistent path | `error-detail-server-operation-failed` (`{$detail}`: `resolve item id: …`) |
| API error | Network / server error | `error-detail-server-operation-failed` (`{$detail}` is the operation name and the response body) |
| Copy failed | Insufficient permission | `error-detail-server-operation-failed` (`{$detail}`: `copy item: …`) |
| Move failed | Insufficient permission | `error-detail-server-operation-failed` (`{$detail}`: `move item: …`) |
| Rename failed | Insufficient permission / duplicate name | `error-detail-server-operation-failed` (`{$detail}`: `rename: …`) |
| Upload failed | Session creation / chunk failure | `error-detail-upload-failed` (`graph_filesystem/upload.rs`) |
| Writing to the drive root | item_path is empty | `error-detail-graph-no-write-at-root` |
| Cancellation | User action | `AppError::OperationCancelled` |

### 7.3 Unsupported operations

`AppError::Unsupported` — used for operations that cannot be performed on OneDrive (changing timestamps, changing attributes).

---

## Appendix: List of Graph API endpoints

| Operation | Method | Endpoint |
| --- | --- | --- |
| Root children | GET | `/v1.0/me/drive/root/children` |
| Children by path | GET | `/v1.0/me/drive/root:/{path}:/children` |
| Children by item ID | GET | `/v1.0/me/drive/items/{id}/children` |
| Get item (by path) | GET | `/v1.0/me/drive/root:/{path}` |
| Get item (by ID) | GET | `/v1.0/me/drive/items/{id}` |
| Update item | PATCH | `/v1.0/me/drive/root:/{path}` |
| Delete item | DELETE | `/v1.0/me/drive/root:/{path}` |
| Get an item's id (check before delete / before restore) | GET | `/v1.0/me/drive/root:/{path}?$select=id` (Personal only) |
| Restore from the recycle bin (#2713) | POST | `/v1.0/me/drive/items/{id}/restore` (Personal only. body `{}`) |
| Copy item | POST | `/v1.0/me/drive/root:/{path}:/copy` |
| Get content | GET | `/v1.0/me/drive/root:/{path}:/content` |
| Upload file (PUT) | PUT | `/v1.0/me/drive/root:/{path}:/content` |
| Create upload session | POST | `/v1.0/me/drive/root:/{path}:/createUploadSession` |
| Create folder | POST | `/v1.0/me/drive/root:/{path}:/children` |
| Get shared item | GET | `/v1.0/shares/{shareId}/driveItem` |
| Shared item children | GET | `/v1.0/shares/{shareId}/driveItem/children` |

