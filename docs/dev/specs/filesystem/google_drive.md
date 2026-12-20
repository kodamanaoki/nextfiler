# Google Drive Access Specification

Detailed specification of NextFiler's access to the Google Drive file system.

> [!IMPORTANT]
> Unlike OneDrive / SharePoint (both **URL-path-based** on Microsoft Graph), Google Drive is **ID-based** storage
> that identifies files and folders uniquely by ID. This difference shows up throughout this specification.

---

## 1. Components of the file system

### 1.1 Domain model

Google Drive sits on `RestCloudFileSystem<P>`, the shared foundation of the simple REST cluster (Dropbox / Box / Google Drive),
and `GoogleDriveFileSystem` is a **type alias**
(`google_drive_filesystem.rs`):

```rust
pub type GoogleDriveFileSystem = RestCloudFileSystem<GoogleDriveProvider>;
```

The main types defined in `src/infrastructure/google_drive_filesystem.rs` and under `google_drive_filesystem/`:

| Type | Location | Purpose |
| --- | --- | --- |
| `RestCloudFileSystem<P>` | `rest_cloud_filesystem.rs` | The body of the `FileSystem` / `WritableFileSystem` trait implementation (shared). It holds `auth_service` / `reqwest::Client` / `base_url` and the provider, and carries the collect-all-pages loop, the count-based cancel/progress loop and the trait bridge |
| `GoogleDriveProvider` | `google_drive_filesystem/provider.rs` | The `CloudProvider` implementation. It holds only the API calls in units of "one page / one item" and the Google Drive-specific policies (flat ids, derivation of the duplicate destination, the display name for progress, `TimestampSupport::ModifiedOnly`, and so on) |
| `CloudStreamingReader` | `cloud_primitives.rs` | The streaming `Read` implementation of the download (shared by the cloud file systems). It is produced by `spawn_streaming_download()` |
| `GoogleDriveWriter` | `google_drive_filesystem/writer.rs` | The `Write` implementation of the upload (it contains Simple media / a resumable session). A private type inside the module that `open_write()` returns as `Box<dyn Write + Send>` |

The provider-specific points cut out into the `CloudProvider` trait are the unit operations `list_page` / `get_metadata` /
`create_dir` / `create_file` / `rename` / `delete_one` / `copy_one` / `move_one` /
`update_modified_time`, the conflict detection `find_existing`, the bridges `open_read` / `open_write`, and
the policy hooks such as `item_name` / `duplicate_parent` / `requires_create_before_write` / `copies_folders` /
`resolve_existing` / `name_equivalence` / `is_same_item`.
Google Drive-specific hooks also include the following (the definition of the `CloudProvider` trait is the canonical source for the complete list):

- `deletes_permanently`: `delete_one` (permanent deletion) does not go through the trash (`true`, #862).
- `trashes_restorably` / `trash_one` / `untrash_one`: a normal delete is sent to Drive's trash (`PATCH /files/{id}` `{"trashed": true}`) and brought back with `{"trashed": false}` (`true`, #2712). The ID does not change.
- `export_plan` / `open_export`: export of native formats (5.3.1).
- `resolve_virtual_path`: aligns the spelling of the root to `("root", "Google Drive")` and completes the location of each segment.
- `supports_exclusive_create`: `true` (5.1, #2627).
- `timestamp_change_support`: `TimestampSupport::ModifiedOnly`.

The internal serde types used to deserialize REST API responses (`google_drive_filesystem/models.rs`):

| Type | Purpose |
| --- | --- |
| `DriveFile` | Metadata of a file/folder (`id`, `name`, `mime_type`, `size`, `modified_time`, `parents`) |
| `FileListResponse` | The listing response `{ "files": [...], "nextPageToken": "..." }` |

`DriveFile::to_file_item()` converts a `DriveFile` into the internal `FileItem`. A folder is recognized by
`mime_type == "application/vnd.google-apps.folder"`.

### 1.2 Base URL

The default is `https://www.googleapis.com/drive/v3` (`BASE_URL` in `google_drive_filesystem/provider.rs`).
The shared foundation side holds the value returned by `GoogleDriveProvider::base_url()` in the `base_url` field and passes it around to each operation as
`CloudHttp { client, base_url, token }`. In tests it is replaced with the mock server URL by `with_base_url()`
(`#[cfg(test)]`).

---

## 2. VirtualPath::GoogleDrive

### 2.1 Path representation

The Google Drive path representation defined in `src/domain/virtual_path.rs`:

```rust
VirtualPath::GoogleDrive {
    segments: Vec<(String, String)>,  // chain of (file_id, display_name)
}
```

Each segment is a tuple of `(file_id, display name)` and holds the route from the root to the current location.

```text
Root:          [("root", "Google Drive")]
Nested path:   [("root", "Google Drive"), ("folder_id_1", "Folder1"), ("file_id_2", "memo.txt")]
```

> [!NOTE]
> `segments` is merely a **wrapper** that records "which parents were followed to reach the current location". What
> actually matters for FileSystem operations is only the **`file_id` of the last segment**. `to_fs_path()` / `to_path_buf()` return the last ID
> (`"root"` when none is given). The root of My Drive is represented not by a special physical path but by the ID string `"root"`.

### 2.2 Canonical URL form (`gdrive://`)

`to_canonical_url()` returns a string of the following form (`display.rs`):

```text
gdrive://{id}:{name}/{id}:{name}/...
Example (root):    gdrive://root:Google%20Drive
Example (nested):  gdrive://root:Google%20Drive/folder_id_1:Folder1/file_id_2:memo%2Etxt
```

- `id` and `name` are separated by `:`, and `name` is URL-encoded
- For backward compatibility the `gdrive://{id}` form (ID only), which has no `:`, is also accepted

### 2.3 URL detection and parsing

`parser.rs` detects the `gdrive://` prefix and parses into `VirtualPath::GoogleDrive`.
It splits into segments at `/` and interprets each segment as `id:name` (`name` is decoded) or as `id` alone.
If nothing follows `gdrive://` (there is no segment at all), it becomes the root `[("root", "Google Drive")]`.

### 2.4 Path operations

| Operation | Behavior |
| --- | --- |
| `to_canonical_url()` | Returns the `gdrive://...` form above |
| `address_bar_path()` | A human-readable path joining the display names of the segments with `/`. `"Google Drive"` if empty |
| `parent()` | `Some(Physical("cloud://"))` if `segments.len() <= 1` (the root) (the "Cloud Drives" section of the tree hierarchy, #656), otherwise removes the last segment |
| `google_drive_child(file_id, display_name)` | Google Drive only. Returns the child path with `(file_id, display_name)` appended to `segments` (`None` for other variants). Keeps the ID chain while listing/navigating |
| `join(child)` | Appends `(child, "")` to `segments` (the display name is settled by the subsequent listing) |
| `file_name()` | The display name of the last segment (the ID or `"Google Drive"` when unset) |
| `normalize()` | A no-op because there is no concept of `.` / `..` (returns a clone of itself) |

---

## 3. Ways to access

### 3.0 Registering credentials (Bring-your-own credentials)

The Google Drive integration uses the **Bring-your-own credentials approach**. The user registers in NextFiler the `client_id` / `client_secret` of an OAuth client
issued in their own Google Cloud project.

> [!IMPORTANT]
> Google's "desktop app" type of OAuth requires the `client_secret` for token exchange even when PKCE is used, and by
> specification the secret cannot be dropped (unlike Dropbox's move to PKCE). So NextFiler **does not bundle**
> an official secret and adopts the approach in which each user registers their own credentials. Google's
> `client_secret` is not contained in the distributed binary or the public source.

#### Setup steps

1. Create a project (or select an existing one) in the [Google Cloud Console](https://console.cloud.google.com/).
2. Enable the **Google Drive API** under "APIs & Services → Library".
3. Configure "APIs & Services → OAuth consent screen".
   - User Type: **External** for personal use.
   - Add `.../auth/drive` / `.../auth/userinfo.email` / `.../auth/userinfo.profile` to the scopes.
     `.../auth/drive` (full Drive access) is a Google **restricted scope**, and
     unless it is explicitly added to the consent screen, Google returns a partially granted token and listing fails with 403
     (`ACCESS_TOKEN_SCOPE_INSUFFICIENT`).
   - If the publishing status is "Testing", add your own Google account as a **test user**
     (otherwise authorization is rejected).
4. Under "APIs & Services → Credentials → Create credentials → OAuth client ID", select **Application type =
   Desktop app** and create it, and obtain the `client_id` and `client_secret`.
5. In NextFiler, enter the `client_id` / `client_secret` in the **Settings dialog → "Google Drive"** category and
   click OK. The settings take effect immediately without a restart.

#### Storage format

| Item | Stored in |
| --- | --- |
| `client_id` | `[google_drive]` in `config.toml` (plain text, because it is a public identifier) |
| `client_secret` | The DPAPI-encrypted file `<data_dir>/nextfiler/google_drive_client_secret.dat` (removed from config.toml once stored here) |
| Access token / refresh token | A DPAPI-encrypted file (`google_drive_token.dat`) |

> [!NOTE]
> If an older version had written a plain-text `client_secret` in `[google_drive]` of `config.toml`,
> it is automatically migrated to the DPAPI store at startup and removed from `config.toml` once the
> store holds a copy. If the move fails, it stays in `config.toml` and is retried at the next startup
> (`dpapi_secret_store::resolve_or_migrate_google_drive_secret`).

When Google Drive sign-in or navigation to `gdrive://` is attempted while unregistered (`client_id` or `client_secret` is missing),
`AppError::CredentialsNotConfigured` shows guidance that leads to the Settings dialog, and browser authentication is
not started.

> [!NOTE]
> **Insufficient-scope error (403 `ACCESS_TOKEN_SCOPE_INSUFFICIENT`)**: if a refresh token issued before the full-scope request
> remains in DPAPI, a silent refresh does not go through `prompt=consent`, so it keeps being renewed with the
> old (narrow) scope, and listing fails with 403. This 403 is dropped not to raw JSON but to
> `AppError::AuthorizationScopeInsufficient`, and the guidance "Please sign out and sign in again, granting all requested
> permissions" is shown (`check_drive_response`). Signing out → signing in again renews it to a token with the complete
> `drive` scope and resolves it. The same error also occurs when `.../auth/drive` has not been added to the consent screen
> (step 3 of the setup steps above), so in that case check the scope settings of the consent screen.

### 3.1 Address bar input

```text
gdrive://
gdrive://root:Google%20Drive
gdrive://folder_id_1:Folder1
```

### 3.2 Authenticated session

- OAuth 2.0 authentication is run from the menu "Network → Sign in to Google Drive"
- After a successful authentication, `AuthService` holds the access token
- `Navigator` (`filesystem_router`) builds a `GoogleDriveFileSystem` on navigation to `VirtualPath::GoogleDrive`
- Immediately before each API call, the token is obtained with `get_token()` and `Authorization: Bearer {token}` is attached

> [!NOTE]
> The current implementation does not distinguish My Drive from Shared Drives. It only follows the `parents`
> array, and there is no branching by drive type.

---

## 4. Browsing the file system

### 4.1 Fetching a listing

```text
GET /files?q={query}&fields=...&pageSize=1000&orderBy=folder,name
```

- Query: `'{parent_id}' in parents and trashed = false`
- `fields`: `id,name,mimeType,size,modifiedTime,createdTime,shortcutDetails(targetId,targetMimeType),trashed`
- `pageSize=1000` (the Drive API's maximum)

### 4.2 Response mapping

| Drive API field | `FileItem` field | Notes |
| --- | --- | --- |
| `name` | `name` | File/folder name |
| `mimeType` | `file_type` | `application/vnd.google-apps.folder` → `Directory`, anything else → `File`. **For a shortcut, `shortcutDetails.targetMimeType` is looked at instead** (4.4, #1869) |
| `shortcutDetails` | (material for `file_type`) | The referent of a shortcut (`application/vnd.google-apps.shortcut`) (#1869). It has `targetId` / `targetMimeType`. It is returned **only when the item is a shortcut**, and if the referent is deleted or inaccessible the fields inside are dropped |
| `size` | `size` | Bytes. **It is returned for native formats too** (measured 2026-08-26: 25403 for a document, 15836 to 33592 for spreadsheets). The statement here that "native formats are `0`" was wrong (#1868). However, **it is not the amount of body bytes** — it is vastly different from the actual byte count of `export` (exporting the same document to docx gives 3,032,344 bytes = about 119 times). It is `0` for folders (there is no `size` field). **The progress and size hint of export (5.3.1, #1874) do not use this value, and take the `Content-Length` of the `export` response** |
| `modifiedTime` | `last_modified` | RFC 3339 → `SystemTime` conversion |
| `createdTime` | `created` | The creation time (#1748). RFC 3339 → `SystemTime` conversion. Returned only when requested by including it in `fields` |
| `mimeType` | `subkind` | Puts `ItemSubkind::GoogleNative(kind)` on the native formats that can be exported (`…apps.document` / `.spreadsheet` / `.presentation` / `.drawing` / `.script` (#1874), and Google Vids `…apps.vid`, which is carried out through `files.download` (#3079, 5.3.2)). **A shortcut gets the referent's kind**. Native formats that cannot be exported (`…apps.form` / `.site` / `.map` / `.jam` / `.fusiontable`) get `ItemSubkind::GoogleApp(kind)`, which carries the kind for the icon (#3066): `export_plan` stays `None` and copying still stops at the diagnosis of #1868. Being a subkind, it also makes the edit command refuse the item as not writable (as for the exportable kinds) instead of failing at the fetch. Ordinary files and folders are `None`. The MIME → subkind → icon extension (`.gdoc`, `.gform`, …, as registered by Drive for desktop) correspondence is the single table `GOOGLE_FILE_TYPES` in `domain::google_export` |
| `id` | `path` (PathBuf) | Stored in the `gdrive://{id}` form so that it can be passed as is to subsequent operations |
| `trashed` | (material for the `get_metadata` determination) | Whether it is in the trash (#2165). In a listing it is always `false` because `q` filters first. `GET /files/{id}` returns 200 even for an item in the trash, so `get_metadata` maps it to `PathNotFound` when this is `true` (5.1). **A descendant whose parent went into the trash is also `true`** |

> [!NOTE]
> The `path` of each item returned from a listing is in the `gdrive://{id}` form (ID only). Copy/delete/rename receive this form
> as is, so before an API call `extract_file_id` strips the scheme to get the ID.

### 4.2.1 Icons of Google-native files without Drive for desktop (#3067)

Where Google Drive for desktop registers `.gdoc` and the like, the shell supplies the icon (#3066).
Without it nothing is registered, so the app fetches the icon of each kind itself
(`src/infrastructure/google_drive_icons.rs`). `system_icon::resolve_role_icon` is the entry: only a
row that carries a remote icon MIME type gets a Drive icon, and every other row goes through
`resolve_icon` as before.

- **Host**: `https://drive-thirdparty.googleusercontent.com/256/type/<mime>`. It is the host that
  Drive's `iconLink` field points at, and it answers **without authentication** (no token is sent).
- **Size**: only 256 px is requested. The size segment is undocumented and only 16 / 32 / 48 / 64 /
  128 / 256 answer; other sizes such as 20, 24 and 40 return 404 (measured 2026-11-17). One
  256 px PNG (about 3.6 KB) is decoded down to the size a view needs. An unknown MIME type answers
  200 with a generic picture, so only the kinds of `GOOGLE_FILE_TYPES` are requested, and a body
  that is not a PNG counts as a failure.
- **Timing**: once per kind per process, on the icon resolver's worker thread, never the UI
  thread. The rows are listed with the generic icon first, and the icon is swapped in when the
  fetch ends.
- **Disk cache**: `cache\gdrive-icons\<kind>.png` next to the executable. A copy older than 30
  days is fetched again, and the old one stays in use if that fails.
- **Backoff and offline**: one failure stops every fetch for 5 minutes, and the rows keep the
  generic icon. The listing is not slowed down.
- **With Drive for desktop**: when the extension is registered, nothing is fetched and the #3066
  route is used as is.
- **Checking on a real machine** (debug builds only): set `NEXTFILER_DEBUG_GOOGLE_ICONS_UNREGISTERED`
  (any value) to make the app treat the extensions as unregistered even on a PC that has Drive for
  desktop. Set `NEXTFILER_DEBUG_GOOGLE_ICON_BASE_URL` to replace the icon host, for example with a
  local server (or an unreachable address to see the offline behaviour).

### 4.3 Pagination

While `nextPageToken` is returned, additional requests are made in a loop, and all items are collected before being returned.

### 4.4 Shortcuts (#1869)

A Drive shortcut (`application/vnd.google-apps.shortcut`) is an item that has **neither body bytes nor children**,
and `shortcutDetails` points to the referent. `ShortcutResolveJob` (#1054 / #1055 / #1062), which resolves Windows `.lnk` / `.url`,
determines `LinkKind` **by extension**, so this kind, which has no extension, does not get onto that route.

**Identity stays on the shortcut itself, and only the kind and the passage are moved to the referent.**

| What | Which one is looked at | Why |
| --- | --- | --- |
| `FileItem.path` | **The shortcut's own id** | The target of rename, delete and move is the shortcut. Putting the referent's id there would delete the original when the user thinks they deleted the shortcut |
| `FileItem.file_type` | The referent's `targetMimeType` | Lines up a shortcut to a folder as a folder. Zero round trips (it rides on the `files.list` response) |
| Listing underneath (`list_page`) | The referent's id | Lets the user descend under the shortcut |
| Reading the body (`open_read`) | The referent's id | `alt=media` does not hold for a shortcut |
| `browser_url` | **Nothing is changed** (the shortcut itself) | `webViewLink` is returned for a shortcut too (the measurement below). Even if a fallback destination were prepared, it would never be reached |

If the referent is deleted or inaccessible, `targetMimeType` is dropped along with its field, so the kind returns to
its own mime (= shortcut) and **a broken link lines up as a file**. Tipping it to a folder would make it look like
an "empty folder", which would be worse as a symptom.

**The size stays 0.** `shortcutDetails` has only the referent's id and mime, and knowing the referent's size
would take one more round trip per item. It was judged not worth paying round trips for the number of items in a listing.

#### Measurements (2026-08-26, a real account)

| What was measured | Result |
| --- | --- |
| `shortcutDetails` in `files.list` | Returned (a shortcut to a folder lined up as `<DIR>`) |
| `shortcutDetails` in `files.get` | Returned (`targetId` could be obtained and the re-fetch held) |
| `?alt=media` on a shortcut id | **Fails**. In the control build with the re-fetch removed, the preview of the same item became "Couldn't generate a preview 0 B", and the build with it rendered the referent's image |
| A shortcut's `webViewLink` | **Returned**. The value is `https://drive.google.com/file/d/{the shortcut's id}/view?usp=drivesdk` = it points to **itself, not the referent** |
| A shortcut whose referent was deleted | `targetMimeType` is dropped, and it lines up as a "file" in the listing |

#### The trigger for the swap

**If trying does not work, fetch the referent just once and redo it.** Whether the parent is a shortcut cannot be told from the
id, and the parties that hand over that id (tab restore, Pinned, argv, hierarchy-preserving copy) do not
carry it around either, so checking first would **put one round trip on every ordinary route**.

| Route | Trigger | Round trips added |
| --- | --- | --- |
| `list_page` | The first page is empty (`'{id}' in parents` gives 200 + an empty list even for a shortcut) | One, when entering an empty folder |
| `open_read` | A download failure (since #1864 it returns after looking at the response headers) | One, when it could not be read |

No memo (cache) is kept. The contents of a folder are a value that changes from outside, and "it was not empty a moment ago"
cannot be used as grounds.

#### Continuation cursor

`pageToken` is **tied to that `q`**, so when the second page of a listing under a shortcut
rebuilds `q` from the shortcut's own id, the token and the query disagree (this appears only when the referent's children exceed
`pageSize` = 1,000). So the continuation cursor that `list_page` returns has
**the parent id from which that page was actually fetched** bound into it, separated by `\u{1}`.

The cursor is an opaque value that `list_page` creates and only `list_page` receives (the shared layer just passes it
through), so this spelling is closed inside the provider. It is not bound in only for shortcuts but
**always** — branching would make the "bare token" and the "bound value" indistinguishable when a token containing the separator arrives.

#### Cycles

Taking the kind from the referent makes `is_dir()` true, so **if a shortcut pointing to folder A sits
inside A**, the hierarchy-preserving copy (5.5.1) creates folders endlessly. `CopyCtx::reproduced` sees only the containers
created by this operation, so **it matches none of the cycles that were there from the start**. Flat-id systems
cannot hold a containment relation, and cannot reject at the entry point as S3 does (#1844). The source descended from is recorded in `CopyCtx::visited`
and the descent is stopped. The container for the entry of the cycle (one empty folder) remains at the destination.

The record is a **stack** (popped when the descent finishes). Piling up "the places descended into even once in this operation" would
also skip branches that are not cycles — when, under A, there are Z (with Y further under it) and a shortcut to Z, Y is already on the stack
at the point of descending through the shortcut side, and **the contents are missing entirely**. The skipped result
is not an error, so it silently vanishes.

---

## 5. File operations

`GoogleDriveFileSystem` (= `RestCloudFileSystem<GoogleDriveProvider>`) implements the `FileSystem` /
`WritableFileSystem` traits. The bodies of the trait methods are on the shared foundation side, and each
API call in the table below is implemented as a unit operation of `GoogleDriveProvider`.

### 5.1 Implementation status

| Operation | Method | Status | Drive REST API |
| --- | --- | --- | --- |
| List | `list_directory` | ✅ Implemented | `GET /files?q=...` |
| Existence check | `exists` / `try_exists` | ✅ Implemented | `GET /files/{id}?fields=id,name,...,trashed`, the same as `get_item` (`try_exists` returns `Ok(false)` only for `PathNotFound`; any other failure is `Err`, #2139). **An item in the trash (200 + `trashed: true`) is also `Ok(false)`** (#2165) — the same boundary as `trashed = false` in the listing, matching Box (404 for an item in the trash). The vanished-folder determination for the displayed folder (`fs_path_presence`) looks at `try_exists` (#2164) |
| Get item | `get_item` | ✅ Implemented | `GET /files/{id}?fields=id,name,...,trashed`. Maps 404 and `trashed: true` to `PathNotFound` (#1310 / #2165) |
| Download | `open_read` | ✅ Implemented | `GET /files/{id}?alt=media`. Native formats have no body bytes and cannot be reached (5.3, #1868). On failure it re-fetches just once with the referent as a shortcut (4.4, #1869) |
| Export | `open_export` | ✅ Implemented | `GET /files/{id}/export?mimeType=...` (5.3.1, #1874). Converts native formats to docx / xlsx / pptx / png etc. and takes them out (the format is selectable in settings, #1885). **Only copy and drag-and-drop / paste to the outside go through it** |
| Upload | `open_write` | ✅ Implemented | `PATCH /upload/.../files/{id}` (media / resumable) |
| Rename | `rename` | ✅ Implemented | `PATCH /files/{id}` `{ "name", "modifiedTime" }` (#1845. A PATCH of `name` alone advances the modification time to the current time, so the previous value is put in the same request) |
| Delete | `delete_items` / `delete_items_permanently` | ✅ Implemented | A normal delete is `PATCH /files/{id}` `{ "trashed": true }` (Drive's trash. The ID does not change. #2712), and a permanent delete (`Shift+Delete`) is `DELETE /files/{id}` (does not go through the trash, #862). **Undo (`Z`) has `restore_trashed` bring it back to the original place with `{ "trashed": false }`, and Redo (`Y`) sends it to the trash again.** An item that was completely removed from Drive's trash before the undo cannot be restored and gives an error (the 404 of untrash is mapped to `PathNotFound`, and that item is dropped from the record so it does not block the history. Drive's trash is emptied after 30 days). The Virtual Trash (#1434) is not used. The `delete_one` for overwrite and the cleanup after export remain permanent deletion as before |
| Copy | `copy_items` | ✅ Implemented | A file is `POST /files/{id}/copy`, a folder is hierarchy-preserving (5.5.1, #1844) |
| Move | `move_items` | ✅ Implemented | `PATCH /files/{id}?addParents=...&removeParents=...` |
| Duplicate | `duplicate_item` | ✅ Implemented | Goes through the same `copy_item` as copy (a folder is hierarchy-preserving) |
| Create folder | `create_dir` | ✅ Implemented | `POST /files` (folder mimeType) |
| Create file | `create_file` | ✅ Implemented | `POST /files` (metadata only). Even if a same-name item exists, it creates **a new entity with a different id** and does not change the existing one (measured 2026-10-13: POSTing twice with the same name → both 200 with different ids). `supports_exclusive_create() == true` (#2627) |
| Timestamp change | `update_timestamps` | ⚠️ Partially supported | `PATCH /files/{id}` `{ "modifiedTime": ... }` (modification time only. Creation/access times are not supported) |
| Attribute change | `set_attributes` | ❌ Not supported | (`AppError::Unsupported`) |
| Get browser URL | `browser_url` | ✅ Implemented | `GET /files/{id}?fields=id,name,mimeType,webViewLink` (the same for a shortcut. See the measurement in 4.4) |
| Get Office direct link | `document_url` | ❌ Not supported | Google Drive has no direct link for desktop Office |

### 5.1.1 Running a file (external open, #858)

A file on Google Drive cannot be run directly by the OS shell, so `as_web_openable()` provides
`WebOpenableFileSystem`. It has no direct link for desktop Office, so
`document_url` stays at the default `Err`, and running (Enter / double-click) **always falls to the browser route**
(`browser_url` to the default handler with `ShellExecuteW`). Google Docs /
Sheets and so on are opened in the web editor.

The URL uses the `webViewLink` of `files.get` as is. It is also possible to synthesize
`https://drive.google.com/open?id={id}` from the ID, and copy path to the clipboard
(`domain/cloud_web_url.rs`, #863) does so, but that is best-effort and allows no API round trip. The run route
can afford one round trip, so `webViewLink`, which returns the correct editor URL for each document kind,
is preferred.

### 5.2 create-before-write

`requires_create_before_write()` returns `true`. On Google Drive, before uploading a file's body,
`create_file()` creates a metadata-only file to **obtain the real ID**, and then the content is
uploaded to that ID.

`create_file()` creates a new entity with a different id even if a same-name file exists, and does not change the existing entity
(`supports_exclusive_create() == true`, #2627).

### 5.3 Download (`open_read`)

`GoogleDriveProvider::open_read()` is a thin bridge that only hands the request and the Drive-specific response validation to the shared primitive `spawn_streaming_download()`
(`cloud_primitives.rs`):

1. Run `GET /files/{id}?alt=media` on a dedicated Tokio runtime on a background thread
2. Receive incrementally with `response.chunk()` and send to `CloudStreamingReader` through a `sync_channel` (buffer 4)
3. The caller consumes with `Read::read()`, rate-limited by the actual network speed

> [!IMPORTANT]
> **Native formats such as Google Docs (`application/vnd.google-apps.*`) cannot pass through here** (#1868).
> The entity exists only on Drive, and `?alt=media` returns 403 (measured 2026-08-26: `"reason":
> "fileNotDownloadable"` / `"Only files with binary content can be downloaded. Use Export with
> Docs Editors files."`). **The same body is returned for a request thrown at a folder**.
>
> In a listing, `to_file_item` makes everything other than `FOLDER_MIME` a uniform `FileType::File`, so they can be selected just like ordinary files,
> and cross-FS copy, the lazy rendering of drag-and-drop / paste to the outside, hash
> verification, file splitting and duplicate scanning all pass through here. **If you use Drive, they almost always exist**, so
> the reachability is higher than Box's `web_link` (which does not exist unless you create one, #1864).
>
> The translation is done by `check_drive_response`, and the construction of the URL is not changed. **No round trip to check the kind is needed**
> — the server names the reason, so there is not a single determination request that would correspond to the "fire `/web_links/{id}` after the failure" that Box needed.
>
> However, **only when it fails, one `GET /files/{id}?fields=name` is fired to attach the item's name**
> (PR#1876 review P2). The wording instructs "open that item in the browser and export it", so
> without the name, under a folder or with a multi-selection, **it is not clear which one to export** and it just stops. The FS-boundary
> path is the opaque id `gdrive://{id}` and contains no name, and the `FileItem.name` that the caller (`cross_fs_copy_items`) holds
> is discarded by `open_read(&src_path)?`, so this layer is the only one that can look up the name.
> **It is fired only for this failure**, and does not increase on the success route, insufficient scope, a network drop, or quota exceeded
> (pinned by `expect(0)` in the tests). If it cannot be fetched it stays `None` and falls to wording that does not touch the name — **the id is not
> substituted** (`1a2B3c…` is noise to the user, #1427).
>
> **This function does not route to export (`files/{id}/export`)** (even after #1874). Conversion changes the semantics of copy
> from "carry the same thing" to "convert and export", so only the routes where that has meaning go through a separate entry point
> (`open_export`). See 5.3.1 for details. A native format that arrives here is correctly stopped by the #1868 diagnostic, **even if it is an exportable kind**.

### 5.3.1 Export (`open_export`, #1874)

Takes native formats such as Google Docs out **converted into another format**.

```text
GET /files/{id}/export?mimeType={format to export}
```

| Kind (`mimeType`) | Selectable formats (**bold is the default**) | Setting key (`[google_drive]`) |
| --- | --- | --- |
| `application/vnd.google-apps.document` | **docx** / odt / rtf / pdf / txt / epub / md | `export_document` |
| `application/vnd.google-apps.spreadsheet` | **xlsx** / ods / pdf / csv / tsv | `export_spreadsheet` |
| `application/vnd.google-apps.presentation` | **pptx** / odp / pdf / txt | `export_presentation` |
| `application/vnd.google-apps.drawing` | **png** / pdf / jpg / svg | `export_drawing` |
| `application/vnd.google-apps.script` | json (**no choice**) | — |
| `application/vnd.google-apps.vid` (Google Vids) | mp4 (**no choice**; through `files.download`, 5.3.2) | — |

The correspondence between each format's `mimeType` and its extension is held by the `ExportFormatSpec` constants of `domain::google_export`.
The `mimeType` of the URL fired and the extension of the name created at the destination **come from the same single value** — with separate spellings,
breaking one would not change the shape of the output and **both mutations would slip through** (#1842). `pdf` appears in
all four kinds, but its spelling exists in only one place, the `PDF` constant.

Because there is a **separate type per kind** (`DocumentFormat` / `SpreadsheetFormat` / `PresentationFormat` /
`DrawingFormat`), a combination such as choosing `epub` for a spreadsheet cannot be written.
`GoogleNativeKind::spec` only looks up the corresponding field from the kind, and has no arm that
rejects an invalid combination at run time. Apps Script and Vids have no choice, because Drive returns only one format
(no combo box with a single option is shown).

**The default is Drive's own download default** = the fixed values of #1874, so the output of a user who writes no setting
does not change. Unset and unknown spellings all fall back to the default (it is easier to notice that a setting is not taking effect than to silently
get a different format through a typo). `csv` / `tsv` become **the first sheet only** by Drive's specification.

#### How the selection reaches the exporting side (#1885)

`domain::google_export::ExportFormatCell` (a thin wrapper around `Arc<RwLock<GoogleExportFormats>>`) is
**held by the Google Drive `FileSystem` instance**, and `export_plan` reads from it. It distributes not the settings
themselves but the resolved values (the same as #1375 / #1502).

The two routes that go through export — cross-FS copy (`copy_one_item`) and drag-and-drop / paste to the outside
(descriptor collection of `virtual_data_object`) — **both call the FS's `export_plan`**, so there being a single cell
directly means "the two routes see the same selection". The form that carries the setting per route
(`TransferPolicy` of #1486) is not adopted — external drag-and-drop does not pass through the job layer via `EntrySet`, so the same
means cannot be used.

The cell is created by `main` at startup and shared by `CloudFileSystems` and the GD FS. There are three points where the FS is built
(session restore at startup / right after sign-in / lazy creation by the router), and all go through
`google_drive_filesystem(auth, cloud_fs.google_export_formats())`. On a settings change,
`CloudFileSystems::set_google_export_formats` **only swaps the contents of the cell** and does not
replace the slot — replacing it would break the same-FS determination by `Arc::ptr_eq` for the open tabs.

> [!NOTE]
> The cell is rewritten at run time, so **changing the setting during a copy can change the format item by item within the same job**.
> The convention of `TransferPolicy` that "two generations are not mixed in the middle of the same operation" does not hold here.
> The destination's name and content are always correct as a pair (`ExportFormatSpec` keeps the pair) and nothing is lost,
> so this is accepted in exchange for the wiring that runs through the two routes.

**Native formats that cannot be exported** (Forms, Sites, Maps, Jamboard) have no kind and still fall to
`GoogleDriveNotDownloadable` of #1868. It is not "every native format can now be carried".

> [!IMPORTANT]
> **Only copy and drag-and-drop / paste to the outside convert.** Of the five routes that go through `open_read`, the remaining
> three — hash verification, file splitting and duplicate scanning — are correct not converted (verifying the converted byte stream
> does not tell the identity of the source, and comparing conversion results with each other does not reveal duplicates on Drive).
> Which routes convert is decided not by a branch but by a **type**: the capability trait `ExportableFileSystem` is
> looked up with `FileSystem::as_exportable()`, and only the routes that did so call `open_export`.

**The destination's name is `name + extension`** (`Memo` → `Memo.docx`). It is added even to a name that already ends in the same extension
(the same convention as Drive's own download. Omitting it would make same names with different contents indistinguishable). **Conflict detection,
the numbering of "keep both" and `create_file` are all done with this name** — querying with the original name would fail to pick up a conflict even when
`Memo.docx` already exists at the destination, and would overwrite without showing a confirmation. The flat-id destination uses the
name matching of `resolve_existing`, and the path-based one uses `exists` of the synthesized path, and the two **guard different windows**,
so both have a check.

**The total is the response's `Content-Length`.** The listing's `size` is not the amount of body bytes (4.2 above). The denominator
can be swapped because `open_read` comes before `open_write` (#1878) — in the reverse order, the real total
would be known only after the upload has started, too late for the progress and the size hint.
`Content-Length` always equals the number of body bytes (the `reqwest` features have no `gzip` / `brotli` /
`deflate`, so no transparent decompression happens). For a response that does not state it, "unknown" is passed, and **it is not filled with a guessed value**.

**A converted item is returned as `ItemOutcomeKind::Converted`** (`copy_one_item`). The exported `.docx` is
not identical to the Drive native document; comments, revision history and the state of co-editing are lost. Returning `Copied`
would make `MoveJob` delete the source, and those cannot be restored from the converted export (the deletion of the source goes to Drive's trash [#2712], so it can be restored from the Web trash. Drive's trash
counts toward the quota and stays for up to 30 days — the same treatment as the source of a local cross-FS move going to the shell's Recycle Bin.
The surplus deletion of a folder-sync mirror likewise goes to Drive's trash).

**It is not folded into `CopiedPartial`** (PR#1884 review P2). That one suppresses the Move's source deletion and at the same time
**drops the destination from the Undo record**, so even a Copy that could be safely undone would become impossible to undo. Only the
former is to be suppressed. A tree in which unfinished carrying and conversion are mixed is `CopiedPartial` (the more constrained one wins).

**A MOVE by external drag-and-drop does not go through `ItemOutcome`**, so the same item is also put into `presentation`'s
`Collected::retained_tops` (PR#1884 review P1). With two decision points for deletion,
unless both are closed as a pair, the source Google Doc disappears **only when dragged outside**.

A **shortcut** (#1869) cannot be `export`ed with its own id. The kind has already been reflected in the plan through `effective_mime` (= the format and name are correct), so
**only on failure** it re-fetches once with the referent's id. The name is taken from the same
one round trip and attached to `GoogleDriveNotDownloadable` / `GoogleDriveExportTooLarge`.
**The round trips on the success route are one** (pinned by `expect(0)` in the tests).

**Over 10 MB** is returned as 403 `exportSizeLimitExceeded` and is
dropped to `AppError::GoogleDriveExportTooLarge`. It is the same 403 as `fileNotDownloadable` but the user's next move differs
(the former does not change however many times it is tried; the latter can be downloaded from the browser), and without separating them, the hole that #1868 closed — "making a 403 read as fixable by signing in again" — would reopen.

**Drag-and-drop / paste to the outside** (`virtual_data_object`) goes through the same plan. The descriptor (`FILEDESCRIPTORW`) announces
the name after export and **does not set `FD_FILESIZE` because the actual byte count is unknown** — `0` would
become the definite answer "an empty file", and the drop target judges progress and free space by that total.
The form that checks in advance is not adopted (it would fire `export` once per selected item, which is no different from downloading
everything at the moment the drag starts). At the stage where the body is requested the response states its length, so
it is put into `IStream::Stat`.

### 5.3.2 Google Vids through `files.download` (#3079)

Drive lists Google Vids as `application/vnd.google-apps.vid` (measured in #3066) and answers
`files.export` for it with 403 "Google Vids does not support files.export. Use files.download".
Its plan therefore carries `ExportRoute::Download` (`domain::file_system`), decided in the same
`GOOGLE_FILE_TYPES` row as the name and the format, and `reader::open_export` takes that route:

```text
POST /files/{id}/download?mimeType=video/mp4      (empty body, Content-Length: 0)
  → Operation { name, done, response.downloadUri | error }
GET  /operations/{name}                           (until done)
GET  {downloadUri}                                → the MP4
```

- `Content-Length: 0` is set by hand: reqwest sends none for an empty body.
- The operation is polled with a backoff of 1 → 2 → 4 → 8 → 10 s (capped). An operation already
  `done` in the first answer is not polled.
- `done` absent, `null` (shown in Drive's guide for a first answer) and `false` all mean "not done".
- **Cancellation.** The wait can take minutes before a byte can be read, so
  `ExportableFileSystem::open_export` receives a `cancelled` check that is asked every 200 ms —
  **also while a request is in flight**: the idle limit of the cloud clients (#3184) ends a silent
  connection only after a minute, which a cancelled copy must not wait out, so every
  blocking call of the route — the operation requests (with the remaining time as their timeout),
  the shortcut lookup and the wait for the `downloadUri` response headers — runs on its own
  thread and the caller waits on it in 200 ms slices (PR#3189 review). **Giving up drops the
  request** (the thread's `select!` drops the future, closing the connection; for the
  `downloadUri`, `cloud_primitives::spawn_streaming_download_sized_until` does the same until the
  headers are checked, and the body then streams as usual), so cancelled or retried copies do not
  pile up threads and connections. The download thread keeps watching the give-up notice while
  it waits for the first body chunk, so giving up in the same instant the headers are handed
  over still drops the request. **Every token of the route, the first included, is fetched within
  the same budget** (`RestCloudFileSystem::open_export` hands this route an `http` without a
  token), and no Drive request is sent once the wait has stopped; a token request given up on
  cannot be dropped midway and ends by its own bounds. **One budget covers the
  whole `open_export`**: the first attempt, the shortcut lookup and the retry on the target share
  the deadline, and a request that failed by its own timeout reads as the deadline, not as a
  refused start. The copy job passes its cancellation token and
  checks it once more after `open_export` returns, before the destination is opened — an answer
  that arrived after the cancellation must not let an overwrite truncate the existing file. A drop
  target / paste target cannot cancel and passes `|| false`.
- **Deadline.** An operation not done 15 minutes after it was started fails with
  `GoogleDriveError` ("download operation not done after 900s"), which bounds the drop target's
  wait in `GetData`. **The copy job gets the same deadline although it can cancel**: the wait
  shows no byte progress, so an operation stuck on Drive's side would leave a job that looks
  alive and never ends. 15 minutes is far above the measurement below; if a real Vids hits it,
  the deadline becomes a parameter of the caller instead of being raised for the drop target too.
  A failed operation is reported with the server's `code` / `message`.
- **Every request after the first asks for a current token** (`CloudProvider::open_export`
  receives `fresh_token`). The token handed in at the start is guaranteed only down to the
  10-minute refresh margin, which the 15-minute deadline outlives.
- The poll URL takes the id after the last `operations/` of `name` (Drive documents `name` only
  as *ending in* `operations/{id}`). **Measured 2026-11-22:** `name` is a bare opaque id of 436
  URL-safe Base64 characters (`A-Za-z0-9-_=`, no `operations/` prefix), so it goes into the path
  as is.
- **Measured 2026-11-22 (a short Vids, 13,744-byte MP4):** the first answer of `files.download`
  was already `done` in all 4 copies (0 polls, 0.7–1.0 s), and the `downloadUri` was on a Google
  host (the token was sent). The polling and cancelling of a long render were therefore exercised
  only by the tests.
- **The bearer token goes to the `downloadUri` only on Google's hosts over HTTPS**
  (`googleapis.com`, `*.googleusercontent.com`, `*.google.com`) or the API's own origin — the URI
  is read from a response body.
- **A shortcut is retried only when the first request failed.** A cancellation or a failed /
  overdue operation is the answer for the item; retrying on a target would start the wait again.
- The total is the `Content-Length` of the `downloadUri` response, as for `export`.

`application/vnd.google-apps.video` ("Google Drive video" in Drive's MIME type guide) is **not**
Google Vids, which #1874 assumed. No file of that type was ever seen and its MP4 export was never
shown to work, so it is not in the table (#3079): such an item is an ordinary file and stops at the
diagnosis of #1868.

### 5.4 Upload (`open_write`)

`GoogleDriveWriter` switches strategy by size (the constants are in `upload_config.rs`):

| Size | Strategy | API |
| --- | --- | --- |
| ≤ 4 MiB (`SIMPLE_UPLOAD_LIMIT`) | **Simple media** | `PATCH /upload/.../files/{id}?uploadType=media` |
| > 4 MiB / unknown | **Resumable** | `uploadType=resumable` → `PUT {session_url}` |

- Resumable obtains the session URL (the `Location` header) and then PUTs chunks (`SESSION_CHUNK_SIZE = 1.25 MiB`) in order with `Content-Range`
- Intermediate chunks give `308 Resume Incomplete`, and the final chunk gives `200/201`
- On a chunk failure it tries at most `MAX_CHUNK_ATTEMPTS = 3` times (the first attempt + 2 retries). Chunk sending is orchestrated uniformly by `ChunkUploader`
- `write()` applies backpressure by waiting for the ACK, and is rate-limited by the actual upload speed

### 5.5 Copy (`copy_items`)

```text
POST /files/{id}/copy
{ "parents": ["{dest_parent_id}"], "name": "{new_name}", "modifiedTime": "{RFC 3339}" }
```

**A file** is processed on the server side and completes in a single request. `modifiedTime` is the source's modification time
(#1835. If it is not put in, Drive puts in the copy time).

#### 5.5.1 A folder is copied hierarchy-preserving (#1844)

**`files.copy` does not accept a folder.** Measured 2026-08-23 (a real account):

```text
POST /files/{folderId}/copy
→ 403 {"error":{"code":403,"errors":[{"reason":"cannotCopyFile"}],
       "message":"This file cannot be copied by the user."}}
```

So `CloudProvider::copies_folders()` is made `false`, and the shared layer
(`RestCloudFileSystem::copy_tree`) is made to do **creating a container + copying the items underneath one at a time**. Box
(`/folders/{id}/copy`) and Dropbox (`files/copy_v2`) accept it, so this is specific to Google Drive.

```text
1. POST /files                                   # create the container (`{name, mimeType: folder, parents}`)
2. GET  /files?q='{srcId}' in parents …          # list what is underneath
3. underneath is a file   → POST /files/{id}/copy       # put in the modifiedTime the listing returned
   underneath is a folder → back to 1. (recursion)
```

- The bytes stay on the server side, so it is faster than falling to the streaming route (`cross_fs_copy_items`).
- `modifiedTime` is **not put** in the creation of the container. The modification time of a folder is the job of #1486's
  `preserve_dir_timestamps`, and restoring it here without looking at the setting would create a route that restores even when the setting is OFF.
  Instead, **`(the real id of the container created, the source's modification time)` is recorded and returned to the job layer** (#1854). If the setting is
  enabled, the job layer writes them back with `PATCH /files/{id}` from the deepest after it has finished writing what is underneath. The order is such that the write-back takes effect after the
  cleanup of an overwrite (the rename from the temporary name) has advanced the modification time.
- The timestamps of the files underneath **use the values the listing returned as is**, so round trips do not increase.
- **`duplicate_item` (duplicate) goes through the same route.** A folder is passed to `copy_one` in
  three cases: "copy", "the temporary name of an overwrite" and "duplicate", which look like two when counted by verb.
- **It finishes even when copying into itself.** The containers created by this operation are recorded and excluded from the listing — if they were not excluded,
  the duplicate just created would appear at the moment what is underneath is listed, and folders would keep increasing endlessly. A flat-id system
  cannot hold a containment relation of paths, so the form that rejects at the entry point (S3) cannot be taken.
- Even on a mid-way failure it does not roll back (the containers created and what could be carried remain). **This FS's permanent deletion (`delete_one`) does not go through the
  trash**, so a deletion meant as cleanup would be an irrecoverable loss.
- **Move is unrelated.** The PATCH that swaps the parent (5.6) also works on folders.

### 5.6 Move (`move_items`)

Google Drive manages parents with the `parents` array, so a move is expressed as swapping the parent:

```text
1. GET /files/{id}?fields=parents       # get the current parents
2. PATCH /files/{id}?addParents={new_parent}&removeParents={current_parents}
```

When moving to another name for "keep both", `{"name": "...", "modifiedTime": "..."}` is put in the body of 2., finishing in one round trip.
A PATCH carrying a name advances the modification time to the current time (measured 2026-08-23. It is preserved if only the parent is swapped), so
the source's modification time is put in the `modifiedTime` of the same body to preserve it (#1835).

### 5.6.1 Conflict resolution for copy/move within the same account (#1153)

This route does not pass through the shared layer's `cross_fs_copy_items` (= the place that asks about conflicts), because `supports_native_transfer()` is `true`. The detection of a same name at the destination and the application of `ConflictResolver` are done on the FS side.

- **Detection**: `GET /files?q='{parent}' in parents and name = '{name}' and trashed = false&pageSize=1`.
  Google Drive **allows same names within the same folder**, so without detection a conflict is not even an error, and
  two same-name items are silently created.
- **Overwrite**: `files/copy` has no replace-equivalent specification, so it is done in four steps: **(1) transfer under a temporary name → (2) confirm by a name
  search that it was placed → (3) `DELETE /files/{id}` the existing id → (4) rename to the target name with `PATCH`**.
  **Deletion happens only after the transfer succeeds** — **this deletion (`delete_one`) is a permanent deletion that does not go through the trash** (`deletes_permanently` = `true`,
  #862. It does not go through the trash-sending of a normal delete [#2712]), so deleting first would turn a failed transfer into an irrecoverable loss.
- **Overwrite with a folder on either side**: nothing is sent for that item, both items stay, it is listed with the reason, and the
  transfer goes on (#3423). Deleting the existing item would lose a file that merely has the folder's name, or a folder together with
  its contents.
- **Keep both**: `resolve_duplicate_name` (`foo.txt` → `foo~1.txt`). A free name is determined by listing the destination folder.

See [Steps to add a cloud storage provider](../../development/cloud_storage_providers.md#conflict-resolution-for-copymove-within-the-same-account) for details.

### 5.7 Progress monitoring

Copy/move are processed on the server side, so progress is reported **per item** (`processed_items / total_items`) only,
and not per byte. `processed_items` is the running total of the **items created at the destination** and
can exceed `total_items` (the top-level count) — because the hierarchy-preserving copy of a folder (5.5.1) creates multiple items inside one top-level item,
the container and what is underneath. Pinning it to "which item number this is" would leave the copy of one folder at
`processed_items == 0` to the end, and **the progress dialog would not appear until the end** (the display condition is
`processed_items > 0 || total_bytes > 0`). It is the same way of counting as the streaming route advancing for each file underneath.
The real name cannot be restored from a `gdrive://{id}` path, so the progress UI prefers
the display name passed by the caller (`names`).

### 5.8 Operations between local ↔ Google Drive

Cross-FS copy is possible through `open_read` / `open_write`. `job_manager::cross_fs_copy_items` combines the
source side's `open_read` and the destination side's `open_write` and transfers by streaming.

---

## 6. Async and thread design

To call the internal async implementation from the synchronous signatures of `FileSystem` / `WritableFileSystem`,
`block_on_async` in `infrastructure/async_utils.rs` is used:

- When a Tokio context exists: build a separate thread with `std::thread::scope` and `rt.block_on()` (to avoid deadlock)
- When none exists: create a new runtime with `new_current_thread` and run on it

---

## 7. Error handling

### 7.1 Error types

`AppError::GoogleDriveError(ErrorDetail)` — covers the general Google Drive-related errors that cannot be sorted into an individual type in the table below
(HTTP failure, network, JSON parse failure, etc.). Those that the UI handles differently, such as authentication and insufficient scope, are
dropped to dedicated variants (the table below).

| Error situation | Returned type |
| --- | --- |
| Invalid token (HTTP 401) | `AppError::Unauthorized` |
| Insufficient scope (HTTP 403 + `ACCESS_TOKEN_SCOPE_INSUFFICIENT`) | `AppError::AuthorizationScopeInsufficient` (leads to signing in again, `check_drive_response`) |
| No body bytes (HTTP 403 + `fileNotDownloadable`) | `AppError::GoogleDriveNotDownloadable` (#1868, `check_drive_response`). **It is the same 403 as the row above, so telling the two apart is not left to the reader** — as raw JSON it would read as fixable by signing in again |
| Other HTTP / network / JSON parse failure | `AppError::GoogleDriveError` |
| Attribute change | `AppError::Unsupported` |
| Cancel | `AppError::OperationCancelled` |

---

## Appendix: List of REST API endpoints

Base URL: `https://www.googleapis.com/drive/v3`

| Operation | Method | Endpoint | Main parameters |
| --- | --- | --- | --- |
| List | GET | `/files` | `q`, `fields`, `pageSize`, `pageToken`, `orderBy` |
| Get metadata | GET | `/files/{id}` | `fields` |
| Download | GET | `/files/{id}` | `alt=media` |
| Create (file/folder) | POST | `/files` | body: `{name, mimeType?, parents}` |
| Update metadata (rename/time) | PATCH | `/files/{id}` | body: `{name, modifiedTime, ...}` |
| Upload (small) | PATCH | `/upload/drive/v3/files/{id}` | `uploadType=media` |
| Start upload session | PATCH | `/upload/drive/v3/files/{id}` | `uploadType=resumable` |
| Chunk upload | PUT | `{session_url}` | `Content-Range` |
| Copy (file) | POST | `/files/{id}/copy` | body: `{parents, name?, modifiedTime?}` |
| Copy (folder) | POST + GET | `/files` + `/files?q=…` | `files.copy` gives 403 `cannotCopyFile`, so hierarchy-preserving (5.5.1) |
| Move | PATCH | `/files/{id}` | `addParents`, `removeParents` |
| Delete (permanent deletion) | DELETE | `/files/{id}` | — |
| Delete (send to / restore from the trash. #2712) | PATCH | `/files/{id}` | body: `{trashed: true}` / `{trashed: false}` |
