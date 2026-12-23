# Cloud Storage Providers — Architecture and Guide to Adding One

> Before adding a new FileSystem, first decide "which common foundation to build it on" with the **foundation selection flow** in
> [`filesystem_requirements.md`](filesystem_requirements.md). This document gives the concrete steps for building on an HTTP cloud (foundation ① REST / ② Graph).
> For connection-based protocols (③ SFTP/FTP), see the same guide and `infrastructure/connection_filesystem.rs`.

## Architecture overview

NextFiler can navigate cloud storage such as SharePoint, OneDrive, Google Drive, Dropbox, Box and pCloud
with the same operations as the local file system.

Each service is not an independent `FileSystem` implementation, but is provided as a type that plugs a **provider (a trait implementation)** into one of **two generic file system foundations**
(consolidated by the refactoring of parent #689). Both foundations are built on a lower layer of **common primitives**.

```text
                    ┌─────────────────────────────────────────────┐
                    │  Common primitives layer (#752)              │
                    │  cloud_primitives / chunk_uploader /         │
                    │  graph_api_utils                             │
                    └───────────────┬─────────────────────────────┘
             ┌──────────────────────┴───────────────────────┐
             ▼                                               ▼
┌──────────────────────────────┐          ┌──────────────────────────────┐
│  Simple REST cluster          │          │  Graph twin cluster           │
│  RestCloudFileSystem<P>       │          │  GraphFileSystem<P>           │
│  + trait CloudProvider        │          │  + trait GraphProvider        │
│                               │          │                               │
│  P = DropboxProvider          │          │  P = OneDriveProvider         │
│    / BoxProvider              │          │    / SharePointProvider       │
│    / GoogleDriveProvider      │          │                               │
└──────────────────────────────┘          └──────────────────────────────┘
```

- **Simple REST cluster** (Dropbox / Box / Google Drive / pCloud): delete/copy/move is a "count-based sequential loop with one request per item", and even the
  loop that collects all pages and the construction of count-based progress are the same. The common body is consolidated into
  `RestCloudFileSystem<P>`, and only the provider-specific points are split out into the `CloudProvider` trait.
- **Graph twin cluster** (OneDrive / SharePoint): both are "near twins" that use the Microsoft Graph API
  (`graph.microsoft.com`), and share URLs of the form `root:/{path}`, asynchronous copy via 202 Accepted →
  monitor URL polling, and progress that substitutes a percentage. The common body is consolidated into
  `GraphFileSystem<P>`, and the differences are split out into the `GraphProvider` trait.

Both use **static dispatch** (a generic `P`) and are finally type-erased into `Arc<dyn FileSystem>`,
so the wiring (`make_fs` in `scheme_provider`) does not depend on the kind of provider and is unchanged.

### Layer structure

```text
Domain
  FileSystem (trait)                  src/domain/file_system.rs
  WritableFileSystem (trait)          (copy/move/delete/create/open_write)
  VirtualPath (enum)                  src/domain/virtual_path.rs
  AppConfig (struct)                  src/domain/config.rs
  AuthConfig / ServiceType            src/domain/auth.rs

Infrastructure (common primitives layer #752)
  cloud_primitives.rs                 CloudStreamingReader / spawn_streaming_download /
                                      check_rest_response / display_name_at
  chunk_uploader.rs                   ChunkUploader + trait ChunkUploadStrategy
                                        (3 strategies: Graph / GoogleDrive / Box)
  graph_api_utils.rs                  Graph twin only: check_graph_response /
                                        build_graph_url / DTOs such as GraphItem

Infrastructure (simple REST cluster)
  rest_cloud_filesystem.rs            RestCloudFileSystem<P> + trait CloudProvider + CloudHttp
  dropbox_filesystem.rs               type DropboxFileSystem = RestCloudFileSystem<DropboxProvider>
    └── dropbox_filesystem/           provider.rs / models.rs / reader.rs / writer.rs
  box_filesystem.rs                   type BoxFileSystem = RestCloudFileSystem<BoxProvider>
    └── box_filesystem/               provider.rs / models.rs / reader.rs / writer.rs
  google_drive_filesystem.rs          type GoogleDriveFileSystem = RestCloudFileSystem<GoogleDriveProvider>
    └── google_drive_filesystem/      provider.rs / models.rs / reader.rs / writer.rs
  pcloud_filesystem.rs                type PCloudFileSystem = RestCloudFileSystem<PCloudProvider>
    └── pcloud_filesystem/            provider.rs / models.rs / reader.rs / writer.rs / tests.rs

Infrastructure (Graph twin cluster)
  graph_filesystem.rs                 GraphFileSystem<P> + trait GraphProvider
    └── graph_filesystem/             download.rs / upload.rs / writer.rs (common)
  onedrive_filesystem.rs              type OneDriveFileSystem = GraphFileSystem<OneDriveProvider>
                                        (the OneDriveProvider implementation is in this file)
  sharepoint_filesystem.rs            type SharePointFileSystem = GraphFileSystem<SharePointProvider>
    └── sharepoint_filesystem/        sharing.rs / models.rs (the SharePointProvider implementation is in the main file)

Infrastructure (pseudo roots / sections)
  section_root_filesystem.rs          SectionRootFileSystem — the pseudo FS body for section headings (common.
                                      make_fs in scheme_registry.rs creates it by injecting each section's child supplier function)
  cloud_root_filesystem.rs            The CLOUD_ROOT_PATH constant (the cloud:// heading. The descriptors are consolidated in scheme_registry #777)
  drives_root_filesystem.rs           The "Drives" section (DRIVES_ROOT_PATH and build_drives_children)
  pinned_root_filesystem.rs           The "Pinned" section (PINNED_ROOT_PATH and build_pinned_children)
  wsl_root_filesystem.rs              The "WSL" section (wsl://. Enumeration of the Lxss registry #658.
                                      WSL_ROOT_PATH and build_wsl_children)
  home_root_filesystem.rs             The "Home" section (home://. HOME_ROOT_PATH and build_home_children #681)
  tag_aggregate_filesystem.rs         The "Tags" section (tag://. TAG_ROOT_PATH and build_tag_children), and
                                      the pseudo FS for the cross-location tag aggregation tag://{id} (#1318)
  synced_folders_filesystem.rs        The "Synced Folders" section (sync://. SYNCED_ROOT_PATH and
                                      build_synced_children #1508. Not an API connection: the local
                                      folders of sync clients, specs/filesystem/synced_folders.md)
  onedrive_root_filesystem.rs         The OneDrive top (a synthetic view of Personal/Business #608)
  sharepoint_root_filesystem.rs       The SharePoint top / sites (synthetic view #609)
  shell_filesystem.rs                 The shell namespace (This PC / Recycle Bin, etc.)

Application
  navigator/filesystem_router.rs      FileSystemRouter — delegates to the SchemeProvider registry (#691)
  navigator/scheme_provider.rs        SchemeProvider trait + build_scheme_providers + CloudSchemeProvider
  navigator/scheme_registry.rs        scheme_descriptors() = the unified single source for section headings + cloud services (#777; absorbs the former SectionSpec #664 / CloudServiceSpec #656. SectionSpec/CloudServiceSpec survive as projection views)
  auth_services.rs                    AuthServices — the ServiceType → Arc<AuthService> registry (#688)
  auth_service.rs                     AuthService — token acquisition and refresh

Presentation
  windows/main_window_initializer.rs  build_tree_roots — only the cloud children come from cloud_services(), and the section headings are
                                      assembled individually from the `*_ROOT_PATH` constants (section_specs() is not used)
  windows/window_state/tree_controller.rs  Dynamically fetches subfolders when a node is expanded
  components/cloud_status_icons.rs    The connection-state icons in the status bar
  command_handler/network.rs          The sign-in / sign-out commands
  command_handler/auth_orchestrator.rs  AuthenticationOrchestrator::run_login (ServiceType-driven #687)
```

### Data flow

When a cloud service folder is opened in the tree view:

1. Node selection → `treeview_notify_handler.rs` receives `ILVN_TREE_SELECTION_CHANGED` (#480 G-3; the counterpart of the native
   `TVN_SELCHANGEDW`) and gets the `VirtualPath` from `item_map` (for a cloud that is not signed in, the flow goes to
   the sign-in confirmation here).
2. `NavigationController::navigate_to_path()` (`window_state/navigation_controller.rs`) goes as far as resolving the FS with
   `Navigator::prepare_set_path()`, and submits the enumeration asynchronously to the Concurrent lane.
3. Inside `prepare_set_path`, `FileSystemRouter::resolve()` evaluates the registered `SchemeProvider`s by **first match**
   and entrusts the creation of the `FileSystem` to the corresponding provider (for a cloud, `CloudSchemeProvider` creates it lazily only when it is authenticated and
   not yet created).
4. The enumeration job on the Concurrent lane gets the file list with `FileSystem::list_directory()` and, when done, displays it in the
   pane.
5. The address bar converts it to a human-readable form with `VirtualPath::address_bar_path()` and displays it.

---

## Common primitives layer (#752)

The minimal primitives that both clusters are built on. **Only this layer is common**; the two clusters are otherwise separate things.

### `src/infrastructure/cloud_primitives.rs`

| Element | Role |
|------|------|
| `CloudStreamingReader` | A `Read` implementation that synchronously reads the bytes supplied by a background thread. It receives from an `mpsc::Receiver` and blocks in `read()`, so the caller (`cross_fs_copy_items`, etc.) feels the real network latency and can report accurate progress. |
| `spawn_streaming_download<C, Fut, E>` | Runs a download on a dedicated thread + its own single-threaded Tokio runtime and returns `Result<Box<dyn Read + Send>, AppError>`. Each FS plugs in the response validation with the `check` closure. **The actual body of `open_read` for both clusters.** **It waits until the response headers have been checked before returning** (#1864) — if left lazy, even an unreadable item makes `open_read` look successful, and `cross_fs_copy_items` fails after it has finished `open_write`, **leaving a 0-byte container at the destination**. **But the paired condition is that the job side places `create_file` after `open_read`** (#1878); only when both hold is no container left — the destination of the flat-id systems (Box / Google Drive) needs the real id for `open_write`, so if the order is reversed the container already exists no matter how early the FS fails. The `check` error type is `E: Into<AppError>`; those that build an `io::Error` (S3 / WebDAV / Graph / Seafile) drop into `AppError::Io`, and those that return an `AppError` (the three simple REST ones) keep the kind. |
| `spawn_streaming_download_sized<C, Fut, E>` | A version of `spawn_streaming_download` that returns together with **the body length the response claimed** (`Content-Length`) (#1874). It is used when the listing metadata does not represent the amount of the body (the export of Google Drive native formats), to take the progress denominator and the upload size hint from the actual byte count. With chunked transfer and no header it is `None` (it does not guess and conveys "total unknown"). |
| `relative_location` | Turns the location returned by a server-side search into a display path relative to the origin (#1301 / #1303). It matches segment by segment, and leaves the matching to `NameEquivalence`. A location outside the origin is returned as is without being cut. For details, see the section on the "Location" column in [search_backends.md](search_backends.md). |
| `check_rest_response<F, Fut>` | HTTP response validation **only for the three simple REST ones**. A success is returned as is, 401 becomes `AppError::Unauthorized`, and anything else is formatted into a provider-specific message by the `on_error` closure. |
| `display_name_at` | The display name in the progress dialog. `names[i]` if present, otherwise `fallback` (normally item_id). Used by the flat-id systems Box / Google Drive (#467). |

> Response validation on the Graph side is a separate function, `graph_api_utils::check_graph_response`. It is not in the primitives layer.

### `src/infrastructure/chunk_uploader.rs`

A generic foundation that handles the orchestration of large uploads independently of the provider.

- `trait ChunkUploadStrategy` (`pub(crate)`) — sends one provider-specific chunk.
  `upload_chunk(chunk, offset, is_last, total_size)` and `finalize()` (default no-op; only Box implements it, for commit).
- `struct UploadChunk` (`pub(crate)`) — the channel's element type `{ data, is_last }`. **The end is carried in the same
  message as the data** (it is not inferred from the channel closing; #1553). The writer cuts out a chunk only at `> chunk size` (strictly greater),
  holds back the last chunk, and sends it with `is_last = true` on `flush()`.
- `struct ChunkUploader<S>` — handles channel management, cancellation, the progress callback and ACK backpressure, and
  delegates the HTTP sending to `S`. `is_last` is passed to `S` as the message's value as is.
- Three strategy implementations:
  - `GraphApiChunkStrategy` — used by the Graph twin (`graph_filesystem/upload.rs`).
  - `GoogleDriveChunkStrategy` — Google Drive (`google_drive_filesystem/writer.rs`). Treats 308 Resume Incomplete as a success.
  - `BoxChunkStrategy` — Box (`box_filesystem/writer.rs`). `Digest: sha=…` for each part, and the overall SHA-1 is committed in `finalize`.

> Dropbox is not chunk-based (`dropbox_filesystem/writer.rs` has its own implementation).

### `src/infrastructure/graph_api_utils.rs`

URL assembly and DTO consolidation **only for the Graph twin**.

- DTOs: `GraphResponse<T>` (`value` + `@odata.nextLink`) / `GraphItem` / `GraphMonitorResponse`
- `encode_item_path_for_api` — URL-encodes path segments individually
- `check_graph_response` — Graph-specific response validation
- `build_graph_url` — builds the result URL from `url_prefix` + `item_path`

---

## Simple REST cluster (Dropbox / Box / Google Drive)

### The generic body — `RestCloudFileSystem<P>`

`src/infrastructure/rest_cloud_filesystem.rs`. It implements `FileSystem` / `WritableFileSystem` and handles the common body
(the all-pages collection loop `list_all`, the count-based cancel/progress loops `delete_all` / `copy_all` /
`move_all`, and the trait bridge) in one place. The base fields are `provider` / `auth_service` / `client` /
`base_url` / `sharing_url_cache` (the mapping of sharing link URL → resolved canonical path; #1806. The enumeration fills it, and `resolve_canonical_path`, called from the UI thread, reads it without a round trip. It has the same role as `GraphFileSystem::sharing_url_cache`).

- `CloudHttp<'a>` — the HTTP context for one operation (`client` / `base_url` / `token`). The token is obtained only once per operation
  and reused across the per-item loops of delete/copy/move.
- `sort_folders_first` — the common sort of folders first + by name (used from the provider's `finalize_listing`).

### `trait CloudProvider`

The minimal interface for provider-specific points. A provider only needs to implement the unit operations of "one page / one item" and a few policies.

| Category | Method | Notes |
|------|---------|------|
| Creation and configuration | `create()` / `base_url()` | Creating the provider instance and the API base URL |
| Data side | `list_page(http, parent, cursor)` | Fetches one page + returns the next cursor (absorbs the differences among cursor+has_more / offset+total / pageToken) |
| (One page / one item) | `get_metadata` / `create_dir` / `create_file` / `rename` / `delete_one` / `copy_one` / `move_one` / `update_modified_time` | Single operations. `create_dir` / `create_file` return the real path / real id. **Both take `(parent, name)` separately** (#1855) — flat-id systems must put the parent id and the name into the body as they are. If you split a concatenated spelling back apart, the parent id breaks on the `/` `\` that Google Drive allows in names. The `new_name` of `copy_one` / `move_one` is `Some` only when giving a different name for "keep both" (#801). The `modified` of `copy_one` / `move_one` / `rename` is the modification time sent in the request that carries a name (#1835 / #1845; below). Only `update_modified_time` defaults to `Err(Unsupported)`, and **whether to implement it is paired with the declaration of `timestamp_change_support()`** (#1846. The same convention that #1828 adopted for `ConnectionProvider`. The criterion is not "does the API have an entry point for writing" but "does the value this FS reads as the modification time move") |
| Conflict detection | `find_existing(http, dir, name)` | The item with the same name directly under `dir` (#1153). **The key point is that it can be called from an async context**: the synchronous `resolve_existing` cannot be called from inside copy/move, because its implementation uses `block_on_async` (nesting hangs). A provider that has both makes `resolve_existing` a wrapper of this method |
| I/O bridge | `open_read` / `open_write` | Bridges to the provider's thin reader/writer (reusing `spawn_streaming_download`) |
| Required policy | `item_name` / `duplicate_parent` | **Required methods with no default implementation** (`rest_cloud_filesystem.rs`; Dropbox, a hierarchical-path system, also implements them itself). `item_name` is the progress display name and also the key of conflict detection passed to `find_existing`. `duplicate_parent` is the destination folder of a duplicate (`src.parent()` for hierarchical paths, `dest_dir` for flat ids) |
| Policy hooks (with defaults) | `finalize_listing` / `requires_create_before_write` / `copies_folders` / `set_attributes` / `resolve_existing` / `resolve_virtual_path` | The defaults are those of the Dropbox family (= the behavior of hierarchical paths). Flat-id systems override them. `copies_folders` is whether `copy_one` accepts a folder, and if false the common layer replaces it with a hierarchy reproduction (#1844; below) |
| Identity and conflicts | `name_equivalence()` / `is_same_item(a, b)` | `name_equivalence` defaults to `IgnoreCase` (Box `IgnoreCaseAndAccents`, Google Drive `Exact`; see "Identity of names" below). `is_same_item` (#1153) defaults to path equality, and is used in a "transfer to the same folder" to judge whether the same-named item found at the destination is not the transfer source itself. Flat-id systems that mix scheme-prefixed and bare ids (Box / Google Drive) override it |
| Nature of deletion | `deletes_permanently()` / `trashes_restorably()` / `trash_one` / `untrash_one` / `remove_empty_dir` | `deletes_permanently` (#862) defaults to `false`, and only Google Drive returns `true` (it reaches the UI as is as `WritableFileSystem::supports_permanent_delete`). `trashes_restorably` (#2712 / #2713) defaults to `false`, and Google Drive, Box and Dropbox return `true` (for the Graph family, it is `GraphProvider::trashes_restorably`, covering OneDrive Personal and Business and SharePoint. How to restore splits by `GraphProvider::restores_via_site_recycle_bin`; Business OneDrive and SharePoint, where it returns true, get 400 `notSupported` from `items/{id}/restore`, so they restore via the site's recycleBin (Graph **beta**). Items in the recycleBin do not have a driveItem id, so the id is taken from the difference between the listings before and after the deletion and added to the key. If it cannot be taken, there is no key = that deletion cannot be restored with `Z`. #2750). If true, `delete_items` (normal deletion) calls `trash_one` instead of `delete_one`. `trash_one` is `Result<Option<PathBuf>>`, where `Some(key)` means "sent to the trash; it can be restored with this key" and `None` means "sent, but there is no key to restore it" (a Dropbox folder for which a record cannot be taken). The key is opaque per provider (Google Drive / Box use the input path; Dropbox uses `id:...` for a file, and for a folder `dbxtree:{JSON}` of the contents recorded before deletion with `list_folder {recursive}`; #2751), and **if even one is `None`, the whole deletion becomes a record that cannot be undone** (recording only part would silently drop the items that cannot be restored from the history). Restoring is done with `WritableFileSystem::supports_trash_restore` / `restore_trashed(items: &[TrashedItem], ..)` (= `untrash_one(http, src, trash)`; `src` is the original path before deletion, for the pre-check of conflicts, `trash` is the key `trash_one` returned; the results are returned by key). **For an API that overwrites or renames on its own (Dropbox silently overwrites), `untrash_one` first checks the original path, and if another item is there it returns `AlreadyExists` without calling.** `trash_one` / `untrash_one` are implemented paired with the declaration (the default is `Err(Unsupported)`). Permanent deletion (`delete_items_permanently`) and the `delete_one` for overwrite and export cleanup remain permanent deletion regardless of the declaration. `remove_empty_dir` (#2029) defaults to "not provided", and only Box implements it (`DELETE /folders/{id}` without `recursive=true`) |
| Exclusive creation | `supports_exclusive_create()` | Defaults to `false`. `true` only when it can be guaranteed that `create_file` does not change an existing entity (#2627). All three providers are `true` (Dropbox gets 409 `path/conflict` with `strict_conflict: true`, Box gets 409 `item_name_in_use`, and Google Drive creates a separate entity with a different id even for the same name). Measured in #2627 |
| Search (#1301) | `supports_search(base, query)` / `search_page(http, base, query, cursor)` | Defaults to `false` / an unimplemented error. A provider that returns true takes on server-side search via `as_searchable()` of `RestCloudFileSystem`. For details, see [search_backends.md](search_backends.md) |
| Export (#1874) | `export_plan(name, subkind)` / `open_export` | Defaults to no conversion (`None`) / `Err`. **Implement them as a pair.** Only Google Drive implements them (convert native formats and take them out) |
| Declaration of modification time | `timestamp_change_support()` / `server_side_ops_preserve_modified_time()` | Defaults to `None` / `false`. Paired with the implementation of `update_modified_time` (see the modification time section of "Conflict resolution for copy/move within the same account" below) |
| External open | `browser_url(fs, path)` | The URL handed to the browser on execution (Enter / double-click) (#858). The default is "nowhere to open". All three providers implement it, but they have no direct link for desktop Office, so execution always falls to the browser route |
| Sharing links | `is_sharing_url(url)` / `resolve_sharing_url(http, url)` | The default is "no concept of a sharing link" (#1806). For a provider that returns true (Dropbox), the entry point of enumeration (`list_all_on`) **replaces it with an enumeration of the canonical path**, and records the mapping in `sharing_url_cache` so that `resolve_canonical_path` can return it without a round trip. **Use the same single spelling check as the domain side (`VirtualPath::is_dropbox_sharing_url`)** — if you keep a separate one, you get a mismatch in which the FS sends to sharing-link resolution a URL that the domain reads as a "normal item" |

### Provider-specific points of the three

| provider | Path representation | Specific points |
|----------|---------|--------|
| `DropboxProvider` | Hierarchical path (`https://www.dropbox.com/home/…` → converted to an API path) | `list_page` uses cursor+has_more. `finalize_listing` uses `sort_folders_first`. `duplicate_parent` is `src.parent()`. Holds an additional base URL for the content API. Resolves a sharing link (`/scl/fo/…`, etc.) to its own canonical path with `resolve_sharing_url` (#1806. Two round trips, `sharing/get_shared_link_metadata` → `files/get_metadata`. No `path_lower` = someone else's link gives `SharingLinkNotInAccount`. Requires the `sharing.read` scope). `supports_search` descends from a sharing link base. |
| `BoxProvider` | Flat id (`box://{id}`, root `"0"`) | A single id cannot tell file from folder → 404 fallback between `/folders` ↔ `/files`. `requires_create_before_write` = `true`. Overrides `resolve_existing` (the real id from enumerating children) and `resolve_virtual_path` (the ancestor chain via `path_collection`, one round trip regardless of depth). Paging is offset+total_count. |
| `PCloudProvider` | Flat id (`pcloud://d{folderid}` / `pcloud://f{fileid}`, root `d0`. **The id includes the kind prefix**, so `d`/`f` tells file from folder) | Errors are **always HTTP 200**, with the `result` in the body deciding success (`api_call` / `api_request` is the only entry point, and 2094/1000/2095 → `Unauthorized`, 2009/2005 → `PathNotFound`, 2004 → `AlreadyExists`, others → `PCloudError`). **The region (`api` / `eapi`) is not held in the token**; if unresolved, the candidates are tried in order with real requests, moving to the next on 2094, and after resolution it is cached per token and only that host is used from then on. `list_page` has no paging (the cursor is always `None`). `requires_create_before_write` = `true`, `supports_exclusive_create` = `true` (it escapes to another name with `renameifexists=1`, and if it became another name it cleans up and refuses), `copies_folders` = `false` (`copyfolder` ignores `toname` and mixes the contents). Rename, move and copy always use `noover=1` (without it they silently overwrite). `timestamp_change_support` = `ModifiedOnly` (`copyfile` onto itself + `mtime`). For details, see the [pCloud specification](../specs/filesystem/pcloud.md). |
| `GoogleDriveProvider` | Flat id (`gdrive://{id}`, root `"root"`) | Can be told apart by `mimeType == FOLDER_MIME` → a single `/files/{id}` is enough to fetch. Paging is nextPageToken. Move uses the multiple-parents model (`addParents`/`removeParents` PATCH). `copies_folders` = `false` (`files.copy` rejects a folder with 403 `cannotCopyFile`, #1844). `size` is a JSON string. Native formats (`application/vnd.google-apps.*`) have no body bytes and `?alt=media` gives 403 `fileNotDownloadable` → `check_drive_response` drops it into `AppError::GoogleDriveNotDownloadable` (#1868. **No round trip to check the kind is needed** — unlike Box's `web_link`, the server states the reason. However, only when it fails, one `fields=name` is fired to attach the item name; PR#1876 review P2). The kinds that can be exported (document / spreadsheet / presentation / drawing / script / video) can be converted and taken out with `open_export` (`GET /files/{id}/export?mimeType=…`) (#1874. **Only copy and drag-and-drop / paste to outside go through it**; hash verification, splitting and duplicate scanning remain the diagnostics of `open_read`). The format to export can be chosen per kind in the settings, and the choice reaches two routes at once with the FS holding an `ExportFormatCell` (#1885). `resolve_virtual_path` makes as many round trips as there are levels, because `parents` returns only the immediate parent id, and remembers the ancestors for 60 seconds. |

#### Completing the ancestor chain (`resolve_virtual_path`, #1778)

For a single-segment path (a direct entry in the address bar, or the tag assignment key `gdrive://{id}`), it fills in **the ancestors up to the root**
with the API, so that `go_up()` and the "Location" column of tag aggregation (`docs/dev/specs/ui/tags.md`) work. The two
flat-id providers override it. There are three contracts:

- **Either everything up to the root is present, or the input is returned as is.** A partial chain is not returned — an absolute location that starts
  midway becomes self-consistent, and the matching on the receiving side cannot notice it. Failure and the limit (64 levels for GD) both fall to passing through.
  **Do not read "ancestors came back" as "everything up to the root is present"** (#1821) — Box's structural pseudo roots are not only
  `0`: **the trash is id `1`**, and a `path_collection` headed by it comes back in the same shape
  (`GET /{folders|files}/{id}/trash`). The decision is made on exactly that head.
- **The root's display name is normalized to the application's spelling** (`Box` / `Google Drive`). What Box returns in `path_collection` is
  `All Files`, and putting it in as is would make the spelling differ from the tree and the address field. **Pseudo roots other than the root have
  nothing to align with**, so for display-only heads (the absolute location of search results, `RelativeLocation::root`) the name Box returned is shown
  as is — as long as there is no UI that shows the trash yet, deciding the spelling here would be deciding in advance the wording of a feature that does not exist (#1821).
- **Keep the requested fields separate from the listing's.** Adding the material for ancestors (Box's `path_collection`) to the listing's fields
  would bloat the response of a 1000-item page as a whole.

### Conflict resolution for copy/move within the same account

The default of `WritableFileSystem::supports_native_transfer()` is `true`, and `RestCloudFileSystem` does not
override it. Therefore copy/move **within the same account** rides on server-side transfer (`copy_items` /
`move_items`) and does not go through the common layer's `cross_fs_copy_items` (= the place that asks about conflicts). Detecting the same name at the destination and reflecting the
`ConflictResolver` become the responsibility of `RestCloudFileSystem::prepare_transfer` (the same division of responsibility as
`GraphFileSystem` / `WebDavFileSystem`; #1153).

| User's choice | Actual behavior |
|---------------|-----------|
| Overwrite | **① transfer under a temporary name (`foo.txt.nextfiler-replacing`) → ② confirm it was placed → ③ `delete_one` the existing one → ④ `rename` to the intended name (carrying the source's modification time in the same request; #1835 / #1845)** — four steps. It is a detour because none of the three providers has a specification equivalent to Graph's `@microsoft.graph.conflictBehavior=replace`, but **the existing one must be deleted only after the transfer has succeeded** (below). Deletion goes to the trash for Dropbox / Box (restorable), and for Google Drive it is the permanent deletion by `delete_one` (#862; it does not go through the trash move of normal deletion [#2712]) |
| Overwrite (a folder on either side) | Nothing is sent for that item: both stay, it is listed with the reason (`ConflictResolver::refuse_overwrite`), and the transfer goes on (#3423). The steps above would delete a file that merely has the folder's name, or an existing folder together with its contents, while Explorer and the cross-FS copy merge folders. If the source's kind cannot be read, the transfer stops |
| Skip | Skip that item (not a single request is sent) |
| Keep both | The name decided with `application::unique_name::resolve_duplicate_name` (`foo.txt` → `foo~1.txt`) is put into the `new_name` of `copy_one` / `move_one`. Whether a name is free is decided by enumerating the destination folder just once, and identity follows `provider.name_equivalence()` (`keep_both_name` / `replacement_name` / `taken_names` in `rest_cloud_filesystem.rs`. Dropbox is `IgnoreCase`, Box is `IgnoreCaseAndAccents`, Google Drive is `Exact`) |
| Cancel | `AppError::OperationCancelled` |

**The order of deleting the existing one in an overwrite** is fixed as "after the transfer has succeeded". If it were deleted first, when the transfer fails because of expired authentication, a communication
failure or quota, only the existing one would be lost — approving an overwrite is not approving "it's fine to lose it if the transfer fails". In particular, Google Drive's `delete_one` is a permanent deletion that does not go through the trash, so it cannot be taken back. With this order, the entity remains
whichever step fails (if the deletion fails there are two, old and new; if the rename fails, the new entity
stays under the temporary name). The reason the entity is looked up again from the temporary name is that `copy_one` / `move_one` do not return the path / id of the product, and for flat
id systems it cannot be composed either.

**A server-side copy creates a new object**, so unless specified, the destination's modification time becomes the time of the copy (#1835). A copy within the same account
is a native transfer that does not go through streaming, and the write-back of #1827 (`transfer_timestamps`) does not run — unless we carry it here, the time is lost. The common layer (`copy_all` /
`duplicate_item`) passes the source's modification time to the `modified` of `copy_one`, and **a provider whose `timestamp_change_support()` is
other than `None` reflects it**. Declaring with `update_modified_time` that "it can be changed" while only copy silently becomes the transfer time
is a state in which the declaration and the behavior are split (the same shape as #1828).

- Pull it **only when the time needs to be carried over again**. The decision is gathered into the single `needs_source_modified()`, and
  all the arms that gather the value (the round trip of `declared_metadata`, `declared_modified` that carries a value already at hand, and
  the `copy_source` of copy) go through it. Inside, it looks at two declarations —
  `timestamp_change_support()` and `server_side_ops_preserve_modified_time()` (#1847).
  **These two are on different axes**: the former is "can the time be changed explicitly", and the latter is "does a transfer or rename break the time".
  - **Do not fold it into the `accepts_timestamps()` side.** That is the declaration that the cross-FS write-back (#1827,
    the same rule as `transfer_timestamps::dest_accepts_timestamps`) looks at, and it must be `true` for Box as well
    — the time of bytes brought from local can only be written back with `update_timestamps`.
  - **The only provider that pays for the round trip is currently Google Drive.** A PATCH that carries `name` advances `modifiedTime` to the
    current time, so it has to be carried again in the same body (#1835 / #1845).
  - **Box does not pay for the round trip even though its declaration is `ModifiedOnly`** (#1847). `content_modified_at` is
    inherited automatically from the original on copy (even if a different time is put in the body, it is ignored), and it is also kept by `PUT {name}` / `PUT {parent, name}`
    (measured 2026-08-24). **It is not that passing it has no effect; there is no need to pass it.**
  - **Dropbox's declaration is `None`.** `client_modified` can be sent only at upload time, and
    there is no `update_modified_time` itself (#1846).
  - If you return `true` from `server_side_ops_preserve_modified_time()`, pair it **with `copy_one` / `move_one` /
    `rename` not carrying the time, as part of the same change**. If you leave the implementation that carries it and only set the declaration, the round trip is skipped and
    `None` is sent, so the time is lost.
- **Do not pass it for folders.** The modification time of a transferred folder is a different matter, handled by `preserve_dir_timestamps` of #1486, which is
  intentionally excluded for server-side transfer because the real id of the destination cannot be held.
- **Best effort.** If the source cannot be read or has no modification time, pass `None` and **do not fill in the current time**.
  Do not fail the transfer itself on the grounds that the material for the time is not available.
- **Move also receives `modified`.** If only the parent is reassigned, the time does not move (measured: Drive's
  `addParents` / `removeParents` keep `modifiedTime`), but **a move that accompanies `new_name` is also a rename**
  — the "keep both" alternative name and the temporary name that overwrite uses are these. Measured 2026-08-23: the moment `name` was added,
  `modifiedTime` became the current time, and adding `modifiedTime` to the same body kept it. That is why
  `move_one` has the same contract as `copy_one`, and **the round trips do not increase**. `None` is passed to a move that does not change the name,
  and the round trip to pull the source does not run either (`renamed_move_modified`).
- **`rename` has the same contract** (#1845). If a request that carries a name moves the time, that is the same whether it is a rename inside a transfer or
  the user's F2. The common layer pulls the current value before the rename and passes it to the `modified` of `rename`.
  - **It moves again in the cleanup rename of an overwrite.** An overwrite is the three steps "transfer under a temporary name → delete the existing one → rename to the intended name", so the last rename **overwrites both the time aligned by the copy and the time carried over by the move**.
    `commit_replace` passes the source's value to `rename` as is (before #1845 it was two round trips that fired `update_modified_time` after the rename).
  - **Take the value to pass before the transfer.** "Observe the entity placed right before the rename" **does not hold for a move** — a move under the temporary name has `move_one` put `name` in the same request
    = it is also a rename, so **the time is already gone by the time the carrying is done**. This was found because, in verification with a real account, only the overwrite
    move became the transfer time (a mock returns the time it wrote itself, so this mismatch cannot appear in principle). It is a separate matter from the fact that the move itself keeps the time.
  - **A user's rename (F2 / batch rename) also covers folders** (`rename_modified`). The transfer side excludes
    folders because it cannot hold the destination's real id, and a rename points at the existing entity as it is, so that
    constraint does not exist. Measured 2026-08-23: `PATCH {name}` on a folder also advanced the time, and adding `modifiedTime` kept it. **If you reuse the transfer's "folders are out of scope" as is, only this route is not fixed.**
  - The only increase in round trips is **one GET to pull the current value** (only for providers whose declaration is other than `None`). The rename
    itself remains one request — **do not make it two round trips of setting the name and then restoring the time.**

#### Copying a folder (#1844)

Some providers cannot receive a folder in `copy_one`. Google Drive's `POST /files/{id}/copy`
**rejects a folder with 403 `cannotCopyFile`** (measured 2026-08-23 with a real account). Box's
`/folders/{id}/copy` and Dropbox's `files/copy_v2` accept it, so this is specific to Google Drive.

When `CloudProvider::copies_folders()` (default `true`) is false, the common layer replaces the copy of a folder with
**creating the container (`create_dir`) + copying the contents one item at a time** (`RestCloudFileSystem::copy_tree`).
The bytes stay on the server side, so it is faster than falling to the streaming route (`cross_fs_copy_items`).

- **Because the default is `true`, not having this body is itself the declaration that it "accepts".**
- **Move is not involved.** All three accept moving a folder (for Drive, the PATCH that reassigns the parent).
  If you lump it together as "transfer" and replace both, even the route that works falls to a form with more round trips.
- **There are three routes by which a folder reaches `copy_one`** — copy, the transfer under the temporary name for an overwrite, and
  `duplicate_item` (duplicate). **Counting by verbs makes it look like two**, so the replacement is placed in the single spot, `copy_item`, that the three share.
- The modification time of the files underneath **is carried as the value the enumeration returned, as is**, so the contract of #1835 is satisfied with zero round trips.
  **It is not carried onto the container we created ourselves** — that is the job of #1486's `preserve_dir_timestamps`, and if we restored it
  here without looking at the setting, there would be exactly one route where the time comes back even with the setting OFF.
- **The container's `(real id, source modification time)` is noted and returned** (#1854). Whether to restore is decided by the job layer, which looks at the setting,
  so what the FS returns is **only the fact** (`NativeCopyOutcome::reproduced_dir_times`). It is returned to
  `copy_items_partial`, and `copy_items` is unchanged — the job layer calls only the former.
  Round trips do not increase (it uses the metadata that is pulled anyway to create the container, and the values the enumeration of the contents returned).
  **It is not used together with the pre-scan (`transfer_timestamps::collect_source_dir_times`)** — flat-id systems have
  `requires_create_before_write()` true, so they are rejected from the start by that gate.
- **Make the copy into one's own subtree terminate.** The application's convention allows dropping a copy into its own subtree
  (the self/child constraint of `domain::drop_target::evaluate_drop` is for move only). If you recurse naively,
  the duplicate we just created appears when the contents are enumerated, and **folders keep increasing without end**.
  Flat-id systems cannot hold path containment and cannot reject it at the entrance as S3 does, so **we note the containers created by this operation
  and exclude them from the enumeration** (the result is a snapshot at the start).
- Even if it fails partway, **it does not roll back**. It leaves the containers it created and what it could carry, and returns the error — a
  deletion meant as cleanup becomes an irrecoverable loss on a FS that does not go through the Recycle Bin.
- **Deliver cancellation as far as the page boundary.** Enumerating one folder is not necessarily one round trip (Drive's
  `pageSize` is 1,000), so just looking per child **does not come back until that one enumeration finishes**
  — the "Cancel" that was pressed gets no response in the progress dialog. The same rule as `collect_source_dir_times` of #1486
  passing the token down to the batch boundary for the same reason.
- Progress counts **the items created at the destination** (`total_items` stays the top-level count and can be exceeded).
  If it were fixed to "which item number it is", the copy of a single folder would stay at `processed_items == 0` until the end and
  **the progress dialog would not appear until the end** — the display condition is
  `processed_items > 0 || total_bytes > 0`, and a server-side transfer has no bytes. The way of counting is
  the same as what the streaming route (`job_manager::copy_one_item`) already adopts.

**Identity of names** (how far two names are considered the same) is decided in the single place `CloudProvider::name_equivalence()`,
and conflict detection, the free-name check of "keep both", and the free-name check of the temporary name share it. If they drift apart, one side overlooks a conflict and fails with the API's 409
without showing a confirmation. Dropbox is the default `IgnoreCase`, Box does not distinguish diacritics as well as case, so it is `IgnoreCaseAndAccents` (#1162; `Test.txt` and `tèst.txt` cannot coexist), and Google Drive
lets same-named items coexist in one folder, so it is `Exact`.

**Do not tilt the declaration too far to the coarse side.** If it is folded coarser than reality, different things are read as conflicting, and the cleanup of an overwrite
(`commit_replace`) **deletes an unrelated file**. Where an overly fine declaration ends up is the API's 409, and no entity
is lost. When in doubt, the fine side is safe.

The comparison material (`ConflictInfo`, #801) is gathered **only when `ConflictResolver::needs_conflict_info()` (`domain/job_ui.rs`) is true**.
The destination side is already in hand from detection, so what increases is only one round trip for the copy source, but gathering it even when the material is not needed
wastes that round trip per item on a multiple selection. This predicate is not "do we ask" but "is the material needed", and
the unattended mode's "keep the newer" (`KeepNewer`) compares the modification times of both sides without asking, so it gathers.

The additional cost when there is no conflict is one round trip of `find_existing`. For Dropbox it is `get_metadata` (a composed path),
for Box it is an enumeration of the children, and for Google Drive a name filter query. Note that **Google Drive allows the same name in one folder**,
so unless it is detected, a conflict does not even become an error and two items of the same name are silently created.

### Main file (type alias)

The main file of each service is centered on a **type alias + module declarations**:

```rust
// src/infrastructure/dropbox_filesystem.rs
pub type DropboxFileSystem = RestCloudFileSystem<DropboxProvider>;

// src/infrastructure/box_filesystem.rs
pub type BoxFileSystem = RestCloudFileSystem<BoxProvider>;

// src/infrastructure/google_drive_filesystem.rs
pub type GoogleDriveFileSystem = RestCloudFileSystem<GoogleDriveProvider>;
```

This keeps existing calls (`DropboxFileSystem::new(auth)`) as they are.

However, **Google Drive's production route is `google_drive_filesystem(auth, export_formats)`**
(`google_drive_filesystem.rs`), which plugs in the export-format cell (#1885) when building the FS. The bare
`GoogleDriveFileSystem::new(auth)` is for tests and is fixed to the default formats, so it must not be called from routes that want the settings reflected.
When a provider holds shared state, a construction function separate from the type alias's `new(auth)` is needed like this.

---

## Graph twin cluster (OneDrive / SharePoint)

### The generic body — `GraphFileSystem<P>`

`src/infrastructure/graph_filesystem.rs`. It implements `FileSystem` / `WritableFileSystem` and handles the generic body of
list/get/exists/create/rename/delete and **copy (202 Accepted → monitor URL polling, progress substituting a percentage)** and move. The base fields are `auth_service` / `client` / `base_url` (Graph v1.0
by default) / `sharing_url_cache` (a cache of sharing link → canonical URL, for BackSpace navigation) / `provider`.

Submodules (`graph_filesystem/`):

| File | Role |
|---------|------|
| `download.rs` | `open_read` — after resolving the context, delegates to `cloud_primitives::spawn_streaming_download`. |
| `upload.rs` | Only the substance of uploading — a single PUT (`do_simple_put`), and `create_upload_session` → `GraphApiChunkStrategy` + `ChunkUploader`. The branch that decides which to use is not here but in `open_write` of `graph_filesystem.rs` (`size_hint.is_none_or(...)`): if `size_hint` is at or below `SIMPLE_UPLOAD_LIMIT` (`upload_config.rs`, 4 MiB) it is a single PUT, and if it exceeds that or the size is unknown it is a session. |
| `writer.rs` | `GraphUploadMode` (`SimplePut` / `UploadSession`) and `GraphWriter` (`impl Write`). A session uses ACK backpressure. |

### `trait GraphProvider`

Splits out the OneDrive / SharePoint differences as minimal hooks.

| Kind | Item |
|------|------|
| Associated types and constants | `type Ctx` (the path-resolved context) / `const SERVICE_NAME` |
| Hooks | `make_error` / `should_refresh_on_unauthorized` / `is_sharing_url` / `resolve_context_impl` / `item_path` / `content_root` / `build_result_path` / `dest_parent_reference` / `list_sharing_url` / `supports_conflict_behavior` |
| Provided method | `resolve_context` | **The only entry point that is not overridden.** Every verb goes through it, and it passes through the gate that rejects segments whose name contains `/` (`reject_name_containing_a_separator`, #1794) before handing over to the hook `resolve_context_impl` that the provider implements. Calling `resolve_context_impl` directly skips the gate. It may refresh the access token, so read the token of the operation after it |
| Provided method | `resolve_context_with` | `resolve_context` for a caller that retries a 401 itself (the listing and the search). It hands over the access token its requests carry, so that the 401 of the resolution comes back as `Unauthorized` and `force_refresh` is told the refused token (#3488). It goes through the same gate and is not overridden either |
| conflictBehavior (#1102 / #1124) | `supports_conflict_behavior()` | Whether it accepts `@microsoft.graph.conflictBehavior` (`replace`) for copy / move. Default `true`. Personal OneDrive does not support it (the Graph documentation states this explicitly), and OneDrive is `true` only for Business (`onedrive_filesystem.rs`). `conflictBehavior=fail` on the content PUT (`create_file`) works even for Personal, so `create_file` always attaches it without looking at this declaration (#2627) |
| External open (#858) | `document_url(fs, path)` / `browser_url(fs, path)` — by default both are the item path itself (enough for SharePoint / OneDrive for Business). Only Personal OneDrive overrides both |

### Provider-specific points and where they are defined

The Graph twin implements providers **directly inside the main file**, and there is no file corresponding to
the simple REST side's `provider.rs` (this cluster is asymmetric).

| provider | Where defined | Specific points |
|----------|---------|--------|
| `OneDriveProvider` | `onedrive_filesystem.rs` (`impl GraphProvider` inside the main file) | The `/me/drive` root, three systems of path decomposition (Personal / Business / portal URL), `1drv.ms` sharing links, and `items/{id}` normalization. `should_refresh_on_unauthorized` = `false`. It holds the kind (Personal/Business), and `supports_conflict_behavior` is `true` only for Business. Personal overrides the external open URL and builds a direct link to `d.docs.live.net` with the CID (resolved from `GET /me/drive` and cached) (#858). |
| `SharePointProvider` | `sharepoint_filesystem.rs` (`impl GraphProvider` inside the main file) + `sharepoint_filesystem/sharing.rs` (path parsing, drive resolution, sharing links) | Requires **site → drive resolution** (additional state + asynchronous I/O) before every operation, absorbed in `resolve_context`. Holds `drive_id_cache` as **state inside the provider**. The `/drives/{drive_id}` root, `{driveId, id}` in parentReference, and a ban on copy/move across drives. `should_refresh_on_unauthorized` = `true`. |

The type aliases are the same as for simple REST:

```rust
pub type OneDriveFileSystem = GraphFileSystem<OneDriveProvider>;
pub type SharePointFileSystem = GraphFileSystem<SharePointProvider>;
```

---

## Scheme resolution (#691) — the `SchemeProvider` registry

`src/application/navigator/scheme_provider.rs`. It makes the resolution of a `VirtualPath` variant → `FileSystem` a
**registry** (formerly the huge match in `FileSystemRouter::resolve()`). It is a lateral extension of the "`Vec<Arc<dyn _>>` + first-match dispatch by `supports()`" that was
proven with the archive `ArchiveProvider`.

```rust
pub(super) trait SchemeProvider: Send + Sync {
    fn supports(&self, path: &VirtualPath) -> bool;
    fn resolve(&self, path: &VirtualPath, ctx: &ResolveContext)
        -> Result<Arc<dyn FileSystem>, AppError>;
}
```

`FileSystemRouter` holds the vector that `build_scheme_providers` built, and `resolve()` just scans it
by **first match** and hands over to the first provider whose `supports` becomes true. The former "add a field for each cloud and
add a branch to resolve" has been abolished.

### Lazy creation of clouds — `CloudSchemeProvider`

The seven cloud instances (SharePoint / Google Drive / Dropbox / Box / pCloud / OneDrive Personal / Business) have
the same kind of resolution — "if the slot is not yet filled and it is authenticated, create it with `make_fs`, set it, and finally return the slot" — and it is consolidated into one implementation by **injecting through closures** the slot
get/set, the FS creation, and the error creation.

```rust
// Registration inside build_scheme_providers (Dropbox as an example)
Arc::new(CloudSchemeProvider {
    matches: Box::new(|p| matches!(p, VirtualPath::Dropbox { .. })),
    cloud_fs: cloud_fs.clone(),
    auth_service: auth_services.get(ServiceType::Dropbox),  // Looked up from the AuthServices registry
    get_slot: Box::new(|c| c.dropbox()),
    set_slot: Box::new(|c, fs| c.set_dropbox(fs)),
    make_fs: Box::new(|auth| Arc::new(DropboxFileSystem::new(auth))),
    not_configured: Box::new(|| {
        AppError::DropboxError("Dropbox is not configured or not logged in".to_string())
    }),
}),
```

OneDrive registers two entries that sort the same `VirtualPath::OneDrive` variant into Personal /
Business by URL (`is_personal_onedrive_url`). Each cloud's `AuthService` is looked up from the `AuthServices` registry
by `ServiceType` (formerly six `Option<Arc<AuthService>>` arguments).

> Evaluation is first match, so `LocalSchemeProvider`, the catch-all that accepts any `Physical`, is last among
> those that accept `Physical`. Immediately before it is `UnsupportedSchemeProvider` (#1302), which stops unsupported schemes, and
> after it are stacked `SearchSchemeProvider` / `TagQuerySchemeProvider`, which match only `Search` / `TagQuery`
> (`build_scheme_providers`). Pseudo roots (`Physical` containing `://`, such as `onedrive-root://`) are
> taken earlier than that.

---

## Authentication (#687 / #688)

### `ServiceType` and `AuthConfig` (`src/domain/auth.rs`)

```rust
pub enum ServiceType {
    SharePoint, OneDriveBusiness, OneDrivePersonal, GoogleDrive, Dropbox, Box, PCloud,
}
```

`AuthConfig` (`client_id` / `client_secret` / `tenant_id` / `scopes` / `service_type`) is
created by a per-service factory: `from_sharepoint_config` / `from_onedrive_business_config` /
`from_microsoft_business_config` / `from_onedrive_personal_config` / `for_google_drive` / `for_box` /
`from_dropbox_config` / `for_pcloud`.
Scopes are defined as `*_SCOPES` constants.

> [!NOTE]
> **Branching by OAuth client type.** `OAuthTokenProvider` switches the presence of PKCE and the presence of `client_secret`
> per service.
>
> | Service | PKCE | client_secret | Redirect | Notes |
> | --- | --- | --- | --- | --- |
> | SharePoint / OneDrive | Yes | Not needed | `127.0.0.1:0` (any port)\* | A public client with `DEFAULT_CLIENT_ID` + PKCE |
> | Dropbox | Yes | Not needed | `127.0.0.1:48484` (fixed)\* | A PKCE public client. Fixed port because the redirect must match exactly |
> | Google Drive | Yes | **Required** | `127.0.0.1:0` (any port)\* | A desktop-app type where the secret is required even with PKCE. BYO credentials |
> | Box | **No** | **Required** | `127.0.0.1:48485` (fixed)\* | A confidential client. No PKCE support, so trust is secured by the secret. BYO credentials |
> | pCloud | **No** (token flow) | **Not needed** | `127.0.0.1:48486` (fixed)\* | Works with only the embedded public `client_id`. No refresh token |
>
> \* The listener binds both `127.0.0.1` and `[::1]` on that port, because `localhost` resolves to `::1` first on Windows
> (#3218). If either is taken, sign-in fails before the browser opens.
>
> Every service also gets a random `state`, and a code (or the pCloud token) whose `state` is missing or differs is refused
> (#3220); for Box, which has no PKCE, this is the only protection against an injected code.
>
> `is_ready()` requires both `client_id` and `client_secret` only for Google Drive / Box.
> With the BYO credentials approach, the official `client_secret` is not bundled; each user registers it from the settings dialog and
> it is protected with DPAPI. For details, see [`docs/dev/specs/filesystem/box.md`](../specs/filesystem/box.md).
>
> **pCloud takes a third form, the token (implicit) flow.** Exchanging the authorization code (`oauth2_token`) requires
> `client_secret` and has no PKCE either, so it completes with only `client_id` using `response_type=token`.
> The token comes back in the URL fragment, so the receiver at `127.0.0.1:48486` and `[::1]:48486` posts the fragment to `/cb` from a relay page and receives it, and
> a token whose `state` does not match is not accepted. There is no refresh token, and
> the expiry at save time is a provisional one year. The session ends at that local expiry or when the server refuses the token
> (a request whose final result, after the region resolution, is `Unauthorized`: 2094 / 1000 / 2095 / 401), and the user signs in again
> (pCloud specification §3.3).
> For details, see [`docs/dev/specs/filesystem/pcloud.md`](../specs/filesystem/pcloud.md) and
> [`docs/dev/specs/auth/oauth.md`](../specs/auth/oauth.md).

### The `AuthServices` registry (#688) — `src/application/auth_services.rs`

A read-only map that holds each service's `AuthService` keyed by `ServiceType`
(`HashMap<ServiceType, Arc<AuthService>>`). All layers (router / pane / tab / navigator /
`WindowServices`) share a single `Arc<AuthServices>`, so adding one more dependency does not require fixing the constructor of every layer all the way through
(formerly six `Option<Arc<AuthService>>` were passed hand to hand through all layers).

> SharePoint and OneDrive for Business can authenticate against the same Azure AD tenant, so **a single
> `AuthService` instance is registered shared under two keys (`ServiceType::SharePoint` and `OneDriveBusiness`)**.

It is built in `src/main.rs`:

```rust
let mut auth_services = AuthServices::new();
auth_services.insert(ServiceType::SharePoint, ms_business_auth_service.clone());
auth_services.insert(ServiceType::OneDriveBusiness, ms_business_auth_service); // Share the same Arc
auth_services.insert(ServiceType::OneDrivePersonal, odp_auth_service);
auth_services.insert(ServiceType::GoogleDrive, gd_auth_service);
auth_services.insert(ServiceType::Dropbox, db_auth_service);
auth_services.insert(ServiceType::Box, box_auth_service);
auth_services.insert(ServiceType::PCloud, pcloud_auth_service);
// From here on, restore the session with auth_services.get(ServiceType::X).try_restore_session()
```

### Notification of authentication results (#687)

The sign-in flow is handled by `AuthenticationOrchestrator::run_login(..., service: ServiceType)`
(`command_handler/auth_orchestrator.rs`). The results are consolidated into **four variants** of `AppMessage`
(`LoginSuccess` / `LoginError` / `TokenRefreshed` /
`TokenRefreshFailed`) that carry the `ServiceType` in their payload, and are carried by the single `WM_APP_DISPATCH` (formerly they were copy-expanded into
22 separate WM_APP messages in total, one per service).

---

## Guide to adding a new provider

The steps for adding a new cloud service. First decide **which cluster it belongs to**; the core is
to write **one provider file** that implements the corresponding trait and register it in the registry, and the rest is the routine steps of
authentication, VirtualPath, the tree, and so on.

> **Real examples that did not ride on this guide** (the premise for riding on it is "OAuth + stateless REST-JSON"):
>
> - **S3 (#407)**: Authentication is not OAuth but **a SigV4 signature on every request**, which does not fit `CloudHttp`'s
>   "one token per operation". It was not put on any of the three foundations, and `FileSystem` was implemented directly
>   (the "S3 / S3-compatible mapping" in [`filesystem_requirements.md`](filesystem_requirements.md)).
> - **WebDAV (#870)**: It is HTTP, but with `PROPFIND` XML multistatus and path-based operations, and the structure does not fit `CloudProvider`, which is REST-JSON +
>   cursor paging. It was not put on any of the three foundations, and `FileSystem` was
>   implemented directly ([`filesystem_requirements.md`](filesystem_requirements.md#webdav-870-mapping)).
> - **Seafile (#2537)**: It is REST-JSON but not OAuth; it is a scheme that obtains an
>   API token from username + password (+ two-step verification), and it too was implemented directly
>   ([`filesystem_requirements.md`](filesystem_requirements.md#seafile-2537-mapping)).
> - **iCloud Drive (#408, study closed)**: There is **no public API** that third parties can use
>   (WebDAV / FTP are not public, CloudKit is limited to the developer's own container, and `icloud.com`'s web services
>   are reverse-engineered and break whenever Apple changes them). The synced folder of iCloud for Windows
>   (the sync root of the Cloud Files API) is treated as the local FS. Automatic detection is #1508.

### Step 0: Decide the cluster

| Criterion | Simple REST cluster | Graph twin cluster |
|--------|------------------|---------------------|
| API | Service-specific REST | Microsoft Graph (`graph.microsoft.com`) |
| copy | Count-based sequential, one request per item | **202 Accepted → monitor URL polling** (`copy_item_async` only) |
| move / delete | Count-based sequential, one request per item | Sequential (move = verify the PATCH response on the spot, delete = run DELETE one item at a time). Monitor polling is not used |
| Trait to implement | `CloudProvider` | `GraphProvider` |
| Body to plug into | `RestCloudFileSystem<P>` | `GraphFileSystem<P>` |

A service other than Microsoft Graph is implemented in the **simple REST cluster**
(`CloudProvider`) if its authentication is OAuth and it is stateless REST-JSON (if the authentication form differs from this, it is outside the scope of this guide, as the note above says).
The following explains using simple REST as the example (for the Graph twin, implement `GraphProvider` in Step 1 and put the provider in
the main file).

### Step 1: Implement the provider (1 file + submodules)

```text
src/infrastructure/
  my_service_filesystem.rs           # type alias + provider struct declaration + module declarations
  my_service_filesystem/
    provider.rs                      # impl CloudProvider for MyServiceProvider (the core)
    models.rs                        # JSON deserialization structs for responses
    reader.rs                        # download (open_read; reuses spawn_streaming_download)
    writer.rs                        # upload (open_write; reuses ChunkUploader for large files)
    tests.rs                         # provider unit tests
```

The main file:

```rust
// src/infrastructure/my_service_filesystem.rs
use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;

pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;
#[cfg(test)]
#[path = "my_service_filesystem/tests.rs"]
mod tests;

pub use provider::MyServiceProvider;

/// A type alias to keep existing calls (`MyServiceFileSystem::new(auth)`).
pub type MyServiceFileSystem = RestCloudFileSystem<MyServiceProvider>;
```

The provider implements the data side, the I/O bridge and the policy hooks of [`CloudProvider`](#trait-cloudprovider).
The defaults are those of the Dropbox family (hierarchical paths), so for a flat-id system, override `requires_create_before_write` /
`resolve_existing` / `resolve_virtual_path` / `is_same_item` (because scheme-prefixed and bare ids are mixed)
(the Box / Google Drive providers are real examples). `item_name` / `duplicate_parent` are required methods with no default implementation,
so **always implement them**, hierarchical-path systems included (Dropbox, a hierarchical-path system, implements them itself too).
`find_existing` (conflict detection) also has no default, so **always implement it** — if you do not, copy/move within the same account breaks the existing item without confirmation (see [conflict resolution](#conflict-resolution-for-copymove-within-the-same-account)). Add `pub mod my_service_filesystem;` to `src/infrastructure.rs`
(this project does not use `mod.rs`).

### Step 2: Register it in `scheme_provider.rs`

Add one [`CloudSchemeProvider`](#lazy-creation-of-clouds--cloudschemeprovider)
to the cloud section of `build_scheme_providers`. `matches` decides its own variant, `get_slot`/`set_slot` are the slots of `CloudFileSystems`
(added in Step 5 below), and `make_fs` is `Arc::new(MyServiceFileSystem::new(auth))`
(if the provider holds shared state, prepare a separate construction function, like Google Drive's `google_drive_filesystem(auth, export_formats)`, and
pass the same thing from every construction point).

### Step 3: Add the settings struct (`src/domain/config.rs`)

```rust
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct MyServiceConfig {
    pub client_id: Option<String>,      // Public identifier. Stored in plaintext in config.toml
    /// Only for services that need BYO credentials. The value lives in DPAPI; this field only
    /// carries a plaintext in an old toml, which is migrated at startup and cleared once DPAPI holds
    /// a copy. It is serialized only while `Some`, so a failed migration is not lost by a save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,           // Left-pane display toggle (#639; unset means disabled)
}

// Add to AppConfig
pub struct AppConfig {
    // ...
    pub my_service: Option<MyServiceConfig>,
}

impl AppConfig {
    /// Unset is treated as disabled (off by default).
    pub fn my_service_enabled(&self) -> bool {
        self.my_service.as_ref().and_then(|c| c.enabled).unwrap_or(false)
    }
}
```

Furthermore, **wire up the UI so that this `enabled` toggle can be operated from the settings dialog**.
`cloud_services()` filters by `enabled`, so if you neglect the UI wiring, the new service cannot be enabled from the settings screen,
and it appears in neither the tree nor the list unless the user edits `config.toml` by hand.

- **`src/presentation/dialogs/settings_dialog/category/panel_cloud.rs`** — the number of services is hard-coded in various places, so
  extend all of the following by one service:
  - Add one constant to `ID_CHECK_*` (the control IDs of the checkboxes)
  - Add one field to the `CloudPanel` struct (which has an `HWND` field per service)
  - `create` (creating the checkbox and initializing it with `config.*_enabled()`)
  - `SettingsPanel::write_to_config` (writes each `*Config.enabled` directly. Generate `config.my_service` with
    `unwrap_or_default()` and then set `enabled`)
  - `ALL_IDS` (currently `[i32; 6]`; the ID array to which the font is applied)
  - `const ROW_Y: [i32; 5]` (the Y coordinate of each row. Add one element)
  - The `ids` array inside `reposition()` (zipped with `ROW_Y` to reposition on a DPI change. If you do not extend it,
    the placement and repositioning of the new checkbox go wrong)
  The checkbox label reuses the tree display name (`tree-my-service`; added in Step 6).
  `settings_dialog.rs` has no processing that applies `enabled` (the panel's `write_to_config` writes it).

### Step 4: Wire up authentication

1. **`src/domain/auth.rs`** — add a variant to `ServiceType`, and define the `AuthConfig::from_my_service_config`
   factory and the `MY_SERVICE_SCOPES` constant. For BYO credentials, add a branch to `is_ready()`.
2. **`src/infrastructure/auth/dpapi_token_storage.rs`** — add the `STORAGE_KEY_MY_SERVICE` constant
   (the persistence key for **tokens**).
3. **`src/main.rs`** — create the `AuthService` from the `AuthConfig`, register it in the `AuthServices` registry with `auth_services.insert(ServiceType::MyService, …)`,
   and restore the session with `try_restore_session()`.

> [!IMPORTANT]
> **A service with BYO credentials (`client_secret` required) also needs DPAPI wiring dedicated to the secret.**
> The `STORAGE_KEY_*` of Step 2 is for **tokens**, and `client_secret` is handled separately from it. If you neglect this,
> either the secret cannot be obtained or the plaintext in `config.toml` is lost or never removed. Google Drive / Box are real examples:
>
> - **`src/infrastructure/auth/dpapi_secret_store.rs`** — add the `SECRET_KEY_MY_SERVICE_CLIENT_SECRET` constant, and
>   `resolve_or_migrate_my_service_secret`, which at startup "prefers DPAPI, and if nothing is stored migrates the old plaintext secret in `config.toml` to DPAPI"
>   (modeled on `resolve_or_migrate_google_drive_secret`). It returns a `SecretResolution { secret, strip_legacy }`.
> - **`src/main.rs`** — at startup, resolve the secret with `resolve_or_migrate_*` (only when `strip_legacy` is set, clear the plaintext and resave
>   the config; if the DPAPI write failed, the plaintext stays in the toml and is retried at the next startup), and assemble `AuthConfig::for_my_service(client_id, secret)`.
> - **`src/presentation/dialogs/settings_dialog/category/panel_my_service.rs`** — create a dedicated panel modeled on `panel_box.rs` /
>   `panel_google_drive.rs` (input fields for `client_id` and `client_secret`; the secret field is initialized with `load_or_legacy`, DPAPI
>   first and the plaintext in the toml as a fallback) (separate from `panel_cloud.rs` with its `enabled` checkboxes).
> - **`src/presentation/dialogs/settings_dialog/category.rs`** — declare the panel above with `pub mod panel_my_service;`
>   and add one entry with `parent: Some("cloud")` to `CATEGORIES`. **If you neglect this, the panel
>   is compiled but does not appear in the tree, and credentials cannot be entered from the settings screen** (for details, see
>   [`specs/operations/configuration.md` 3.1](../specs/operations/configuration.md#31-overall-structure)).
> - Saving the entered secret (`save` to `DpapiSecretStore`, or `clear` if empty) is done by this dedicated panel's
>   `after_save`; its `write_to_config` stays side-effect free and uses `legacy_secret_to_keep` so that an unmigrated
>   plaintext is not dropped (`panel_box.rs` / `panel_google_drive.rs` are real examples). `settings_dialog.rs` has no
>   `DpapiSecretStore` processing.
> - **Reflecting it in the running `AuthService`** — `src/presentation/windows/main_window/app_messages.rs` is table-driven, and
>   you add one `ByoCredentialsSpec` (`service` / `client_id_from_config` /
>   `secret_key` / `legacy_secret_from_config` / `make_config`) to the array of `byo_credentials_specs()` (also update the array length in the return value `[ByoCredentialsSpec; N]`).
>   After the settings are applied, `apply_byo_credentials` rereads `client_id` and the secret (`load_or_legacy`) and
>   calls `auth.update_config(...)`, reflecting the new credentials without a restart (Google Drive / Box are real examples).

### Step 5: Add the VirtualPath

1. **`src/domain/virtual_path.rs`** — add a variant and `is_my_service()`. For the path representation, choose
   **URL-based** (the SharePoint/OneDrive/Dropbox approach, `url: String`) or an **ID chain**
   (the Google Drive/Box approach, `segments: Vec<(String, String)>`) ([Path format design guidelines](#path-format-design-guidelines)).
   The discriminators `is_cloud` / `is_connection` / `service_type` / `is_id_based` are exhaustive `match`es that do not use `_ =>`,
   so a new variant **needs an arm in all of them** (forgetting one is a compile error).
2. **`src/domain/virtual_path/display.rs`** — add a case to `to_canonical_url()` (the unique URL for persistence) and
   `address_bar_path()` (the human-readable form).
3. **`src/domain/virtual_path/parser.rs`** — add a scheme branch to `from_string` so that the
   variant can be restored from a persisted string (essential for restoring bookmarks and history).
4. **`src/application/navigator/cloud_file_systems.rs`** — add the slot for the lazily created FS (referenced by the
   `get_slot`/`set_slot` of Step 2). Add to three places: the field of `Slots`, one line of `cloud_slot_accessors!`
   (which generates `my_service()` / `set_my_service()`), and the `match` arm of `fs_for_service` (an
   exhaustive `match` on `ServiceType`).

### Step 6: Show it in the tree and list (`scheme_registry.rs`, the unified registry #777)

Just adding one `SchemeDescriptor` to `scheme_descriptors()` in `src/application/navigator/scheme_registry.rs` completes
the cloud section children in the tree, the synthetic listing of `cloud://`, the application of list icons, and the enabled check.
The projection view `cloud_services()` (formerly the `CloudServiceSpec` single source, #656) is derived automatically from this table, so
rather than adding a `CloudServiceSpec` directly, add a descriptor to the unified table.

```rust
// Add one entry to the cloud section of scheme_descriptors() in src/application/navigator/scheme_registry.rs
SchemeDescriptor {
    root_path: "myservice://root",
    display_name: || crate::fl!("tree-my-service"),
    kind: SchemeKind::Cloud,
    service_type: Some(ServiceType::MyService), // The variant added in Step 4
    svg_res_id: Some(118),                      // The ID in resources.rc (Step 8 below; 107-117 are already used)
    root_vpath: Some(|| VirtualPath::MyService { /* the canonical form of the root */ }),
    enabled: Some(AppConfig::my_service_enabled), // The toggle from Step 3
    make_fs: None,                              // None for clouds (pseudo FS factories are for sections only)
    // ─── Capability columns (the branches on the consuming side look these up) ───
    is_cloud: true,
    is_section: false,
    id_based: false,       // true for the ID chain approach (the Google Drive / Box approach)
    requires_login: true,  // All clouds require sign-in
},
```

**Also update the tests in the same file** (adding a descriptor turns them red / or they do not turn red and stale expectations remain):

- `test_cloud_services_are_five_in_order` — pins the root paths of `cloud_services()` by count and order.
  Add the new service's root path.
- `test_service_display_label_covers_all_service_types` — confirms that every `ServiceType` can look up a display label.
  Add the new variant to the `all` array and the exhaustive `match`.
- `test_id_based_only_gdrive_and_box` — pins that the descriptors with `id_based` are only the two flat-id systems.
  If the new service uses the ID chain approach (`id_based: true`), add it to the expected value.

`build_tree_roots` in `main_window_initializer.rs` reads `cloud_services()`, derived from these descriptors, as the
single source, so there is no need to add tree nodes by hand. To add a new **section heading** itself,
add to the same `scheme_descriptors()` a descriptor with `kind: SchemeKind::Section` (give the pseudo FS factory with
`make_fs: Some(...)`, and `None` for `svg_res_id` / `root_vpath` / `enabled`) (not needed for ordinary service
addition). The most recent real example is the "WSL" section (#658), and apart from the descriptor, only four things were needed: the heading icon in
`icon_helper::section_header_icon`, the child-node injection in `build_tree_roots`, the English fallback name in
`display.rs`, and the i18n key (root resolution, tree expansion, collapse persistence, and exclusion from
bulk application are registry-driven, so unchanged).

### Step 7: Sign-in / sign-out command handlers

1. **`src/presentation/components/menu.rs`** — define
   `IDM_NET_MYSERVICE_LOGIN` / `…_LOGOUT` inside the `define_menu_ids!` block (**do not write the values**; the macro
   numbers them in declaration order. #1158).
2. **`src/presentation/command_handler/network.rs`** — add a handler, look up the `AuthService` with
   `state.services.auth_services.get(ServiceType::MyService)`, and call
   `AuthenticationOrchestrator::run_login(…, ServiceType::MyService)` (the existing services'
   `handle_*_login` / `handle_*_logout` are real examples).
3. **`src/presentation/components/cloud_status_icons.rs`** — add the new service to the status bar icon and the connection state
   check.

### Step 8: i18n and icon resources

1. **`assets/i18n/*/nextfiler.ftl`** — add `tree-my-service` / `menu-my-service-login` /
   `menu-my-service-logout` / `error-my-service` / `status-my-service-*`.
2. Place **`assets/icons/my_service.svg`** and register it in **`resources.rc`** (cloud logos are
   numbered consecutively from 107. Currently 107=SharePoint / 108=OneDrive / 109=Google Drive / 110=Microsoft 365 / 111=Dropbox /
   112=Box / 113=cloud / 114=pin / 115=linux / 116=tag / 117=cloud_sync / 118=pCloud are used. Check the free numbers by
   reading `resources.rc`):

```rc
119 RCDATA "assets/icons/my_service.svg"
```

---

## Checklist of what to change

| Step | File | Change |
|------|---------|---------|
| 1 | `src/infrastructure/my_service_filesystem.rs` + `my_service_filesystem/` | Type alias + `provider.rs` (a `CloudProvider` or `GraphProvider` implementation) + models/reader/writer |
| 1 | `src/infrastructure.rs` | Add `pub mod my_service_filesystem;` |
| 2 | `src/application/navigator/scheme_provider.rs` | Add one `CloudSchemeProvider` to `build_scheme_providers` |
| 3 | `src/domain/config.rs` | `MyServiceConfig` (`#[serde(default, skip_serializing_if = "Option::is_none")]` on `client_secret`, including `enabled`) + an `AppConfig` field + `my_service_enabled()` |
| 3 | `src/presentation/dialogs/settings_dialog/category/panel_cloud.rs` | Extend `ID_CHECK_*` / the `CloudPanel` field / `create` / `write_to_config` / `ALL_IDS` / `ROW_Y` / the `ids` array of `reposition()` by one service (the UI of the enable toggle. It is applied by `write_to_config` writing `*Config.enabled` directly) |
| 4 | `src/domain/auth.rs` | A `ServiceType` variant + `from_my_service_config` (`for_my_service` for BYO) + `*_SCOPES` (`is_ready()` for BYO) |
| 4 | `src/infrastructure/auth/dpapi_token_storage.rs` | `STORAGE_KEY_MY_SERVICE` (for tokens) |
| 4 | `src/main.rs` | Create the `AuthService` + `auth_services.insert(ServiceType::…)` + `try_restore_session()` (and `resolve_or_migrate_*` for the secret if BYO) |
| 4 (BYO only) | `src/infrastructure/auth/dpapi_secret_store.rs` | `SECRET_KEY_MY_SERVICE_CLIENT_SECRET` + `resolve_or_migrate_my_service_secret` |
| 4 (BYO only) | `src/presentation/dialogs/settings_dialog/category/panel_my_service.rs` | A dedicated credentials panel (`client_id`/`client_secret`. The secret is initialized with `load_or_legacy`, `write_to_config` keeps an unedited plaintext with `legacy_secret_to_keep`, and `after_save` does `save`, or `clear` if empty) |
| 4 (BYO only) | `src/presentation/dialogs/settings_dialog/category.rs` | The `pub mod` declaration of the panel above + one entry with `parent: Some("cloud")` in `CATEGORIES` (**it does not appear in the tree without it**) |
| 4 (BYO only) | `src/presentation/windows/main_window/app_messages.rs` | Add one `ByoCredentialsSpec` to `byo_credentials_specs()` (also update the array length). After the settings are applied, `apply_byo_credentials` reflects it in the running service with `auth.update_config(for_my_service(...))` |
| 5 | `src/domain/virtual_path.rs` | A variant + `is_my_service()` + arms of the discriminators of the exhaustive `match` (`is_cloud` / `is_connection` / `service_type` / `is_id_based`) |
| 5 | `src/domain/virtual_path/display.rs` | Cases in `to_canonical_url()` / `address_bar_path()` |
| 5 | `src/domain/virtual_path/parser.rs` | A scheme branch in `from_string` |
| 5 | `src/application/navigator/cloud_file_systems.rs` | The get/set of the slot for the lazily created FS (three places: the field of `Slots`, one line of `cloud_slot_accessors!`, and the `match` arm of `fs_for_service`) |
| 6 | `src/application/navigator/scheme_registry.rs` | Add one `SchemeDescriptor` to `scheme_descriptors()` (including the capability columns `is_cloud`/`is_section`/`id_based`/`requires_login`) + update the tests in the same file (`test_cloud_services_are_five_in_order` / `test_service_display_label_covers_all_service_types` / `test_id_based_only_gdrive_and_box`) |
| 7 | `src/presentation/components/menu.rs` | Menu IDs for sign-in/sign-out |
| 7 | `src/presentation/command_handler/network.rs` | Sign-in/sign-out handlers (delegating to `run_login`) |
| 7 | `src/presentation/components/cloud_status_icons.rs` | Status bar icon/connection state |
| 8 | `assets/i18n/*/nextfiler.ftl` | i18n strings |
| 8 | `assets/icons/`, `resources.rc` | SVG icon and resource ID |

---

## Path format design guidelines

### The roles of `to_canonical_url()` and `address_bar_path()`

| Method | Purpose | Format |
|---------|------|------|
| `to_canonical_url()` | History storage, bookmarks, internal comparison | A unique canonical URL of the form `scheme://path` |
| `address_bar_path()` | The address bar, display to the user | A human-readable form |

The format of `to_canonical_url()` must be parseable and unique, but the user does not need to see it directly.
`address_bar_path()` must always be in a human-readable form (showing a form such as `gdrive://id:Name/…` in the address bar
confuses the user).

### URL-based vs. ID chain

| Approach | Services that adopt it | Characteristics |
|------|------------|------|
| URL-based | SharePoint, OneDrive, Dropbox | The API URL is the path as it is, so it is intuitive. Be careful with percent-encoding. |
| ID chain | Google Drive, Box, pCloud | Holds pairs of `(item_id, display_name)` in order from the root. Being ID-based, it is robust against renames, and the display name can be held separately. In pCloud the **id includes the kind prefix** (folder `d<folderid>`, file `f<fileid>`, root `d0`), so the id alone tells file from folder ([pCloud specification](../specs/filesystem/pcloud.md#2-virtualpathpcloud)). |

Google Drive expresses the chain from the root in the `id:encodedName` form with the `gdrive://` scheme:

```text
Internal (to_canonical_url): gdrive://root:Google%20Drive/abc123:Caf%C3%A9%201
Display (address_bar_path):  Google Drive/Café 1
```

SharePoint uses the API URL as it is:

```text
Internal (to_canonical_url): https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports
Display (address_bar_path):  https://contoso.sharepoint.com/sites/Team/Shared Documents/Reports
```

Local (`file://`) / archive (`archive://`) / shell (`shell://`) are likewise: the canonical URL is in
the `scheme://` form, and `address_bar_path()` returns the native notation (`C:\...`, etc.).

### Storage format of bookmarks and history

Bookmarks (`src/domain/config.rs`) and history (`src/application/history_manager.rs`) are
stored as strings in the form of `to_canonical_url()`. The parser that restores them to `VirtualPath` at startup is in
`src/domain/virtual_path/parser.rs`. When you add a new `VirtualPath` variant, also add a
case to this parser.

---

## Precedents

Existing code worth referring to when implementing a new provider:

| Precedent | Location | What it is an example of |
|------|------|-----------|
| `RestCloudFileSystem<P>` / `CloudProvider` | `infrastructure/rest_cloud_filesystem.rs` | The generic body and trait of the simple REST cluster |
| `GraphFileSystem<P>` / `GraphProvider` | `infrastructure/graph_filesystem.rs` | The generic body and trait of the Graph twin cluster |
| `DropboxProvider` / `BoxProvider` / `GoogleDriveProvider` / `PCloudProvider` | each `*_filesystem/provider.rs` | Provider implementations for hierarchical-path systems / flat-id systems |
| `oauth_token_provider.rs` | `infrastructure/auth/` | Per-service branching of PKCE, client_secret and redirect |
| `chunk_uploader.rs` | `infrastructure/` | `ChunkUploadStrategy` implementations for large uploads (Graph/GDrive/Box) |
| `SchemeDescriptor` / `scheme_descriptors()` | `application/navigator/scheme_registry.rs` | The unified single-source definition of section headings + clouds (tree/list/enabled check/icon/capabilities) |
| `CloudSchemeProvider` | `application/navigator/scheme_provider.rs` | Registry registration of lazily created cloud FSes |

---

## Verification steps

1. `cargo check` — confirm there are no compile errors.
2. `cargo clippy --all-targets -- -D warnings` — confirm there are no warnings, including in test code.
3. `cargo test` — confirm the provider unit tests (`*_filesystem/tests.rs`) pass.
4. Set the new service to `enabled = true` in the settings, start the app, and confirm that the parent node is displayed in the "Cloud Drives" section of the tree.
5. Sign in → expand the node and confirm that subfolders are displayed.
6. Select a subfolder and confirm that the path is displayed in the address bar in a human-readable form
   (no ID or URL-encoded string appears).
7. Confirm that list / open / copy / move / delete / upload of files work.
8. Sign out → confirm that the status bar icon disappears, and appears again on signing in again.
