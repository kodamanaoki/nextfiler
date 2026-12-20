# Dropbox Access Specification

Detailed specification of NextFiler's access to the Dropbox file system.

> [!NOTE]
> The Dropbox API v2 separates the RPC endpoint (`api.dropboxapi.com`) from the content endpoint
> (`content.dropboxapi.com`), and identifies files by **path** in the `/folder/file` form.
> There is no asynchronous copy-monitoring job like that of Microsoft Graph (OneDrive / SharePoint); copy/move
> complete immediately on the server side.

---

## 1. Components of the file system

### 1.1 Domain model

Dropbox sits on `RestCloudFileSystem<P>`, the shared foundation of the simple REST cluster (Dropbox / Box / Google Drive),
and `DropboxFileSystem` is a **type alias** (`dropbox_filesystem.rs`):

```rust
pub type DropboxFileSystem = RestCloudFileSystem<DropboxProvider>;
```

The main types defined in `src/infrastructure/dropbox_filesystem.rs` and under `dropbox_filesystem/`:

| Type | Location | Purpose |
| --- | --- | --- |
| `RestCloudFileSystem<P>` | `rest_cloud_filesystem.rs` | The body of the `FileSystem` / `WritableFileSystem` implementation (shared). It holds `auth_service` / `reqwest::Client` / `base_url` (= the RPC-side `API_BASE_URL`) and the provider, and carries the collect-all-pages loop, the count-based cancel/progress loop and the trait bridge |
| `DropboxProvider` | `dropbox_filesystem.rs` | The `CloudProvider` implementation. It holds the API calls in units of "one page / one item" and the Dropbox-specific policies (the duplicate destination `src.parent()` of a hierarchical path, the display name for progress derived from `file_name()`, and the client-side sort of `finalize_listing`). The additional base URL for content `content_base_url` is a field on the provider side |
| `open_read` | `dropbox_filesystem/reader.rs` | The body of the download (`POST /files/download`). `DropboxProvider::open_read()` delegates to it |
| `CloudStreamingReader` | `cloud_primitives.rs` | The streaming `Read` implementation of the download (shared by the cloud file systems). It is produced by `spawn_streaming_download()` |
| `DropboxWriter` | `dropbox_filesystem/writer.rs` | The `Write` implementation of a staged upload using an Upload Session (4 MB chunks). A private type inside the module that `open_write()` returns as `Box<dyn Write + Send>` |

The internal serde types used to deserialize responses (`dropbox_filesystem/models.rs`):

| Type | Purpose |
| --- | --- |
| `DropboxEntry` | Metadata of an entry (`.tag`, `name`, `path_display`, `size`, `server_modified`) |
| `ListFolderResponse` / `ListFolderContinueResponse` | The listing response containing `entries` / `cursor` / `has_more` |
| `SharedLinkMetadata` | Metadata of a shared link (`id`, `path_lower`). Whether `path_lower` is present is itself the determination of "is it my own link" (`§2.5`, #1806) |

`DropboxEntry::to_file_item()` converts it into a `FileItem`. A folder is recognized by `.tag == "folder"`.

### 1.2 Base URLs

All of them are `pub const` in `dropbox_filesystem.rs`.

| Constant | Value | Purpose | Held by |
| --- | --- | --- | --- |
| `API_BASE_URL` | `https://api.dropboxapi.com/2` | RPC family (list, metadata, copy, move, delete, create) | The shared foundation's `base_url` (returned by `CloudProvider::base_url()`) |
| `CONTENT_BASE_URL` | `https://content.dropboxapi.com/2` | Content family (download, upload) | `DropboxProvider::content_base_url` |

---

## 2. VirtualPath::Dropbox

### 2.1 Path representation

The Dropbox path representation defined in `src/domain/virtual_path.rs`:

```rust
VirtualPath::Dropbox {
    url: String,  // Dropbox Web URL (everything under https://www.dropbox.com/home)
}
```

```text
Root:      https://www.dropbox.com/home
Folder:    https://www.dropbox.com/home/Work/Projects
Encoded:   https://www.dropbox.com/home/My%20Folder
```

### 2.2 URL detection (`dropbox_location_url`)

`parser.rs` accepts **only what is under `/home` (and the alternative spellings of the root)** (#1800).

| Input | Result |
| --- | --- |
| `…/home`, `…/home/`, the host only (`https://www.dropbox.com[/]`) | `Dropbox` (collapsed into the root `…/home`) |
| `…/home/{path}` | `Dropbox` (passed through the normalization below) |
| A shared link (`/scl/fo/…`, `/scl/fi/…`, `/sh/…`, `/s/…`) | `Dropbox` (stored **with the spelling as is**. `§2.5`, #1806) |
| Any other dropbox.com page (`/login`, Paper's `/scl/pr/…`, etc.) | Not accepted (`Physical` → `UnsupportedUrl`) |

Formerly, any string beginning with `https://www.dropbox.com/` unconditionally became `VirtualPath::Dropbox`.
When the FS-side `url_to_api_path()` could not strip `/home`, it returned **the empty string = the root designation of the Dropbox API**,
so pasting a shared link showed **the contents of the account's root** in the list without any error or warning. On a real machine it was
**indistinguishable from opening the root** (the list, the breadcrumbs and the tab all showed the Dropbox
root itself), so to the user it looked only as though "the contents of the shared link had opened". The children all pointed to the
root too, and the root determination (#1164) was also missed, slipping through the transfer-source guard.
The side that does not accept is stopped by `UnsupportedSchemeProvider` (#1302) with "This URL cannot be opened" — **saying it cannot be opened is more correct than silently
showing the root.** Shared links gained resolution via `sharing/get_shared_link_metadata` in #1806,
and moved to the accepted side (`§2.5`).

**The spelling of the root is collapsed into one at storage time.** `…/home/` (trailing slash) and the host-only URL are
values that "point to the root but do not match `…/home`", and every reader that treats them as a value goes wrong: the API path is `/`
(Dropbox accepts the root only as the empty string), `file_name()` is `"home"`, and `is_root_location()` is false.
Fixing the readers one by one would bring the omissions back as many times as there are entry points, so, like the query dropping below,
it is collapsed at the single point of entry.

What is stored is the value that has passed through `normalize_https_url_for_input()` — an idempotent conversion that decodes → encodes the path segments
(the same treatment as SharePoint / OneDrive). It is **processing that is required to align the spelling to one form**; the
address bar display (`address_bar_path()` in `§2.3`) is already decoded, so an unchanged Enter
goes through the same route as "re-typing the displayed value". Without normalizing here, a different value `Dropbox { "…/My Work" }` would arise,
and tab merging (#1712), history de-duplication and the match against the current path would all go wrong together
(#1779). **Close the display and the input as a pair.**

**The query (`?role=…` / `?preview=…`) is dropped by `strip_dropbox_query()` before storage (#1788).**
The query is a display switch of the Dropbox Web UI and does not denote a location. When it was kept, it
was read as part of the name: `file_name()` became `Work?role=personal`, `url_to_api_path()` became `/Work?role=personal`,
`join()` appended the child after the query, `…/home?role=…` was not judged to be the root (so the
transfer-source guard of #1164 was missed), and `file_preview_url()` handed the browser a URL with two `?`.

Grounds for dropping it:

- Only `path` reaches the Dropbox API and there is no place for a query. Switching between personal / work spaces is the job of the
  `Dropbox-API-Path-Root` header, but this app does not implement it — `?role=` cannot in principle be honored.
- The URL of a child item in a listing is built by `path_display_to_url()`, so it carries no query. The query survived only on the
  one item that was pasted.

> [!NOTE]
> **SharePoint / OneDrive cannot take this form** (#1795). A sharing link carries its token in the query, and
> Graph's `GET /shares/{id}` takes the base64 of the whole URL, so dropping it would make the link
> unresolvable. There it was closed in the form "keep the query, and have the name and `join` not see it" —
> the splitting (`split_https_url_query()`) is shared by the three variants, so Dropbox, which carries no query,
> also passes through the same rule. For details see [Handling of Path Strings](path_handling.md) §2.5 / §4.4.

A `?` inside a name remains `%3F` in both the stored form and the display form (#1779), so **a bare `?` is always
a query boundary** and it is fine to cut at the first one. Making storage the place to drop it also preserves what #1779 asks for,
that "re-typing the displayed value returns to the same place" (the display has no query from the start either). As a result the condition that triggers
the base set-aside of `search://` (#1026) disappears for Dropbox, and the only real examples where `base` itself
carries a `?` are SharePoint sharing links (`?e=…`) and nested `search://`.

### 2.3 Path operations

| Operation | Behavior |
| --- | --- |
| `to_canonical_url()` | Returns the `url` field as is (already in canonical form) |
| `address_bar_path()` | The URL with the path segments **decoded** (`…/My Work`). The origin and the query (`?role=…` / `?preview=…`) are left alone. However, `%` / `/` / `?` inside a name remain `%25` / `%2F` / `%3F` (#1779) |
| `parent()` | `Some(Physical("cloud://"))` if it is the root (`.../home`) (the "Cloud Drives" section of the tree hierarchy, #656), otherwise removes the last segment |
| `join(child)` | Percent-encodes `child` and appends it to the end of the URL |
| `file_name()` | The last segment (decoded). The root is `"Dropbox"` |
| `normalize()` | A no-op (returns a clone of itself) |

> [!IMPORTANT]
> The decoding in `address_bar_path()` is **not a pass-through**. After decoding, only the three characters `%` / `/` / `?` are turned back into
> `%XX`. These are the characters the reader (`normalize_https_url_for_input`) treats specially, and leaving them bare inside a name
> makes the conversion non-bijective, so **re-typing the displayed value points to a different place** —
> `…/What%3Fnext` turns `next` into a query, `…/a%2Fb` adds one nonexistent level of hierarchy, and
> `…/a%2541b` (the name is `a%41b`) becomes `aAb`. `%` must be turned back first (doing it later would
> double-escape the `%3F` / `%2F` just added).
>
> The price is that "only folders whose names contain `%` `/` `?` get a harder-to-read spelling", but spaces and non-ASCII
> — the side that matters day to day — come out as is. The breadcrumbs derive from `file_name()`, so even for these names they come out
> still decoded (they are not an entry point for re-typing).

### 2.4 Web URL ↔ API path conversion

The Dropbox API requires paths in the `/folder/file` form, so conversion in both directions with the Web URL is performed
(`dropbox_filesystem/models.rs`):

| Function | Conversion |
| --- | --- |
| `url_to_api_path(url)` | `https://www.dropbox.com/home/Work/Projects` → `Ok("/Work/Projects")` (the root is the empty string `""`). A URL from which `/home` cannot be stripped is `Err(UnsupportedUrl)` (#1800) |
| `path_display_to_url(path)` | The API's `path_display` (`/Work/file.txt`) → a Web URL (URL-encoded) |

The conversion lives in `url_to_api_path()` alone. `VirtualPath::dropbox_api_path()`, which wrote the same derivation a second time,
was left with no references and was deleted (#1788).

The return value is a `Result` so that **"it is the root" and "it could not be stripped because the prefix differed" are not
collapsed into the same empty string** (#1800). The entry point (`§2.2`) now accepts only what is under `/home`, so there is no route by which a
non-`/home` URL reaches here, but leaving a swallowing form would bring back the same defect — the root cause was that the caller
had nothing to tell them apart.

---

### 2.5 Shared links (#1806)

The forms obtained with the browser's "Copy link" (`…/scl/fo/{id}/…`, `…/scl/fi/{id}/…`, and the legacy
`…/sh/{key}/…`, `…/s/{key}/{name}`) are accepted **as `VirtualPath::Dropbox` with the pasted spelling as is**.
The determination is the single `VirtualPath::is_dropbox_sharing_url()`, and **both the domain and the FS boundary consult it**.

**The query must not be dropped.** The query under `/home` (`?role=…` / `?preview=…`) does not denote a location, so it is
dropped at storage time (#1788), but the `rlkey` of a shared link is **part of the link**, and dropping it makes the
link fail on the Dropbox side. The route is the exact opposite under the same host. The address bar display (`address_bar_path()`) is
also made the identity mapping as a pair, so an unchanged Enter returns to the same value.

This value is an **opaque locator** for which `is_opaque_sharing_location()` returns true: `parent()` / `join()` are
`None`, `normalize()` is the identity, and `is_root_location()` is true (the same treatment as SharePoint / OneDrive sharing links,
#1796 / #1808).

#### Resolution (`DropboxProvider::resolve_sharing_url`)

When the listing entry point (`RestCloudFileSystem::list_all_on`) detects a shared link, it **swaps it for a listing of the canonical path**. Once swapped,
everything after goes through exactly the same route as an ordinary item, so **no second path space dedicated to shared links is needed** for the children's paths, `join` /
`parent`, download and search.

| Round trip | Endpoint | What it yields |
| --- | --- | --- |
| 1 | `POST /sharing/get_shared_link_metadata` (`{"url": …}`) | Whether `path_lower` is present = "is it my own link"; the item's stable ID |
| 2 | `POST /files/get_metadata` (`{"path": "id:…"}`) | `path_display` with case preserved |

The second round trip is needed because `path_lower` is **lowercased**. Using it as is for the item URL would give
`…/home/my work`, a **different value** from the `…/home/My Work` that ordinary navigation builds, and tab merging
(#1712), history de-duplication and the match against the current path would all go wrong together. The cost is paid only once, when the shared link is opened,
and the result goes into `RestCloudFileSystem::sharing_url_cache`, so the swap by `SharingUrlResolver` finishes
without a round trip (`resolve_canonical_path` is called from the UI thread, so hitting the API there would
make the network stall the UI on every "go up").

**A shared link to a file resolves to its parent folder.** Returning the file's own path would only make
`files/list_folder` fail with `not_folder` and the user would see nothing. If the parent folder is opened,
the target file is in that listing, and the address bar and breadcrumbs also show the resolved location.

#### Shared links that cannot be opened

`path_lower` is returned only when "the link's target is in my own Dropbox, **and** the link's creator is also me"
(a Dropbox specification). A shared link created by someone else has no place in my path space, so there is no destination to translate to, and
it is stopped with `AppError::SharingLinkNotInAccount` ("This shared link points to an item that is not in your Dropbox"). The reason for separating it from
`UnsupportedUrl` ("This URL cannot be opened") is that **the spelling of the URL is correct** — re-typing it
does not fix it, so what to tell the user differs. The idea of opening someone else's shared link as a separate path space (the `shared_link` parameter of
`files/list_folder`) is not included in this specification, because the children's paths, `join` / `parent`, `get_metadata`, download and the capability declarations
would all have to go through it.

#### `.url` shortcuts

For a shared link saved in a `.url`, **only a folder is a navigation target** (`is_definitely_file` in
`internet_shortcut.rs`). `scl/fo` / `sh` are folders and `scl/fi` / `s` are files, which can be settled from the spelling alone.
A file's shared link is dropped to the browser as before — the intent of a user who double-clicks a `.url` is
"open that file", not "open the folder that contains that file" (the answer differs from the route of pasting into
the address bar).

---

## 3. Ways to access

### 3.1 Address bar input

```text
https://www.dropbox.com/home
https://www.dropbox.com/home/Work/Projects
```

Both encoded and unencoded forms are accepted, and the normalization of `§2.2` aligns them to the same value (the address bar
shows the decoded spelling, so re-typing it as is returns to the same place). A URL with a query copied from the browser
(`…/home/Work?role=personal` in Dropbox Business, etc.) is also accepted, and the query is dropped and it is opened as `…/home/Work` (#1788).

**Shared links can also be opened** (#1806). The `…/scl/fo/…`, `…/scl/fi/…`, and the legacy `…/sh/…`, `…/s/…` obtained with the browser's "Copy link"
go through the resolution of `§2.5` and are swapped for the canonical path in my own Dropbox. Only **a shared link I created** can be opened,
and someone else's link is stopped with an error saying so. A dropbox.com page that is neither under `/home` nor a shared link (`/login`, Paper's `/scl/pr/…`, etc.)
is not accepted by `§2.2` and stops with "This URL cannot be opened" (#1800).

### 3.2 Authenticated session

- OAuth 2.0 authentication is run from the menu "Network → Sign in to Dropbox"
- `get_token()` calls `AuthService::get_access_token()` and attaches `Authorization: Bearer {token}` to every request
- The root `https://www.dropbox.com/home` corresponds to the API path `""` (the empty string)

### 3.3 OAuth flow (PKCE)

Dropbox authenticates with the **PKCE flow** as a desktop app (a public client).
The `client_secret` (app secret) is not sent and is not held in `config.toml` either (only `client_id` = the app key).
Embedding the app secret in the public binary / source risks quota theft, terms violations and revocation, so
authentication without a secret is done with PKCE, which OAuth 2.1 requires.

- The authorization request carries `code_challenge` / `code_challenge_method=S256`, and `token_access_type=offline`
  obtains a refresh token.
- Token exchange and refresh send only `client_id` + `code_verifier` (at exchange), and do not send `client_secret`.
- The implementation is the all-service shared `src/infrastructure/auth/oauth_token_provider.rs`. When `AuthConfig.client_secret`
  is `None`, it takes the PKCE route that does not send the secret (`AuthConfig::from_dropbox_config` is always `None`).
- The redirect_uri must match exactly, so the fixed port `http://localhost:48484` is used.

#### Steps to register an app in the Dropbox App Console

1. Run "Create app" in the [Dropbox App Console](https://www.dropbox.com/developers/apps).
2. Choose **Scoped access** for the API, and choose **Full Dropbox** or **App folder** for the access scope according to the app's requirements.
3. Under "Settings" → **OAuth 2** → **Redirect URIs**, register `http://localhost:48484`.
4. Because PKCE is used, the **App secret is not used** (do not copy or distribute it). Set the displayed **App key** as
   `[dropbox] client_id` in `config.toml` (if unset, empty, or whitespace only, it is treated as "not configured": sign-in is not started and guidance prompting registration is shown. NextFiler does not
   bundle an app key for Dropbox. #2821).
5. Under "Permissions", enable the following scopes: `files.content.read` / `files.content.write` /
   `files.metadata.read` / `sharing.read`.

> [!IMPORTANT]
> `sharing.read` is needed for resolving shared links (`§2.5`, #1806). **Existing tokens do not have it**
> — a Dropbox refresh token is bound to the scopes at issuance and refreshing does not add any, so a user who signed in before
> the update will see "Your sign-in is no longer valid. Please sign in again." once when opening a shared link. Signing in again is the actual
> remedy, so the guidance is correct.

---

## 4. Browsing the file system

### 4.1 Fetching a listing

```text
POST /files/list_folder
{ "path": "/Work", "recursive": false, "include_deleted": false, "limit": 2000 }
```

For the root, specify `"path": ""`.

### 4.2 Response mapping

| Dropbox field | `FileItem` field | Notes |
| --- | --- | --- |
| `name` | `name` | Entry name |
| `.tag` | `file_type` | `"folder"` → `Directory`, `"file"` → `File` |
| `size` | `size` | Bytes |
| `server_modified` | `last_modified` | RFC 3339 → `SystemTime` conversion |
| `path_display` | `path` (PathBuf) | Converted to a Web URL with `path_display_to_url` and stored |

The order is sorted folders first → name ascending. A `..` item is not generated (moving to the parent is handled by `parent()`).

### 4.3 Pagination

While `has_more` is `true`, the `cursor` is passed to `POST /files/list_folder/continue` and fetched in a loop.

---

## 5. File operations

`DropboxFileSystem` (= `RestCloudFileSystem<DropboxProvider>`) implements `FileSystem` /
`WritableFileSystem`. The bodies of the trait methods are on the shared foundation side, and each API
call in the table below is implemented as a unit operation of `DropboxProvider`.

### 5.1 Implementation status

| Operation | Method | Status | Dropbox API |
| --- | --- | --- | --- |
| List | `list_directory` | ✅ Implemented | `POST /files/list_folder` |
| Existence check | `exists` / `try_exists` | ✅ Implemented | `POST /files/get_metadata` (`try_exists` returns `Ok(false)` only for 409 `path/not_found`; any other failure is `Err`, #2139) |
| Get item | `get_item` | ✅ Implemented | `POST /files/get_metadata` |
| Download | `open_read` | ✅ Implemented | `POST /files/download` (the body is `dropbox_filesystem/reader.rs`) |
| Upload | `open_write` | ✅ Implemented | `POST /files/upload` (< 4 MB) / `upload_session/*` (≥ 4 MB) |
| Rename | `rename` | ✅ Implemented | `POST /files/move_v2` |
| Delete | `delete_items` | ✅ Implemented | `POST /files/delete_v2` (goes to the trash). `trashes_restorably` (#2713, #2751): files, and folders within 100 round trips, can be restored. A file is keyed by the response's `metadata.id` (`id:...`), and `Z` has `untrash_one` confirm the original path with `files/get_metadata` (`include_deleted`) → `files/restore {path, rev}` with the latest rev from `files/list_revisions {path: id, mode: "id", limit: 1}`. For a folder, before the deletion it records the files under it (relative path, id, rev) and the empty folders (leaves) with `files/list_folder {recursive}`, and makes that record the key `dbxtree:{JSON}` before deleting (`folder_trash.rs`. Even deleting a single file adds one round trip of listing, and the kind is determined by 409 `not_folder`. Items added between the listing and the deletion do not appear in the record). A folder whose number of round trips (files + empty folders) exceeds 100, or whose listing failed, gets the key `None`, and a deletion that includes even one of them becomes, as a whole, a record that cannot be undone. See 5.6 for details |
| Copy | `copy_items` | ✅ Implemented | `POST /files/copy_v2` |
| Move | `move_items` | ✅ Implemented | `POST /files/move_v2` |
| Duplicate | `duplicate_item` | ✅ Implemented | `POST /files/copy_v2` (a wrapper) |
| Create folder | `create_dir` | ✅ Implemented | `POST /files/create_folder_v2` |
| Create file | `create_file` | ✅ Implemented | `POST /files/upload` (empty content, `mode:add` / `autorename:false` / `strict_conflict:true`). A same-name item gives 409 `path/conflict` → `AppError::AlreadyExists` and the existing one is unchanged (`supports_exclusive_create() == true`, #2627). The reason `strict_conflict` is needed is in 5.3.1 |
| Remove empty folder | `remove_empty_dir` | ❌ Not implemented | `files/delete_v2` deletes together with everything under it, so it cannot satisfy "fail unless empty" (#2029) |
| Search | server-side search | ✅ Implemented | `POST /files/search_v2` (continuation via `search/continue_v2`). A search based at a shared link is not taken on and is routed to a walk (#1806). See [search_backends.md](../../development/search_backends.md) for details |
| Timestamp change | `update_timestamps` | ❌ Not supported | The Dropbox API v2 does not support directly setting the modification time (`client_modified` can be declared only at upload). It returns `AppError::Unsupported` (#1846. Formerly it silently succeeded with `Ok(())`) |
| Attribute change | `set_attributes` | ❌ Not supported | Only returns `Ok(())` (no actual change) |
| Get browser URL | `browser_url` | ✅ Implemented | (No API call. Synthesized from the item path) |
| Get Office direct link | `document_url` | ❌ Not supported | Dropbox has no direct link for desktop Office |

### 5.1.1 Running a file (external open, #858)

A file on Dropbox cannot be run directly by the OS shell, so `as_web_openable()` provides
`WebOpenableFileSystem`. It has no direct link for desktop Office, so
`document_url` stays at the default `Err`, and running (Enter / double-click) **always falls to the browser route**.

A Dropbox item path is originally `https://www.dropbox.com/home/{path}`, so no API round trip is needed.
Dropbox Web is built to show a folder and preview one item inside it, so the URL is arranged into
`…/home/{parent}?preview={file name}` before being passed (`models::file_preview_url`).

Note that an item path **ends in an extension**, like `…/Work/q4.xlsx`, so passing it as is to an Office URI
would pass the direct-link determination (`office_uri::office_open_uri`). By not
implementing `document_url`, this mix-up is structurally prevented.

### 5.2 Download (`open_read`)

The body is `open_read` in `dropbox_filesystem/reader.rs`, and `DropboxProvider::open_read()` delegates to it.
`open_read` is a thin bridge that only hands the request and the Dropbox-specific response validation to the shared primitive `spawn_streaming_download()` (`cloud_primitives.rs`):

1. Create a Tokio runtime on a background thread and run `POST /files/download`
2. Receive incrementally with `response.chunk()` and send to `CloudStreamingReader` through a `sync_channel` (buffer 4)
3. The caller consumes with `Read::read()`, rate-limited by the actual network speed

### 5.3 Upload (`open_write`)

`DropboxWriter` switches the upload strategy at 4 MB (`CHUNK_SIZE`):

| Size | Strategy |
| --- | --- |
| < 4 MB | **Simple upload** — sent in one go with `POST /files/upload` at `flush()` |
| ≥ 4 MB | **Upload Session** — `start` → `append_v2` (multiple times) → `finish` |

The Upload Session flow:

```text
1. POST /files/upload_session/start       (Dropbox-API-Arg: {"close": false}, body: the first 4 MB)
   → obtain session_id
2. POST /files/upload_session/append_v2    (cursor {session_id, offset}, body: the next 4 MB) repeated
3. POST /files/upload_session/finish       (cursor + commit {path, mode:"overwrite", autorename:false, mute:true})
```

`write()` sends a chunk by blocking when it reaches 4 MB. The API parameters of the content family are carried in the
`Dropbox-API-Arg` header as JSON (because the body is occupied by the file data). A path containing non-ASCII such as Japanese is
stored in the header `\uXXXX`-escaped by `header_safe_json()`.

**Letting an unused writer `Drop` sends nothing** (#1080). `cross_fs_copy_items` makes the cancellation check
right after creating the writer, before the first `write`, so an abort there arrives at
`Drop` with not a single byte written. Sending here would make an overwrite copy that was supposed to be aborted leave the destination at 0 bytes (`mode: overwrite`).
Only an explicit `flush()` may confirm with an empty body, and only when nothing has been sent yet.

### 5.3.1 Creating a file (`create_file`)

`create_file` sends an empty body to `POST /files/upload` with `mode: add` / `autorename: false` /
`strict_conflict: true`. A same-name item returns 409 `path/conflict`, which becomes `AppError::AlreadyExists`, and
the existing entity is unchanged. `supports_exclusive_create()` is `true` (#2627).

The reason `strict_conflict: true` is needed: measured (2026-10-13), when the existing one is an **empty file (identical content)**,
`mode: add` / `autorename: false` alone does not give 409; it returns 200 with **the existing metadata (the same id)**.
It would return someone else's empty file as one the caller created. Adding `strict_conflict` gives 409
`path/conflict/file/`. For an existing one with content, it is 409 with or without strict.

### 5.4 Copy / move

```text
POST /files/copy_v2   { "from_path": "...", "to_path": "...", "autorename": false }
POST /files/move_v2   { "from_path": "...", "to_path": "...", "autorename": false }
```

Both complete immediately on the server side. Multiple items are processed sequentially in a loop, and on each completion `ProgressInfo`
(per item) is called back. The `AtomicBool` cancellation token is checked before each iteration.

> [!IMPORTANT]
> `from_path` / `to_path` are sent as **decoded API paths**. In the FS-boundary path (`§2.1`), each
> segment is percent-encoded by `path_display_to_url()`, so the result of
> `std::path::Path::file_name()` must not be joined as is onto the end of `to_path` (a file named `My%20File.txt` would be created at the destination = #1161). The trailing name is
> taken from `from_path` passed through `url_to_api_path()`. However, an alias passed by the caller (a duplicate name, the "keep both" name, a temporary name for an overwrite) is **already a real name**,
> so it is passed through without decoding.
>
> Confusingly, `VirtualPath::file_name()` (`§2.3`) returns the decoded name. What is not decoded is the `file_name()` of the
> `&Path` that the provider receives (the FS-boundary path carried as is).

> [!NOTE]
> There is no polling of an asynchronous copy job as in the Graph API. The completion of one request = the completion of that operation.
> Even for a large file, no byte-level progress is reported.

#### Conflict resolution for copy/move within the same account (#1153)

This route does not pass through the shared layer's `cross_fs_copy_items` (= the place that asks about conflicts), because `supports_native_transfer()` is `true`. The detection of a same name at the destination and the application of `ConflictResolver` are done on the FS side.

- **Detection**: one round trip with `POST /files/get_metadata` directly under the destination path (409 = `path/not_found` means no conflict).
  In the FS-boundary path each segment is already URL-encoded, so **encode the real name by the same rule before** joining
  (joining it raw turns `50%20off.txt` into `50 off.txt`).
- **Overwrite**: `copy_v2` / `move_v2` have no replace-equivalent specification (only `autorename`), so it is done in
  four steps: **(1) transfer under a temporary name → (2) confirm with `get_metadata` that it was placed → (3) `files/delete_v2` the existing one →
  (4) rename to the target name with `move_v2`**. **Deletion happens only after the transfer succeeds** (deleting first would turn a failed transfer
  into the loss of the existing item). This deletion goes to the trash and can be restored for a certain period.
- **Overwrite with a folder on either side**: nothing is sent for that item, both items stay, it is listed with the reason, and the
  transfer goes on (#3423). Deleting the existing item would lose a file that merely has the folder's name, or a folder together with
  its contents.
- **Keep both**: put `resolve_duplicate_name` (`foo.txt` → `foo~1.txt`) at the end of `to_path`.
  A free name is determined by listing the destination folder.

See [Steps to add a cloud storage provider](../../development/cloud_storage_providers.md#conflict-resolution-for-copymove-within-the-same-account) for details.

### 5.5 Operations between local ↔ Dropbox

Cross-FS copy is possible through `open_read` / `open_write` (`job_manager::cross_fs_copy_items`).

### 5.6 Restoring from the trash (`restore_trashed`, #2713)

Based on measurements (2026-10-21, a real account).

- The response of `files/delete_v2` is `{"metadata":{".tag":"file"|"folder","id":"id:...","rev":...}}` (a folder has no `rev`).
  The file's `id` is made the key for restoring.
- `files/restore {path, rev}` for a file gives 200 with the **id unchanged**. `id:...` cannot be used for `path` (400), so the real path is needed.
- **If a living file exists at the same path, restore silently overwrites it** (the existing content is lost). Therefore `untrash_one`
  first checks with `files/get_metadata {path, include_deleted: true}`: if it is alive and its id equals the key it has already been restored
  (treated as success), if it is a different id it does not call restore and returns `AlreadyExists`, and if `.tag == "deleted"` or 409 `path/not_found`
  it proceeds to the restore. The race in which another item is created between the check and the restore remains (the API has no "only if absent" condition).
- Even after deletion, `files/list_revisions {path: "id:...", mode: "id"}` returns the latest rev. 409 `path/not_found` or empty entries,
  and 409 `path/not_found` / `invalid_revision` from `files/restore`, become `PathNotFound` (it can no longer be restored).
- Even if the parent folder has vanished, restore recreates the parent and succeeds.
- **A folder is recorded before deletion** (#2751): `files/restore` requires a rev, which a folder does not have, and
  `list_folder` on a deleted folder gives 409 `path/not_found`, so the contents cannot be listed afterwards. So before deleting, `delete_items`
  records the files under it (relative path, id, rev) and the empty folders (leaves) with `files/list_folder {recursive}`, and
  makes `dbxtree:{JSON}` the key. A folder whose number of round trips (files + empty folders) exceeds 100, or whose listing failed, is not
  recorded and gets the key `None` (that whole deletion becomes a record that cannot be undone).
- `Z` (folder): if a living folder exists at the original location, it looks at the contents, and if there is even one file with an id not in the record, or a file whose id is in the record but sits at a different relative path from the record (the user renamed or moved it),
  it returns `AlreadyExists` and does nothing. If there is only the recorded ids / no files, it merges and restores only what is missing. It
  runs `files/restore` with the recorded rev on the missing files, and afterwards recreates the empty folders with `create_folder_v2`. 409
  `in_progress` is not re-called; it waits up to 60 seconds until the item is alive with the same id (if it cannot wait that long it stops with an error and keeps the record. The race remains in which doing the next `Z`
  while the previous `in_progress` is still incomplete can create a duplicate `f (1).txt`). If no file can be restored any more, it is
  gone (the record is discarded). Even if some files cannot be restored, the rest are restored and it is treated as success (what was lost is logged as a warning). Each takes about
  3.5 seconds, so 100 files take about 6 minutes at worst. Cancellation takes effect between round trips.
- Measured (2026-10-24, a real account):
  - A child's `files/restore` recreates the vanished parent folder, but **the recreated folder's id is new** (the original id does not
    come back).
  - The recorded rev can be passed as is to `files/restore` (no need to go through `list_revisions`), and the restored file keeps its original id.
  - `files/restore` silently overwrites a file with a different id at the same path, and restores into a same-name folder the user recreated, inside it,
    with 200.
  - `files/restore` takes about 3.5 seconds each, and sometimes gives 409 `in_progress` (accepted but not complete. It completes later, and re-calling in the meantime
    creates a duplicate like `f (1).txt`).
  - `files/create_folder_v2` also creates the intermediate parents all at once.

---

## 6. Async and thread design

To call the async implementation from the synchronous traits, `block_on_async` in `infrastructure/async_utils.rs` is used:

- When a Tokio context exists: build a separate thread with `std::thread::scope` and `block_on`
- When none exists: create a `new_current_thread` runtime and run on it

The Reader / Writer each do blocking I/O on a dedicated thread and runtime.

---

## 7. Error handling

### 7.1 Error types

`AppError::DropboxError(ErrorDetail)` — covers all Dropbox-related errors.

| Error situation | Returned type |
| --- | --- |
| HTTP 401 (invalid token) | `AppError::Unauthorized` (forced refresh at a higher level) |
| HTTP 409 (path does not exist, at `get_metadata`) | `AppError::PathNotFound` |
| Other HTTP / network errors | `AppError::DropboxError` (`HTTP {status} — {body}`) |
| Cancel | `AppError::OperationCancelled` |

---

## Appendix: List of REST API endpoints

| Operation | Method | Endpoint | Base |
| --- | --- | --- | --- |
| List | POST | `/files/list_folder` | API |
| Continue paging | POST | `/files/list_folder/continue` | API |
| Get metadata | POST | `/files/get_metadata` | API |
| Shared link metadata | POST | `/sharing/get_shared_link_metadata` | API |
| Create folder | POST | `/files/create_folder_v2` | API |
| Rename / move | POST | `/files/move_v2` | API |
| Copy | POST | `/files/copy_v2` | API |
| Delete | POST | `/files/delete_v2` | API |
| Restore from the trash (files only. #2713) | POST | `/files/restore` | API. body `{path, rev}`. `path` is the real path (`id:...` is not allowed) |
| Latest rev of a deleted item (#2713) | POST | `/files/list_revisions` | API. body `{path: "id:...", mode: "id", limit: 1}` |
| Check before restoring (#2713) | POST | `/files/get_metadata` | API. `include_deleted: true` in the body |
| Search | POST | `/files/search_v2` / `/files/search/continue_v2` | API |
| Download | POST | `/files/download` | CONTENT |
| Upload (small) / create file | POST | `/files/upload` (`create_file` uses `mode:add` / `autorename:false` / `strict_conflict:true`) | CONTENT |
| Start session | POST | `/files/upload_session/start` | CONTENT |
| Append to session | POST | `/files/upload_session/append_v2` | CONTENT |
| Finish session | POST | `/files/upload_session/finish` | CONTENT |
