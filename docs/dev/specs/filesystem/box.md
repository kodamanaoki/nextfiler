# Box Access Specification

Detailed specification of NextFiler's access to the Box file system.

> [!IMPORTANT]
> Unlike OneDrive / SharePoint (both **URL-path-based** on Microsoft Graph), Box is **ID-based** storage
> that identifies files and folders uniquely by ID (the same type as Google Drive).
> This difference shows up throughout this specification.

---

## 1. Components of the file system

### 1.1 Domain model

Box sits on `RestCloudFileSystem<P>`, the shared foundation of the simple REST cluster (Dropbox / Box / Google Drive),
and `BoxFileSystem` is a **type alias** (`box_filesystem.rs`):

```rust
pub type BoxFileSystem = RestCloudFileSystem<BoxProvider>;
```

The main types defined in `src/infrastructure/box_filesystem.rs` and under `box_filesystem/`:

| Type | Location | Purpose |
| --- | --- | --- |
| `RestCloudFileSystem<P>` | `rest_cloud_filesystem.rs` | The body of the `FileSystem` / `WritableFileSystem` trait implementation (shared). It holds `auth_service` / `reqwest::Client` / `base_url` and the provider, and carries the collect-all-pages loop, the count-based cancel/progress loop and the trait bridge |
| `BoxProvider` | `box_filesystem/provider.rs` | The `CloudProvider` implementation. It holds only the API calls in units of "one page / one item" and the Box-specific policies (flat ids, the 404 fallback across `/folders` ↔ `/files` ↔ `/web_links`, derivation of the duplicate destination, the display name for progress, `requires_create_before_write() == true`, `supports_exclusive_create() == true`) |
| `open_read` | `box_filesystem/reader.rs` | The body of the download (`GET /files/{id}/content`). It checks the kind only after a failure, and drops a `web_link` to `Unsupported` (#1864). `BoxProvider::open_read()` only delegates to it |
| `CloudStreamingReader` | `cloud_primitives.rs` | The streaming `Read` implementation of the download (shared by the cloud file systems). It is produced by `spawn_streaming_download()` |
| `BoxWriter` | `box_filesystem/writer.rs` | The `Write` implementation of the upload (it contains a simple multipart / chunked upload session). A private type inside the module that `open_write()` returns as `Box<dyn Write + Send>` |

The internal serde types used to deserialize REST API responses (`box_filesystem/models.rs`):

| Type | Purpose |
| --- | --- |
| `BoxEntry` | Metadata of a file/folder (`type`, `id`, `name`, `size`, `modified_at`, `content_modified_at`, `created_at`, `parent`) |
| `BoxFolderItems` | The listing response `{ "entries": [...], "total_count", "offset", "limit" }` |
| `BoxUploadResult` | The simple upload response `{ "entries": [file] }` |
| `BoxUploadSession` | A chunked upload session (`id`, `part_size`, `session_endpoints`) |
| `BoxUploadSessionEndpoints` | The actual URLs for part PUT / commit (`upload_part`, `commit`) |

`BoxEntry::to_file_item()` converts a `BoxEntry` into the internal `FileItem`. A folder is recognized by
`type == "folder"`.

### 1.2 Base URLs

| Purpose | URL |
| --- | --- |
| Content API (list, metadata, create, update, delete, copy, move) | `https://api.box.com/2.0` |
| Upload (simple / chunked) | `https://upload.box.com/api/2.0` |

The default is `https://api.box.com/2.0`. In tests it can be replaced with `with_base_url()`. The upload
base URL is derived by `upload_base()` by replacing `api.box.com/2.0` → `upload.box.com/api/2.0`
(in tests the base URL is the mock server's, so the replacement is a no-op and requests go to the same server).

---

## 2. VirtualPath::Box

### 2.1 Path representation

The Box path representation defined in `src/domain/virtual_path.rs`:

```rust
VirtualPath::Box {
    segments: Vec<(String, String)>,  // chain of (item_id, display_name)
}
```

Each segment is a tuple of `(item_id, display name)` and holds the route from the root to the current location.

```text
Root:          [("0", "Box")]
Nested path:   [("0", "Box"), ("folder_id_1", "Folder1"), ("file_id_2", "memo.txt")]
```

> [!NOTE]
> `segments` is merely a **wrapper** that records "which parents were followed to reach the current location". What
> actually matters for FileSystem operations is only the **`item_id` of the last segment**. `to_fs_path()` / `to_path_buf()` return the last ID
> (`"0"` when none is given). The root folder is represented not by a special physical path but by Box's reserved ID string `"0"`.

> [!NOTE]
> Because `box` is a reserved word in Rust, the variant is `VirtualPath::Box`, the struct is `BoxFileSystem`, the module is
> `box_filesystem`, and the `AppConfig` field is `box_storage` (the toml section is
> `[box]` through `#[serde(rename = "box")]`).

### 2.2 Canonical URL form (`box://`)

`to_canonical_url()` returns a string of the following form (`display.rs`):

```text
box://{id}:{name}/{id}:{name}/...
Example (root):    box://0:Box
Example (nested):  box://0:Box/folder_id_1:Folder1/file_id_2:memo%2Etxt
```

- `id` and `name` are separated by `:`, and `name` is URL-encoded
- For backward compatibility the `box://{id}` form (ID only), which has no `:`, is also accepted

### 2.3 URL detection and parsing

`parser.rs` detects the `box://` prefix and parses into `VirtualPath::Box`. It splits into segments at `/` and
interprets each segment as `id:name` (`name` is decoded) or as `id` alone. An empty one (`box://`) falls back to
the root `[("0", "Box")]`.

### 2.4 Path operations

| Operation | Behavior |
| --- | --- |
| `to_canonical_url()` | Returns the `box://...` form above |
| `address_bar_path()` | A human-readable path joining the display names of the segments with `/` (e.g. `Box/Folder1`) |
| `parent()` | `Some(Physical("cloud://"))` if `segments.len() <= 1` (the root) (the "Cloud Drives" section of the tree hierarchy, #656), otherwise removes the last segment |
| `box_child(id, name)` | Returns the child path with `(id, name)` appended to `segments` (keeps the ID chain while listing/navigating) |
| `file_name()` | The display name of the last segment (the ID or `"Box"` when unset) |
| `normalize()` | A no-op because there is no concept of `.` / `..` (returns a clone of itself) |

> [!NOTE]
> The address bar and the move dialog show and accept the human-readable path of `address_bar_path()` (e.g. `Box/Folder1`).
> To turn it back into a `VirtualPath::Box` with an ID chain, `resolve_cloud_display_path` in `keyboard/navigation.rs`
> (shared with Google Drive) reverse-resolves "an exact match, an ancestor, or a direct child (a child is resolved from the
> name → id of the list view)".

---

## 3. Ways to access

### 3.0 Registering credentials (Bring-your-own credentials)

The Box integration uses the **Bring-your-own credentials approach**. The user registers in NextFiler the `client_id` / `client_secret` of an
OAuth 2.0 app that they created in their own Box Developer Console.

> [!IMPORTANT]
> Box's OAuth 2.0 is a **confidential client (`client_secret` required)** and **does not support PKCE** (no `code_challenge` parameter is
> defined for authorize). Trust rests on the `client_secret`. This is the opposite of Dropbox's move to PKCE
> (dropping the secret); as with Google Drive, no official secret is **bundled**. The Box
> `client_secret` is not contained in the distributed binary or the public source.

#### Setup steps

1. Create a new **custom app** in the [Box Developer Console](https://app.box.com/developers/console).
2. Select **"User Authentication (OAuth 2.0)"** as the authentication method (JWT / Client Credentials do not work).
3. On the Configuration tab:
   - Add `http://localhost:48485` to the **OAuth 2.0 Redirect URIs**.
   - Under **Application Scopes**, enable "Read and write all files and folders" (the equivalent of `root_readwrite`).
   - Save the changes.
4. Obtain the `client_id` / `client_secret`.
5. In NextFiler, enter the `client_id` / `client_secret` in the **Settings dialog → "Box"** category and click OK.
   The settings take effect immediately without a restart (the config of `AuthService` is swapped).

> [!IMPORTANT]
> **The redirect URI is matched exactly, down to the port.** Box has no special case like Google's "any port for localhost", so NextFiler uses the
> **fixed port `48485`** for Box
> (`bind_addr` in `oauth_token_provider.rs`, the same scheme as Dropbox). Always register
> `http://localhost:48485` in the Developer Console.
>
> Also, **on an Enterprise managed account the administrator's security policy may reject registering a redirect URI of the `http://localhost` form**
> (an error occurs on save). In that case, ask the administrator to relax the policy, or
> create the app with a personal Box developer account.

#### Storage format

| Item | Stored in |
| --- | --- |
| `client_id` | `[box]` in `config.toml` (plain text, because it is a public identifier) |
| `client_secret` | The DPAPI-encrypted file `<data_dir>/nextfiler/box_client_secret.dat` (removed from config.toml once stored here) |
| Access token / refresh token | A DPAPI-encrypted file (`box_token.dat`) |

> [!NOTE]
> If an older version had written a plain-text `client_secret` in `[box]` of `config.toml`, it is automatically migrated to the
> DPAPI store at startup and removed from `config.toml` once the store holds a copy. If the move fails,
> it stays in `config.toml` and is retried at the next startup
> (`dpapi_secret_store::resolve_or_migrate_box_secret`).

When Box sign-in or navigation to `box://` is attempted while unregistered (`client_id` or `client_secret` is missing),
guidance that leads to the Settings dialog is shown and browser authentication is not started (`AuthConfig::is_ready()` is `false`).

### 3.1 Address bar input

```text
box://
box://0:Box
box://folder_id_1:Folder1
Box/Folder1            # human-readable display path (reverse-resolved by resolve_cloud_display_path)
```

### 3.2 Authenticated session

- OAuth 2.0 authentication is run from the menu "Network → Sign in to Box"
- After a successful authentication, `AuthService` holds the access token; the token refresh timer every main window sets at creation refreshes it in the background (only the primary window acts on it, #798 / #3142)
- `Navigator` (`filesystem_router`) builds a `BoxFileSystem` on navigation to `VirtualPath::Box`
- Immediately before each API call, the token is obtained with `get_token()` and `Authorization: Bearer {token}` is attached

---

## 4. Browsing the file system

### 4.1 Fetching a listing

```text
GET /folders/{folder_id}/items?fields=id,name,type,size,modified_at,content_modified_at,created_at&limit=1000&offset={offset}
```

- `fields`: `id,name,type,size,modified_at,content_modified_at,created_at`
  - The modification time is taken from `content_modified_at`, but `modified_at` is requested too, because a `web_link` has no
    `content_modified_at` and falls back to it (#1847; see 4.2)
- `limit=1000` (Box's maximum)

### 4.2 Response mapping

| Box API field | `FileItem` field | Notes |
| --- | --- | --- |
| `name` | `name` | File/folder name |
| `size` | `size` | Bytes (omitted for folders and the like, giving `0`) |
| `type` | `file_type` | `"folder"` → `Directory`, anything else → `File` |
| `content_modified_at` | `last_modified` | The modification time (#1847). RFC 3339 (with offset) → `SystemTime` conversion. This is also the value the Box web UI shows as "Modified" (measured 2026-08-24). It can be specified by the client with `PUT`, is inherited automatically from the original on copy, and is preserved by rename and move |
| `modified_at` | (a substitute for `content_modified_at`) | The **server-side last-update time**; it is not read as the modification time. The client cannot specify it, and every `PUT /files/{id}` — even a mere rename — advances it to the current time. It is used only as the fallback for a `web_link` (a Box bookmark), which has no `content_modified_at` (#1847. Dropping it leaves the web_link's modification time blank) |
| `created_at` | `created` | The creation time (#1748). RFC 3339 → `SystemTime` conversion. **Not `content_created_at`** — even now that the modification time has moved to `content_modified_at` (#1847), the creation time comes from this field. **For folders `content_created_at` moves in step with `content_modified_at`** (measured 2026-08-24: sending only `content_modified_at` to `PUT /folders/{id}` made `content_created_at` the same value too), so moving to it would make the declaration of `ModifiedOnly`, "only the modification time can be changed", disagree with the behavior for folders |
| `id` | `path` (PathBuf) | Stored in the `box://{id}` form so that it can be passed as is to subsequent operations |

> [!NOTE]
> The `path` of each item returned from a listing is in the `box://{id}` form (ID only). Copy/delete/rename receive this form
> as is, so before an API call `extract_file_id` strips the scheme to get the ID.

### 4.3 Pagination

`offset`-based pagination. `offset` is advanced until `offset + len(entries) >= total_count` or until `entries` is empty,
all items are collected, and only then are they returned.

### 4.4 Fetching metadata and determining the kind

A Box ID carries no kind, and the endpoints fall into **three families: `files` / `folders` / `web_links`**.
The app holds only `box://{id}`, so there is no choice but to try them in order until one hits (`try_item_kinds`).
The fetch (`fetch_entry`) is `GET /folders/{id}` → on `404` `GET /files/{id}` → on `404`
`GET /web_links/{id}`. This 404 fallback is also used to determine the kind in rename / move / delete / copy.

- **`web_links` is always tried last** (#1858). Bookmarks are rare, so adding a third family keeps files at
  one round trip and folders at two; the increase happens only for a web_link (three round trips).
- **The families tried differ per operation.** Only timestamp change uses the two families `files` / `folders`, and must
  not include `web_links` (see "Timestamp change" in 5.1).
- **If the last family also gives `404`, the result is `AppError::PathNotFound`.** Passing the final arm through `check_box_response`
  yields a `BoxError` carrying Box's raw JSON, and "a vanished item" and "a Box-side anomaly" look the same.
  Whether to continue is decided by **whether any family remains** — hard-coding the name of the first family
  silently swallows the last arm when a family is added.

> [!NOTE]
> **A `web_link` (a Box bookmark) appears in the listing as an ordinary file** (anything whose `type` is not `folder` is
> `File`). Measured 2026-08-24 (#1858): `GET /web_links/{id}` **does not return** `size` or
> `content_modified_at` even when they are included in `fields=`. This is absorbed by the `BoxEntry` defaults (`0` / `None` → fallback to `modified_at`).
> `path_collection` is returned, so the location completion (`resolve_virtual_path`) also
> works as is. **It has no body bytes**, so only `open_read` (`GET /files/{id}/content`) cannot reach it.
> However, separately from the kind rounded into `FileType`, `BoxEntry::subkind()` puts `FileItem::subkind`
> (`ItemSubkind::Bookmark`) on the item and carries it to the presentation layer (#1873) — the Web URL route is
> `/web_link/{id}`, a different one, so copy path reads it (5.1.1).

---

## 5. File operations

`BoxFileSystem` (= `RestCloudFileSystem<BoxProvider>`) implements the `FileSystem` / `WritableFileSystem`
traits. The bodies of the trait methods are on the shared foundation side, and each API call in the table below is
implemented as a unit operation of `BoxProvider`.

### 5.1 Implementation status

| Operation | Method | Status | Box REST API |
| --- | --- | --- | --- |
| List | `list_directory` | ✅ Implemented | `GET /folders/{id}/items` |
| Existence check | `exists` / `try_exists` | ✅ Implemented | `GET /folders\|files\|web_links/{id}` (`try_exists` returns `Ok(false)` only for 404; any other failure is `Err`, #2139) |
| Get item | `get_item` | ✅ Implemented | `GET /folders\|files\|web_links/{id}` |
| Download | `open_read` | ✅ Implemented | `GET /files/{id}/content` (follows 302). The body is `box_filesystem/reader.rs`. A `web_link` has no body bytes, so `AppError::Unsupported` (#1864) |
| Upload | `open_write` | ✅ Implemented | `POST /files/{id}/content` (simple) / upload session (chunked) |
| Rename | `rename` | ✅ Implemented | `PUT /files\|folders\|web_links/{id}` `{ "name": ... }` |
| Delete | `delete_items` | ✅ Implemented | `DELETE /files\|web_links/{id}` / `DELETE /folders/{id}?recursive=true` (`recursive` is attached only to the folder arm). It goes to the trash, and `Z` restores with `POST /{files\|folders\|web_links}/{id}` (`trashes_restorably`, #2713) |
| Copy | `copy_items` | ✅ Implemented | `POST /files\|folders\|web_links/{id}/copy` |
| Move | `move_items` | ✅ Implemented | `PUT /files\|folders\|web_links/{id}` `{ "parent": { "id": ... } }` |
| Duplicate | `duplicate_item` | ✅ Implemented | `POST /files\|folders\|web_links/{id}/copy` (a wrapper) |
| Create folder | `create_dir` | ✅ Implemented | `POST /folders` `{ name, parent }` |
| Create file | `create_file` | ✅ Implemented | Simple upload of an empty file (`POST /files/content`). A same-name item gives 409 `item_name_in_use` and the existing one is unchanged (`supports_exclusive_create() == true`, #2627) |
| Remove empty folder | `remove_empty_dir` | ✅ Implemented | `DELETE /folders/{id}` (without `recursive`). A non-empty folder gives 409 `folder_not_empty`, and a file id gives 404 on `folders`, so nothing but a folder is deleted (#2029) |
| Search | server-side search | ✅ Implemented | `GET /search` (offset is capped at 10000). See [search_backends.md](../../development/search_backends.md) for details |
| Timestamp change | `update_timestamps` | ✅ Implemented (modification time only) | `PUT /files\|folders/{id}` `{ "content_modified_at": ... }`. `TimestampSupport::ModifiedOnly` (#1847). Because the read side moved to `content_modified_at`, **the field that can be written and the value that is read are now the same field** (it was unsupported at the time of #1846 because the read side was `modified_at`, which cannot be specified). The creation time is not possible — `content_created_at` moves in step with `content_modified_at` for folders and cannot be specified independently. **Sub-seconds are dropped before sending** (Box does not accept a fractional part as RFC 3339 and returns 400. Measured 2026-08-24. Google Drive, conversely, needs sub-seconds to be passed, #1845). **This is the only place where two families are tried, and it must not include `web_links`** (#1858). Rename, move, delete and copy added `web_links` as a third family, but `PUT /web_links/{id}` carrying `content_modified_at` **returns 200 and silently ignores it, and `modified_at` advances to "now" through that PUT** (measured 2026-08-24) — adding it would give "it shows success but nothing changes" (the same shape as #1828). **Even among operations that go through the same `update_item`, whether they "reach a web_link" differs per operation.** So a `web_link` is dropped to `AppError::Unsupported` (#1847. `PUT /files\|folders/{id}` gives 404 on both, and left as is it would be a false "not found" error even though the entity exists). The determination is a single `GET /web_links/{id}` after the failure, so the round trips on the success route do not increase |
| Attribute change | `set_attributes` | ❌ Not supported | (`AppError::Unsupported`) |
| Get browser URL | `browser_url` | ✅ Implemented | Synthesized from `box://{id}`, but **one round trip is needed to ask the kind that decides the spelling** (#1859. `GET /files\|folders\|web_links/{id}`; files go first, so an ordinary file takes one round trip). The URL route is strict per kind, and mixing them up gives a 404 inside Box (5.1.1) |
| Get Office direct link | `document_url` | ❌ Not supported | Box has no direct link for desktop Office |

### 5.1.1 Running a file (external open, #858)

A file on Box cannot be run directly by the OS shell, so `as_web_openable()` provides
`WebOpenableFileSystem`. It has no direct link for desktop Office, so
`document_url` stays at the default `Err`, and running (Enter / double-click) **always falls to the browser route**.

Box's Web URL is a pure function of the id alone (`box_web_url` in `domain/cloud_web_url.rs`), but
**the route splits into three by kind, and mixing them up gives a 404 page inside Box** (measured 2026-08-26,
#1859: putting a bookmark's id on `/file/` gives "The page you are looking for could not be found.").

| Kind | URL | Notes |
| --- | --- | --- |
| File | `https://app.box.com/file/{id}` | |
| Folder | `https://app.box.com/folder/{id}` | The root is id `0` |
| Bookmark (`web_link`) | `https://app.box.com/web_link/{id}` | **Box redirects to the referent** (measured 2026-08-26: `web_link/48284096920` → `folder/394572347602`). There is no need to re-fetch the referent URL from the API |

`box://{id}` does not carry the kind, so **there are two ways to obtain the kind, and the cost each can pay differs**:

- The **run route** (`browser_url`) fires one `GET /files|folders|web_links/{id}` to ask (#1859).
  It is one request for the one item the user explicitly opened, so it is acceptable for the UI thread to stall for
  one round trip (the same decision as Google Drive's method of the same name fetching `webViewLink`).
- **Copy path** (#863) runs synchronously from the `V` press, and a multi-selection would mean one round trip per item,
  so it cannot afford a round trip. So **the kind is carried along at listing time** — `BoxEntry::subkind()` puts
  `FileItem::subkind` (`ItemSubkind::Bookmark`) on the item, and the presentation side reads it (#1873).

In both, the mapping is the single `BoxItemKind::from_item`, and `BoxEntry::web_url_kind()` only calls it
from `(is_folder, subkind)`, so **the two routes can never split into different spellings**.

### 5.2 create-before-write

`requires_create_before_write()` returns `true`. Box has no endpoint that creates a metadata-only file, so
`create_file()` **simple-uploads an empty file** to **obtain the real ID**, and `open_write()` then uploads a
**new version** to that ID (the same pattern as Google Drive).

`create_file()` returns 409 `item_name_in_use` when a file of the same name exists, and does not change the existing content.
`supports_exclusive_create()` is `true` (#2627. A raw API probe against a real account, 2026-10-13).

### 5.3 Download (`open_read`)

It calls `GET /files/{id}/content`, follows the `302` redirect (the delivery URL of the entity), and receives by streaming.
The body is `open_read` in `box_filesystem/reader.rs`, and `BoxProvider::open_read()` only delegates to it.
`open_read` hands the request and the Box-specific response validation to the shared primitive `spawn_streaming_download()` (`cloud_primitives.rs`),
and the `Read` of the entity is the shared
`CloudStreamingReader` (a background thread + a `sync_channel` buffer of 4).

Only when the download fails does it check the kind with `GET /web_links/{id}`, and if it is a `web_link` (a bookmark) it drops to
`AppError::Unsupported` (#1864), because a bookmark has no body bytes and `/files/{id}/content` gives 404.
No round trip is added to the success route.

### 5.4 Upload (`open_write`)

`BoxWriter` switches strategy by size (the threshold is the constant inside the writer, `CHUNK_THRESHOLD = 20 MiB`):

| Size | Strategy | API |
| --- | --- | --- |
| ≤ 20 MiB / unknown | **Simple multipart** | `POST /files/{id}/content` (a multipart of `attributes` + `file`) |
| > 20 MiB | **Chunked upload session** | `POST /files/{id}/upload_sessions` → `PUT` each part → `commit` |

- **simple**: sends `attributes` (JSON) and a `file` part as multipart/form-data. For a new version
  `attributes` is an empty object `{}`, and for a new creation it holds `{ name, parent }`. The `attributes` part is not omitted, because
  Box requires it.
- **chunked**: creates the session specifying `file_size`, and sends parts in units of the response's `part_size`.
  Each part PUT carries `Digest: sha=<base64(SHA-1(part))>` and `Content-Range`, and collects the response's `part`
  objects. After all parts are sent, it finalizes by sending `commit` the array of all parts and the whole-file `Digest: sha=<base64(SHA-1(file))>`.
- The part PUT / commit URLs are **not built by ourselves; the `session_endpoints` of the session-creation response are used**
  (because the upload host can change by region and so on).
- Chunked needs the total size at session creation, so **it falls back to simple when the size is unknown**.
- `write()` applies backpressure by waiting for the ACK, and is rate-limited by the actual upload speed.
- On a chunk failure it tries at most `MAX_CHUNK_ATTEMPTS = 3` times (the first attempt + 2 retries).

> [!NOTE]
> Chunked upload delegates the orchestration to the shared `ChunkUploader` (`chunk_uploader.rs`).
> To express Box's specific commit, a **`finalize()` hook that is a no-op by default** was added to `ChunkUploadStrategy`, and
> `BoxChunkStrategy::finalize()` performs the commit. Microsoft Graph / Google Drive finalize with the response to
> the last chunk, so they use the default implementation of `finalize()` (a no-op) as is, and their behavior does not change.

### 5.5 Rename / move / copy / delete

All try `files` → `folders` → `web_links` in this order (4.4). `404` only means "not in that family", so
it moves to the next family, and if it is `404` to the end the result is `PathNotFound`.

- **Rename**: `PUT /files\|folders\|web_links/{id}` `{ "name": ... }`.
- **Move**: `PUT /files\|folders\|web_links/{id}` `{ "parent": { "id": dest } }` (swapping the parent ID. Box has a single parent).
- **Copy**: `POST /files\|folders\|web_links/{id}/copy` `{ "parent": { "id": dest }, "name"? }`.
- **Delete**: `DELETE /files\|web_links/{id}`, and for folders only `DELETE /folders/{id}?recursive=true` (goes to the trash).
  `trashes_restorably` is `true` (#2713). `trash_one` is the same DELETE, and since the id does not change it returns the input path as the key.
  **`recursive=true` is attached only to the folder arm** — do not drag it into kinds that have no children.
- **Restore** (`untrash_one`, #2713): `POST /files|folders|web_links/{id}` (body `{}`). It tries `files` → `folders` →
  `web_links` in this order; on 404 it goes to the next family, and if all families give 404, `PathNotFound` (it can no longer be restored). Measured (2026-10-21):
  success is 201 (id unchanged, to the original parent, a folder with its contents). A same-name item exists in the original parent → 409 `item_name_in_use`
  (the existing one is unchanged) → `AlreadyExists` with the name from `GET /{kind}/{id}/trash?fields=name`. The parent is also in the trash → 400
  `invalid_request_parameters` (restoring the parent restores the children too). A POST to an item that is already alive → 403
  `access_denied_insufficient_permissions` → if `GET /{kind}/{id}?fields=item_status` is `active`, it was restored
  from outside, so this too is treated as success. The generic `try_item_kinds` passes everything other than 404 to `check_box_response` and cannot
  tell 409 / 403 apart, so it has a dedicated loop.

All four of these reach a `web_link` (a bookmark) too (measured 2026-08-24, #1858). Only
download and timestamp change do not. The destination of a delete is also the trash, as with files / folders
(after the `204` of `DELETE /web_links/{id}`, `GET /web_links/{id}/trash` returns `item_status:"trashed"` and a
`purged_at` 30 days later), and `deletes_permanently()` can stay `false`.

When moving to another name for "keep both", the `name` is put in the body of the move `PUT` alongside, finishing in one round trip.

### 5.5.1 Conflict resolution for copy/move within the same account (#1153)

This route does not pass through the shared layer's `cross_fs_copy_items` (= the place that asks about conflicts), because `supports_native_transfer()` is `true`. The detection of a same name at the destination and the application of `ConflictResolver` are done on the FS side.

- **Detection**: enumerate the children of the destination folder and look up a name match (the same means as `resolve_existing`. With flat ids
  a synthesized path does not become a valid id and `exists` is always false, #774).
- **Overwrite**: copy has no replace-equivalent specification, and a same name gives `409 item_name_in_use`, so it is done in
  four steps: **(1) transfer under a temporary name → (2) confirm by listing that it was placed → (3) delete the existing id → (4) rename to the target name with `PUT`**.
  **Deletion happens only after the transfer succeeds** (deleting first would turn a failed transfer into the loss of the existing item). This deletion
  goes to the trash and can be restored (#862).
- **Overwrite with a folder on either side**: nothing is sent for that item, both items stay, it is listed with the reason, and the
  transfer goes on (#3423). Deleting the existing item would lose a file that merely has the folder's name, or a folder together with
  its contents.
- **Keep both**: put `resolve_duplicate_name` (`foo.txt` → `foo~1.txt`) in the `name` of the copy.

See [Steps to add a cloud storage provider](../../development/cloud_storage_providers.md#conflict-resolution-for-copymove-within-the-same-account) for details.

### 5.6 Progress monitoring

Copy/move/delete report progress per item (`processed_items / total_items`). The real name cannot be restored from a `box://{id}` path, so
the display name passed by the caller (`names`) is preferred in the progress UI.

### 5.7 Operations between local ↔ Box

Cross-FS copy is possible through `open_read` / `open_write`. `job_manager::cross_fs_copy_items` combines the
source side's `open_read` and the destination side's `open_write` and transfers by streaming.
Files over 20 MiB are sent through a chunked upload session.

---

## 6. Async and thread design

To call the internal async implementation from the synchronous signatures of `FileSystem` / `WritableFileSystem`,
`block_on_async` in `infrastructure/async_utils.rs` is used:

- When a Tokio context exists: build a separate thread with `std::thread::scope` and `rt.block_on()` (to avoid deadlock)
- When none exists: create a new runtime with `new_current_thread` and run on it

The background task of a chunked upload runs on the existing Tokio runtime (or on a dedicated runtime created inside `open_write`), and
cooperates with `write()`/`flush()` through an mpsc + ACK channel.

---

## 7. Error handling

### 7.1 Error types

`AppError::BoxError(ErrorDetail)` — covers all Box-related errors.

| Error situation | Returned type |
| --- | --- |
| Invalid token (HTTP 401) | `AppError::Unauthorized` |
| HTTP / network / JSON parse failure | `AppError::BoxError` |
| Attribute change | `AppError::Unsupported` |
| `open_read` / modification-time change of a `web_link` | `AppError::Unsupported` (#1864 / #1847) |
| 404 through the last family of `files` / `folders` / `web_links` | `AppError::PathNotFound` (4.4) |
| Cancel | `AppError::OperationCancelled` |

---

## Appendix: List of REST API endpoints

Base URL: `https://api.box.com/2.0` (only uploads use `https://upload.box.com/api/2.0`)

| Operation | Method | Endpoint | Main parameters |
| --- | --- | --- | --- |
| List | GET | `/folders/{id}/items` | `fields`, `limit`, `offset` |
| Get metadata (folder) | GET | `/folders/{id}` | `fields` |
| Get metadata (file) | GET | `/files/{id}` | `fields` |
| Get metadata (bookmark) | GET | `/web_links/{id}` | `fields` (`size` / `content_modified_at` are not returned) |
| Download | GET | `/files/{id}/content` | (follows 302) |
| Create folder | POST | `/folders` | body: `{ name, parent: { id } }` |
| Upload (simple) | POST | `{upload}/files/content` / `{upload}/files/{id}/content` | multipart: `attributes` + `file` |
| Create upload session | POST | `{upload}/files/{id}/upload_sessions` | body: `{ file_size }` |
| Upload part | PUT | `{session_endpoints.upload_part}` | `Digest`, `Content-Range` |
| Commit upload | POST | `{session_endpoints.commit}` | `Digest`, body: `{ parts }` |
| Rename / move | PUT | `/files\|folders\|web_links/{id}` | body: `{ name }` / `{ parent: { id } }`. Only timestamp change excludes `/web_links` (5.1) |
| Copy | POST | `/files\|folders\|web_links/{id}/copy` | body: `{ parent: { id }, name? }` |
| Delete (file / bookmark) | DELETE | `/files\|web_links/{id}` | — |
| Delete (folder) | DELETE | `/folders/{id}` | `recursive=true` |
| Restore from the trash (#2713) | POST | `/files\|folders\|web_links/{id}` | body: `{}`. 404 goes to the next family, 409 `item_name_in_use` is checked with `GET /{kind}/{id}/trash?fields=name`, and 403 with `GET /{kind}/{id}?fields=item_status` |

OAuth 2.0 endpoints:

| Purpose | URL |
| --- | --- |
| authorize | `https://account.box.com/api/oauth2/authorize` |
| token | `https://api.box.com/oauth2/token` |
| redirect (fixed) | `http://localhost:48485` |
| Scope | `root_readwrite` |
