# Search Backends — Architecture and Guide to Adding One

A mechanism that stops pinning the execution of `search://` searches to a single local recursive walk implementation,
and makes it swappable through a provider pattern centered on the `SearchBackendProvider` trait (#886).
It is the same type as the archive [`ArchiveProvider`](archive_providers.md), and adding a new backend is completed with
"one provider implementation + one line of registry registration". The base is not limited to local folders: it also accepts
cloud folders (Google Drive / OneDrive / SharePoint / Dropbox / Box) (#652),
folders of connection-based protocols (SFTP / FTP / WebDAV / S3 / Seafile / MEGA) (#1388), and the Recycle Bin (the shell namespace)
(#1586).

## Architecture overview

### Layer structure

```text
Domain
  SearchBackendProvider (trait)     src/domain/search_backend.rs
    └── supports(base, query) / create(base, query) -> Arc<dyn FileSystem>
  LocationFileSystemResolver (trait) src/domain/fs_resolver.rs
    └── resolve_location(location) / resolve_location_unverified(location) -> Arc<dyn FileSystem>.
        The entry point that looks up an FS that can read the location. Search backends use it to resolve the base
        (tag-aggregation items and tag cleanup use the same entry point).
  SearchQuery (struct)              src/domain/virtual_path/search_query.rs
    └── The full set of address-bar search conditions (name, kind, time, size, attributes, content, empty folders, tags,
        in/exclude, flattening, metadata) and the matching logic (matcher)

  SearchableFileSystem (trait)      src/domain/file_system.rs
    └── The capability of an FS that has a server-side search API (#1301). Exposed by FileSystem::as_searchable().
        supports_search(base, query) / search(base, query, sink, cancel)
  SearchIndex (trait)               src/domain/search_backend.rs
    └── The capability of an external index (#651). supports_query(query) (static) / covers(base) /
        search(base, query, sink, cancel) (round trips with an external process).

Infrastructure
  SearchFileSystem                  src/infrastructure/search_filesystem.rs
    └── The search-result pseudo FS. There are three ways to collect (recursive walk / the base FS's server-side search / an external index).
        The base FS is an Arc<dyn FileSystem>, so it is not necessarily local.
  RecursiveWalkSearchBackend        src/infrastructure/search_filesystem.rs
    └── The default backend. Accepts an absolute local base and creates a SearchFileSystem.
  CloudSearchBackend                src/infrastructure/search_filesystem.rs
    └── A cloud base (#652 / #1301). Looks up the base FS with LocationFileSystemResolver and chooses between server-side search and
        recursive walk according to its capability declaration.
  ConnectionSearchBackend           src/infrastructure/search_filesystem.rs
    └── A connection-based base (#1388). Looks up the base FS with LocationFileSystemResolver and collects with a recursive walk only.
  RecycleBinSearchBackend           src/infrastructure/search_filesystem.rs
    └── A Recycle Bin base (#1586). Leaves a flat enumeration to ShellFileSystem's SearchableFileSystem.
  EverythingIndex / EverythingSearchBackend
                                    src/infrastructure/everything_search.rs
    └── An external index (Everything, #651). Implements SearchIndex and takes in advance the index for an absolute local base. If the index cannot
        answer the origin, SearchFileSystem falls back to a walk on the spot.
  build_search_backends()           src/infrastructure/search_filesystem.rs
    └── Builds the registered registry of backends (* add one line here).

Application
  SearchSchemeProvider              src/application/navigator/scheme_provider.rs
    └── The SchemeProvider responsible for VirtualPath::Search.
        Evaluates the backends registry by first match and returns the FS of the corresponding backend.
  SchemeLocationResolver            src/application/navigator/scheme_provider.rs
    └── The implementation of LocationFileSystemResolver. Resolves a location with the list of
        SchemeProviders excluding search and tag aggregation (TagQuerySchemeProvider).
        build_scheme_providers passes it to both search and tag aggregation, and also returns it to the router.
```

### Data flow

1. When the user navigates to `search://{base}?q={term}...`, `FileSystemRouter` has
   `SearchSchemeProvider` resolve the `VirtualPath::Search`.
2. `SearchSchemeProvider` takes out `base` and `query`, evaluates the `backends` registry by
   **first match**, and selects the first backend whose `supports(base, query)` becomes true.
3. The selected backend's `create(base, query)` creates the `FileSystem` of the search results.
   If no backend accepts the base, it becomes `AppError::SearchUnsupported`, "Cannot search from this location".
4. `Navigator` lists and displays the search results through that `FileSystem`.

**"This condition cannot be used at this location" is returned from inside `create`.** Whether a condition is usable cannot be known without asking the base FS's capability
declaration, and resolving that requires authentication — since `supports` must not look at authentication state,
it cannot be decided at the registry stage. The backend accepts the base as a whole, and returns the condition-side `SearchUnsupported` once it learns it cannot be used.
This division keeps the decision point to one; if the caller guessed the reason again, it would be double management with the implementation's declaration.

### Capability declaration (supports)

Each backend declares with `supports(base, query)` "the base schemes it supports" (the kind and absoluteness of `base`) and "the query conditions it supports"
(the contents of `query`). The registry evaluates by first match in registration order, so **put more specific backends first and the generic fallback last**.

A condition can be declared in `supports` **only when its availability is decided without resolving the base FS**.
A condition like the cloud's, "you cannot tell without asking that FS", cannot be decided in `supports`
(because authentication is needed). In that case it accepts the base as a whole and decides inside `create` (the data flow above).

`supports` **must not look at authentication state.** If a signed-out cloud is made "unsupported", it turns into
"Cannot search from this location", which disagrees with the guidance "please sign in" shown when that folder is opened directly. Authentication
appears, at the point when `create` resolves the base FS, as the same error as normal navigation.

## Default backend

### RecursiveWalkSearchBackend

- **Supported base**: only an absolute local folder (`VirtualPath::Physical` and `is_absolute()`).
  `is_absolute()` rejects both pseudo roots (`Physical` containing `://`, such as `onedrive-root://`) and relative paths
  (which would depend on the CWD).
- **Supported query conditions**: all kinds (all conditions of `SearchQuery`). Whether it is supported is decided by the base alone.
- **Implementation**: creates a `SearchFileSystem` and recursively walks under base depth-first.

#### Multiple origins (`in:`) and exclusion (`exclude:`, #1400)

`VirtualPath::Search { base }` remains one, and the origins were put in the query (`SearchQuery::roots`).
`base` remains as the destination of "go up" and the reference for the Location column, and only the origin of the walk is replaced by `in:`.

- **Origins are resolved only for a local base.** `local_search_roots` (`search_filesystem.rs`) resolves
  relative paths, `D:` and `..` lexically with `SearchQuery::resolve_local_roots`, removes duplicates underneath, and builds
  `SearchRoot { path, prefix }`. `create` of `RecursiveWalkSearchBackend` and `EverythingSearchBackend`
  calls it. `CloudSearchBackend` / `RecycleBinSearchBackend` refuse `in:` with
  `search-unsupported-in-location`. If the origins are all local, a row's location can be restored from the row's path
  (`child_location_of` is `base.sibling_from_fs_path`), and the premise that "the FS of the items of a search result is one base" (the doc of `is_cross_fs_listing`)
  also does not break.
- **Prefixing the location.** The results of a walk or index for each origin carry a location as seen from the origin, so they are prefixed with `prefix`
  (the origin's location as seen from base) (`RelativeLocation::under`). For an origin outside base, the
  head is replaced by `D:` → `D` and UNC → the levels `server`, `share` — a level containing `:` cannot be made the destination folder name of
  hierarchy-reproducing copy (#1645).
- **Exclusion is decided in two places.** The walk (`walk`) neither outputs nor descends into an item matched by name (ancestors are excluded by not descending). Rows from the index
  and server search arrive without walking through ancestors, so `FilteringSink` looks at
  the name and each level of `relative_dir`. `FilteringSink` is placed **before** the prefixing (outside `PrefixSink`)
  — if applied to the prefixed levels, it would falsely match the names on the way to the origin. Cloud server search can return rows
  whose ancestors cannot be confirmed, so if there is an `exclude:` it falls back to a recursive walk (combined with `content:`, even a walk cannot accept it,
  so `search-unsupported-cloud-exclude-content` is returned first).
- **Do not use excluded contents as grounds for "empty".** In the post-order decision of `empty:folders`, excluded items are
  counted as non-empty blockers (it would be a problem if a folder presented as a deletion candidate had contents that are not visible).
- **`ItemCondition::parse` drops both into `dropped`.** The expansion of a transfer (`expand_masked`) looks only at names, so
  what was underneath, where we thought `exclude:` was in effect, would be silently carried. A conditional operation is stopped by the existing refusal
  (`filtered_transfer_refusal`).

#### Do not descend under folders that drop out of the display (#2338)

A folder that drops out of the list under the list display rules (the hidden attribute and always-hidden patterns, including the tab's hidden-files display toggle and the
temporary lifting of patterns) is, in search and flattened display (#1424) as well, not descended into
/ its contents are not shown. The rules are obtained at every enumeration from the receiver (`ListingSink::visibility()`,
`VisibilityFilter` in `src/domain/visibility_filter.rs`) — the search FS itself
holds no rules, so even when the toggle is switched the FS is not recreated, and the next enumeration (including re-matching) is handed the new
rules as they are and the descent changes.

There are four ways to handle this by route (the implementation is `ItemFilter` / `VisibleAncestors` in `search_filesystem.rs`).

- **Walk (`Walk`)**: before following children, `walk` looks at `ItemFilter::hidden_from_view` and does not
  recurse into the dropped folder itself. The ancestors are the path it came down by, so the levels already walked
  always satisfy the display rules — there is no need to go back up to the ancestors and confirm again.
  In `empty:folders` (the substantive-emptiness decision), a folder it did not descend into is treated as a
  non-empty blocker, "contents not confirmed" (a parent containing it is not called empty).
- **Everything index (`Index`)**: the index's answers arrive directly without walking through ancestors, so `FilteringSink`
  checks the ancestors of a result item (each level of `relative_dir`) with `VisibleAncestors::hides_any`.
  The always-hidden patterns are decided by the level's name, and levels dropped by name are not stat'ed. The hidden attribute does not
  appear in the name, so unless hidden files are being shown, the remaining levels are stat'ed one at a time with `FileSystem::get_item`
  (the answers for the same folder are reused in `VisibleAncestors`'s `memo`). While hidden files
  are being shown, attributes do not matter, so it does not stat. The **cost** is serial stats proportional to the number of ancestor folders of the matched rows
  (on the order of seconds for a wide search with `C:\` as the origin), and it stops pulling once cancellation is set.
- **Server-side search**: `search_via_server` checks the ancestors with `ancestors(None, …)` (no stat),
  so the ancestor decision is **by name only** (the always-hidden patterns). Only the clouds (which do not set the hidden attribute) return rows that have levels of location, and the Recycle Bin search on the same route has flat rows with no levels of
  location — both can satisfy the rules by name alone.
- **Live following (`rematch`, #2250)**: `rematch_added_or_modified` checks the parent levels one at a time with
  `VisibleAncestors::admits_dir`, and removes changes under a hidden ancestor together with their subtree (`Remove { subtree:
  true }`). When a folder itself gets the hidden attribute (`Modified`), what had been shown underneath is also
  removed together. When walking under a brought-in folder (`Added`) with `walk`, the same rule is in effect, and
  nothing under a hidden folder is brought in. **Constraint**: what is under a folder whose hidden attribute was removed
  does not return from a `Modified` event alone — restoring it requires rebuilding the list, and it does not appear until the next re-enumeration
  (navigating to the folder again, or `F5`).

#### Following changes under the origin (#2250)

The search FS of walk (`Walk`) and index (`Index`) announces `LiveSearchFileSystem` with `as_live_search()`, and passes the events of the per-origin recursive watch through the search condition with `rematch` to add to and subtract from the list. **Re-matching does not use the index and is
done with the same `ItemFilter` as the walk**, so the decision is the same even in the list from the Everything route.
Server-side search and the empty-folder condition do not announce it. For details, see
[Directory watching 4.4](../architecture/directory_watcher.md#44-following-the-search-result-list-2250).

#### Content search (content, #800)

Content search was implemented **not as a separate backend but as an additional query condition of this backend**.
Whereas Everything (#651) replaces the search engine itself, content search just adds one stage to the same local recursive walk,
"read the contents of each file and match", so the walk logic (reparse exclusion / streaming /
cancellation) can be shared entirely.

The cloud base (#652) is a further different angle: while sharing both the walk logic and the interpretation of `SearchQuery`, it
**replaces only the base FS** ([Cloud-based backends](#cloud-based-backends)).

For items that passed the metadata conditions (name / kind / modification time), `SearchFileSystem::walk` applies
`content_matches()` as an additional AND only when `SearchMatcher::content_needle()` returns a term. Matching the contents involves I/O, so it is not put in the domain's `SearchMatcher`,
and is done on the infrastructure side that holds the base FS. As a measure against runaway, the following are treated as non-matches (skipped):

- Directories (they have no contents)
- Files whose size exceeds `MAX_CONTENT_SCAN_BYTES` (8 MiB)
- Binaries containing a NUL byte
- Files that failed to be read (access denied, etc.)

Matching is a case-insensitive literal substring match (regular expressions are not supported). Reading a file is the heavy part of
the walk, so cancellation is checked per file right before content matching to respond immediately.

## Cloud-based backends

### CloudSearchBackend (#652 / #1301)

- **Supported base**: those for which `VirtualPath::is_cloud()` is true (Google Drive / OneDrive /
  SharePoint / Dropbox / Box). Pseudo roots (such as `onedrive-root://`) are `Physical`, so they do not come
  here — they are synthetic views that cross services and do not become the origin of a walk.
- **Supported query conditions**: all kinds in `supports` (see "Data flow" above).
- **Implementation**: looks up the base FS with `LocationFileSystemResolver` and chooses how to collect **by that FS's capability declaration alone**.
  1. `as_searchable()` is `Some` and `supports_search(base, query)` is also true →
     [server-side search](#server-side-search-1301) (`SearchFileSystem::with_server_search`)
  2. Otherwise a [recursive walk](#fallback-to-a-recursive-walk) (`SearchFileSystem::new`).
     In this case `content:` cannot be accepted, so `SearchUnsupported` is returned. A combination of `exclude:` and
     `content:` returns `search-unsupported-cloud-exclude-content` first
     (so as not to mistake the reason, since exclusion blocked the server-side search).

### Fallback to a recursive walk

When the base FS does not declare server-side search (for a Google Drive subfolder origin, or when the condition cannot be expressed by the
search API), it creates the same `SearchFileSystem` as the default backend. The walk logic is shared, and the only difference is "which FS is walked".

#### Why the same walk is enough even for cloud FSes

The walk of `SearchFileSystem` is nothing but a recursion of `base_fs.list_directory(item.path)`. Each cloud
FS makes the `FileItem.path` that it returns in an enumeration **a form that can be passed as is to `list_directory`**
(for flat-id systems, the provider strips the `gdrive://{id}` / `box://{id}` prefix), so the
recursion connects as it is. Only the origin of the walk is given as `base.to_fs_path()` (a URL for URL-based, the bare id of the
last segment for flat-id). If this were a canonical URL, it would look up an id that does not exist, and
**it would type-check but silently yield 0 results**.

#### Why content: is not accepted

Content matching in a walk means "downloading, one at a time, every file that passed the conditions on name, kind and modification time", which, depending on the conditions, becomes a transfer of an entire subtree. Content search on a cloud is the domain of each service's
server-side full-text search, so it is not accepted when it has fallen to a walk. The condition is not silently dropped, but is explained as
"Content search is unavailable here".

#### Speed characteristics

It is one API call round trip per folder. Results are displayed progressively with `push_batch`, and
cancellation takes effect at each folder boundary.

#### The "Location" of result items (#1303)

`SearchFileSystem::walk` puts the **chain of folder names** it descended from the search origin into the
`FileItem.relative_dir` of each result item. The "Location" column of the search result view (#653) displays this value as is,
and the model side (`ItemModel`) holds only whether to show the column.

**Do not restore the location from the item's `path`.** The `path` of a flat-id system is an opaque single-segment identifier, `gdrive://{id}` /
`box://{id}`, and there is no way to go back up to the parent from it. Relativizing based on the path would take the form where the behavior varies by service: "it appears for local and URL-based ones, but for Google Drive / Box the column
disappears". The walk knows the road it descended, so building it there makes it a single route for all FSes.

An item directly under the origin is `None` (= the column is blank). "No item has a location" and "do not show the column" are
different things, and the former happens normally for a search that hit only things directly under the origin.

**The hierarchy separator is decided by the kind of base** (`location_separator`). A local base uses Windows'
`\` (`reports\2024`), and a cloud base uses the URL's `/` (`Work/2024`). It is aligned with the way the breadcrumbs and address bar
show that location, and if only the column used a different convention, the same hierarchy would look different depending on where on the screen it is. A search result view has one base, so two kinds never mix in the same column.

#### Operations on result items

`SearchFileSystem` delegates the capabilities for writing, the shell and external open to the base FS, so a search result's
cloud item can be handled the same as when opened in that place. **Do not drop the delegation of `as_web_openable`.**
The execution route asks the current location's FS in the order `as_shell_actionable()` → `as_web_openable()`, so
with a local base it is settled at the first, the missing delegation does not show, and the moment it becomes a cloud base it turns into "nowhere to open".

The rule of name equivalence (`name_equivalence()`) also returns the base FS's (#2134). If left at the default `IgnoreCase`,
batch rename opened from the search results of a case-distinguishing base (`sftp://` / `ftp://` / `s3://` / `webdav://`) would treat `A.TXT` and `a.txt` as the same name and refuse a nonexistent name as "existing".
That it does not show with a local base because it matches the default is the same as for `as_web_openable`.

## Server-side search (#1301)

Each cloud has its own search endpoint, and many also index the body text. Using this changes
"one round trip per folder" into "one request + paging", and at the same time content search
(the part that #800 delegated for the clouds) becomes possible.

### Put the capability declaration only on the FS side

An FS that implements `SearchableFileSystem` (`src/domain/file_system.rs`) exposes it with
`FileSystem::as_searchable()` and declares the conditions it accepts with `supports_search(base, query)`.
**Do not put a table of "which service supports what" on the backend side.** It would be double management with the implementation's declaration and would always
drift. `CloudSearchBackend` follows only this answer.

`supports_search` also receives `base` because for some services whether a search limited to a subtree is possible depends on the origin
(Google Drive below). That it must not look at authentication state is the same as
`SearchBackendProvider::supports`.

### Do not trust the server's answer as is

The semantics of a search API do not match `SearchQuery` (it cannot express the extension groups of `type:`,
the granularity of `after:` differs, and how words are split differs). So `SearchFileSystem` displays the results
**after re-matching** them with `SearchMatcher::matches` (`FilteringSink`). Each FS's implementation need only "narrow on the server as much as it can", and need not narrow fully.

The content condition (`content:`) alone is not re-matched. For the matching of contents, the server-side full-text index is the answer, and
checking again would end up "downloading all files" — the reason to use server-side search would disappear.
In exchange, items whose name merely matched the content term may be mixed in (a service that folds everything into a single free-text query
cannot distinguish them).

The tag condition (`tag:`, #1319) is **matched by `SearchFileSystem` itself in every backend**.
The assignment table is in the local `tags.toml` and is not a condition that can be sent to the server — rather than dropping it as a condition that is not accepted, both the walk and the server-side search pass it through
the same single predicate (`ItemFilter`). The decision is placed in infrastructure rather than in `SearchMatcher` because the derivation of item → identity key is in the single source of the application
layer (`item_location`) and cannot be called from domain.

The metadata conditions (`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`, #2572) are also matched at the later stage by the same
`ItemFilter::matches` → `metadata_matches` (`SearchMatcher::matches` does not decide them).
They are not sent to the server. Reading the values requires I/O on the real file, so for a base where `item.path` is not an absolute path
(a cloud's flat id or a URL-shaped FS boundary path), no I/O is done and it is a non-match = 0 results at that origin.

The matching key is derived from **the same function** as the list's badges (`item_identity_key`). For that,
`SearchFileSystem` holds the base point as a `VirtualPath` rather than a `PathBuf` (the FS boundary form) —
the `path` of a result row is the base FS's **boundary path**, not a canonical URL, so without knowing the base point it
cannot return to a location (#1774. The `base_path` and the separator of the "Location" column are derived from this value).

### Query mapping

| Service | Endpoint | Limit to subtree | Separating name / content | Paging |
| --- | --- | --- | --- | --- |
| OneDrive / SharePoint | `…/root:/{path}:/search(q='…')` (no `$select`) | Yes | No (a single `q`) | `@odata.nextLink` |
| Dropbox | `files/search_v2` → `files/search/continue_v2` | `options.path` | No (a single `query`, and `filename_only` only switches whether the body text is covered) | cursor |
| Box | `GET /2.0/search` | `ancestor_folder_ids` | No (a single `query`, and `content_types` switches the target) | offset (limit 10000) |
| Google Drive | **Not accepted** (stays a recursive walk) | — | — | — |

For a service with only one free-text field, `SearchQuery::server_search_needle()` chooses the one term to send.
**The content term takes priority** — the name conditions can be applied exactly to the results with `SearchMatcher`, but the content can be confirmed only by asking
the server. A condition with no term at all (only `type:`, or only `after:`) is
not accepted. Whether an empty search term is accepted differs by service, and it can go either way, "returns everything" or "an error",
so in this case it yields to the walk. **When the name is a wildcard mask (`is_mask`, #2217)
or a regular expression (`is_regex`, `m/…/`, #1444), the name is not sent either** — because the service's free-text search
does not have those semantics, and this case also falls to the walk. Flattened display (`flatten=1`, #1424) also has no term,
so it falls to the walk likewise.

The empty-folder condition (`empty:folders`, #941) cannot be expressed by any service's search API, so
both `RestCloudFileSystem` and `GraphFileSystem` drop it at the declaration stage.

**A search whose base point is a sharing link is not accepted by Graph (OneDrive / SharePoint) and Dropbox, and is sent to the walk**
(#1806. `supports_search` in `graph_filesystem.rs` and `dropbox_filesystem/provider.rs`). The enumeration resolves a sharing link
by a separate route, but the search API's `options.path` / `root:/{path}` cannot strip it down to an API path.
If it yields to the walk, the enumeration side's resolution takes effect as is and the subtree of the canonical path is searched.

### Service-specific circumstances

- **The result path construction of the Graph (OneDrive / SharePoint) twins behaves differently** (measured 2026-08-08).
  Search returns items from any depth in the drive, so the parent is needed, but the driveItem in a search response is the simplified version, and
  the fields it returns do not line up with those of a normal fetch (`/items/{id}`).

  | | `parentReference.path` | `webUrl` |
  | --- | --- | --- |
  | OneDrive Personal | **Returned** (`/drive/root:`) | `…/?id=…&cid=…` (a portal URL. Not a path form) |
  | SharePoint | **Not returned** (only `driveType`/`driveId`/`id`/`siteId`) | `https://{site}/{library}/{path}` |

  So **use `path` if there is one, and otherwise look up `/items/{id}` once from `parentReference.id`**
  (a normal fetch includes `path`). The resolution results are cached across pages, so the round trips are capped at
  "the number of folders containing hits", which is always fewer than a recursive walk (as many as the number of folders).

  **`webUrl` is not used.** SharePoint sometimes returns a usable real URL as is, but for items without an extension and the like,
  it returns a form URL like `…/Forms/AllItems.aspx?ID=137`. If this were made the result
  path, it could not be opened and the kind column would become `ASPX?ID=137` (confirmed in the running application).

  **`$select` is not attached either.** Even with an explicit `$select=parentReference`, SharePoint does not return
  `path`, so there is no point in narrowing and only the danger of dropping the material remains. An item whose parent cannot be resolved is discarded —
  if a path were composed by guesswork, items that can be neither opened nor deleted would line up.
- **Google Drive does not accept server-side search** (`search://` stays a recursive walk, and
  `content:` is also unsupported). There are two reasons, both settled by measurement:
  1. **A search limited to a subtree is not possible.** The `'{id}' in parents` of `q` is **directly under only**, and to
     narrow to a subtree you have to walk the ancestors for each hit, which cancels the purpose of speeding up.
  2. **Even from the root origin it spreads outside the base.** "If it is the whole My Drive, no limiting is needed" is wrong; the
     `user` corpus that `files.list` looks at by default also includes shared items that are not in My Drive
     (Shared with me). Normal enumeration and the recursive walk both follow from `'root' in parents`, so
     only server-side search returns items outside the base (one shared file appeared in the running application).

  The narrowing for 2 did not hold. Adding `sharedWithMe = false` to `q` gives **400 Bad Request**
  (the documentation says `=` / `!=` are supported but it does not accept it). `'me' in owners` gives
  200 and the shared files drop out, but it does not match "under My Drive" **exactly** — files owned by others that were added to
  My Drive drop out conversely, and an inconsistency with the walk arises in the other direction.

  **If you declare with a narrowing you cannot guarantee, it becomes "a search that is fast but whose results cannot be trusted".** The recursive walk is
  slow but does not return things outside the base. Here we choose correctness.
- **Dropbox's full-text search depends on the plan.** The body text is indexed only on Professional / Business and above, and
  on Basic, even if `filename_only: false` is sent, only names match. The plan cannot be obtained readily from the API, and even if it could,
  declaring "content search is unavailable" would fall to a recursive walk and download all files
  — the very reason for not accepting it. Here it is accepted, and the constraint that Basic yields no results is accepted.
- **Box's offset is capped at 10000** (beyond that, 400). So the continuation cursor is stopped there.

### The "Location" column (#1303) is shown in server-side search too

The contract that the enumerating side decides the location (`FileItem::relative_dir`) is the same for the walk and for
server-side search. The walk knows "the road it descended", but search returns results from any depth, so
**each cloud FS's `search` implementation puts the location relative to the origin**.

| Service | Material for the location |
| --- | --- |
| OneDrive / SharePoint | The parent's item_path (obtained from `parentReference.path` or by id resolution) |
| Dropbox | The parent part of `path_display` |
| Box | `fields=path_collection` (only ids are returned, so an explicit request is needed). Connect **only what comes after the origin id** |

Relativization is consolidated in `cloud_primitives::relative_location`. **Cut at the boundary** —
with a plain `strip_prefix`, the origin `Work` also matches `Workshop` as a prefix, and a nonexistent level (`shop`) appears
as the location. A location outside the origin is shown as is without being cut (making it empty could not be told apart from directly under the origin).

If this is forgotten, **the column that appeared in the walk goes back to blank
the moment it switches to server-side search**. It does not become an error, so you cannot notice it by looking only at the number of results.

### Paging and progressive display

`SearchableFileSystem::search` flows each page to the `sink` as soon as it fetches it, and checks cancellation.
If it accumulated until all pages were in, it would not be progressive display — a property the recursive walk (#652) already has,
and which we cannot lose by moving to the server side.

The reason paging is **run on the synchronous side** is that `ListingSink` is not `Send` and cannot be brought into the future passed to `block_on_async`.
The async side is responsible up to "fetch one page and return" (`GraphFileSystem::search_page_async` / `CloudProvider::search_page`).

**Graph's 401 retry redoes "only that page".** `next_link` still points to the failed page, so
pages already flowed are not fetched again, and no duplicates occur whichever page returns the 401.
A form that reruns the whole search from the start (an implementation like `list_directory` that accumulates everything and then returns) would duplicate,
but this form, which advances page by page, does not.

We once added a guard "retry only when nothing has been flowed yet", but it had no effect on preventing duplicates
(they do not occur in the first place) and only made the token not refresh at the moment it expired partway through a long search.

#### Known limitations

- **Entering from a result of a flat-id system thins out the breadcrumbs.** Navigation of a search result item is
  restored with `VirtualPath::from_string(item.path)`, so `gdrive://{id}` becomes a single
  segment. Opening and entering are id-based so they work, but the ancestor chain is lost.

## Connection-based backends

### ConnectionSearchBackend (#1388)

- **Supported base**: those for which `VirtualPath::is_connection()` is true (SFTP / FTP and FTPS / WebDAV /
  S3 / Seafile / MEGA). It is a predicate separate from `is_cloud()`, and there is no variant for which both are true.
- **Supported query conditions**: all kinds in `supports`. Only `in:` (multiple origins) returns
  `search-unsupported-in-location` in `create` (because `local_search_roots` presupposes local parent-child relationships.
  The same reason as the cloud base).
- **Implementation**: looks up the base FS (for SFTP / FTP the `ConnectionFileSystem` with a connection pool,
  for WebDAV the `WebDavFileSystem`, for S3 the `S3FileSystem`, for Seafile the `SeafileFileSystem`, and for MEGA the `MegaFileSystem`) with `LocationFileSystemResolver`, and does **only a recursive walk** with `SearchFileSystem::new`. None of the connection-based FSes
  has `as_searchable()` (SFTP / FTP have no server-side search API, and almost no server implements WebDAV's
  `SEARCH` (RFC 5323)).

#### Why the walk connects

The origin of the walk is `base.to_fs_path()` = an absolute path on the server (`/home/alice`, and for S3
`/bucket/key`), and the `FileItem.path` that each FS returns in enumeration has the same form, so it can be passed as is
to `list_directory`. If a canonical URL (`sftp://…`) were the origin, it would look up a nonexistent path and
**the result would silently be 0** (the same trap as the cloud's bare id. `connection_backend_walk_root_is_the_server_path`).

The separator of the "Location" column is `/` (`location_separator` looks at `is_cloud() || is_connection()`).
It matches the way the address bar shows `sftp://host/home/alice/sub`.

#### Why content: is accepted

On a cloud, `content:` is refused when it falls to a walk (because the service's full-text search is the proper domain).
A connection-based one has no such substitute, and refusing would remove the means of content search itself, so it uses the same
[content matching](#content-search-content-800) as local as it is. It means **downloading and reading the candidate files one at a time**,
but runaway is held down by the existing limits:

- A file whose size returned by enumeration exceeds `MAX_CONTENT_SCAN_BYTES` (8 MiB) is not opened.
- Even if the size is stale, `open_read_bounded` cuts off at the limit + 1 byte (the connection-based FS uses
  the default implementation = `open_read` + `take`, and the reader is a stream, so only the amount of the limit is transferred).
- The conditions on name, kind and modification time are applied first, so the more you narrow with conditions before using it, the less is transferred.

**The cost remains in the same form as the reason for refusing on the cloud.** Specifying `content:` alone transfers every file at or below the limit,
and on pay-per-use S3 the number of GET requests and the transfer amount become the charge as they are. No advance warning is shown in the UI,
and it is stated explicitly in the specification (`features.md` / `commands.md`). The reason it is not refused is that even if refused, the user has no
other means, and the cost can be lowered by narrowing.

#### Speed, cancellation and following

- One round trip per folder (FTP is even slower because the control channel is serial). Results are displayed progressively with
  `push_batch`, and cancellation takes effect at each folder boundary and at each file of content matching.
- Among enumeration errors of folders underneath, **those specific to a folder** (insufficient permissions, nonexistent, etc.) are skipped and
  continued, as with other bases (since the contents cannot be confirmed, they are treated as non-empty).
- **An error that lost the connection itself is also aborted underneath and made an error** (`is_connection_lost`:
  a disconnect-type `Io`, connection refused, unreachable, authentication failure, `FileSystemRetired`). If skipped and continued, it would try to reconnect
  for each remaining folder (for SFTP / FTP the pool reconnects once, and that connection takes a timeout of
  30 seconds; for WebDAV / S3 it is the HTTP client's connection timeout), and after stalling for a long time **an incomplete result
  would appear as if it had completed**. A local base does not do this abort and skips as before (so that a temporary
  NAS hiccup does not stop the whole search). `connection_walk_stops_when_the_connection_is_lost` /
  `local_walk_still_skips_a_disconnected_folder`.
- **The reading of content matching (`content:`) follows the same rule**, returning as errors both a loss of connection at the time of opening and a
  disconnect partway through reading (the reader is a stream, so it is first visible at `read`). If folded into a non-match,
  in a place with no subfolders no enumeration follows, so it ends normally with an incomplete result
  (the point raised in PR#2431). `connection_content_search_stops_when_open_loses_the_connection` /
  `connection_content_search_stops_when_the_read_loses_the_connection`.
- The connection-based FS does not have `as_watchable()`, so following changes underneath (#2250) does not happen
  (`as_live_search` returns `None`).

#### Operations from result items

The `path` of a row is a boundary path, so routes that need a canonical URL go through `child_location_of` /
`VirtualPath::sibling_from_fs_path` (#1774) (entering a folder row, a new tab, tags,
pinning, duplicate #2261). Transfer, rename and deletion are delegated by `SearchFileSystem` to the base FS as boundary paths.
Opening in an external app, the viewer, the shell context menu and properties stop as non-local, the same as when that location is opened directly (WebDAV can be opened in the browser through the delegation of `as_web_openable`).

## Recycle Bin-based backend

### RecycleBinSearchBackend (#1586)

The specification of the `ShellFileSystem` side is in [Shell Namespace](../specs/filesystem/shell.md) §7.2.

- **Supported base**: **only** the Recycle Bin's shell namespace `::{645FF040-…}` itself
  (`is_recycle_bin_root_parsing_name`). **It does not accept other shell namespaces (This PC / Network /
  Control Panel)** — accepting them would silently run a search that walks all drives through the shell. **It does not accept anything under the Recycle Bin either** (below).
- **Supported query conditions**: everything except `content:` and `empty:folders`. The decision is held by `ShellFileSystem`'s
  `supports_search` (`shell_filesystem.rs`) (the table of conditions is not copied to the backend side).
- **Implementation**: looks up `ShellFileSystem` with `LocationFileSystemResolver` and puts it on the framework of
  [server-side search](#server-side-search-1301) (`SearchFileSystem::with_server_search`).
  Although it is called a "server", the substance is a COM call that enumerates the Recycle Bin one level only, and
  only the framework is shared.

In the registry it is pushed at the **head**. The Recycle Bin is `VirtualPath::Shell`, so it never conflicts with the other backends
(two absolute local ones, cloud, and connection-based; five registered in total), but it follows the first-match convention
(specific ones first).

#### Before registration, "search itself" did not hold

There was no backend at all that accepted `Shell`, and a search in the Recycle Bin ended with
`AppError::SearchUnsupported` = "Cannot search from this location". #1586 was filed as
"no path to restore appears in search results", but the reality was that **no search results appear**, and fixing only the path side
(the pass-through of `VirtualPath::is_recycle_bin`) would not reach it.

#### Why it enumerates flat instead of recursing

**The unit that can be restored is only the items directly under the Recycle Bin.** The `undelete` verb is an
operation on one deleted entry, and does not exist for the files inside it. Descending into a deleted folder would line up items that "appear in the list but cannot be
restored", recreating the state of "pressable but fruitless" that #1326 eliminated.
Explorer's Recycle Bin search is flat too.

#### The base point is also limited to the root for the same reason

Stopping the recursion is not enough. **If the base point were lowered to `::{645FF040-…}\DeletedFolder`, even a flat enumeration
would line up the contents** — the same state of "'Undo' appears though it cannot restore" would be reached through a different entry
(the review point of PR#1603). The decision on the base point uses `is_recycle_bin_root_parsing_name` (a root match).

**However, this below-the-root form currently exists nowhere** (the measurement of #1604, 2026-08-13).

- `SHCreateItemFromParsingName` does not resolve `::{645FF040-…}\<name>` (`E_FAIL`. The same even when passing a
  `$R…` name that really exists in the Recycle Bin). `Shell.Application.NameSpace` also gives `null`.
- It does not exist on the generating side either. The parsing name of a child of the Recycle Bin is an absolute path `C:\$Recycle.Bin\{SID}\$R…`
  (`SIGDN_DESKTOPABSOLUTEPARSING`, #1564), so where you descend to is `VirtualPath::Physical`.

That is, what is being blocked here is **not a reachable hole but a pass-through for when the shell comes to return the parsing name of something underneath
in the future**. The premise itself is pinned with the real API by `the_shell_does_not_resolve_a_path_below_the_bin` in `shell_filesystem.rs`, and when it fails
that is the signal to review.

**Use the three predicates according to purpose.** (The third has two entry points with different input types, so the table has 4 rows.) The input type, the handling of `search://`, and
the targets for which they are true all differ.

| Predicate | Input | `search://` | Purpose |
| --- | --- | --- | --- |
| `VirtualPath::is_recycle_bin()` | `VirtualPath` | **Transparent up to the base point** | **Context** (the enabling condition of restore commands, the context menu) |
| `is_recycle_bin_root_parsing_name()` | A raw parsing name | Not transparent | **May it be accepted as a search base point?** (this backend and `ShellFileSystem::supports_search`) |
| `VirtualPath::is_recycle_bin_internal()` | `VirtualPath` | **Transparent up to the base point** | **Refuse as a navigation destination?** (#1672. `Navigator::prepare_set_path`. The resolution of the transfer source in `operations.rs` also calls it) |
| `is_recycle_bin_internal_path(&Path)` (a free function) | A real path | (None, since it is a `Path`) | **Refuse as an execution target?** (#1672. Called by `FileExecuteController::open_file_item` and others (`file_execute_controller.rs`) and `diff_controller.rs`. The `Physical` arm of `VirtualPath::is_recycle_bin_internal()` also delegates to it) |

The third (`is_recycle_bin_internal*`) is **true for a target that does not overlap** with the above two. For the Recycle Bin itself, the former two are true and this is false, and for a deleted item (`C:\$Recycle.Bin\{SID}\$R…`) only this is true. A search based at the Recycle Bin, `search://shell://::{645FF040-…}?q=…`, is transparent to the base point and false, so **the list of this search result can be opened as before** — what is blocked is only opening an item of the results.

Do not use the transparent one for deciding the base point. It would accept a nested `search://search://shell://…`
(reachable by typing by hand), and a `search://…` that is not a parsing name would be handed to the shell.

#### Why a walk of the local FS cannot substitute

The substance of the Recycle Bin is an obfuscated name like `C:\$Recycle.Bin\{SID}\$R0AK2OO.txt`, and **the original name can be obtained only from the shell's
`SIGDN_PARENTRELATIVEFORUI`** (the measurement table of #1564). Even if you walk
`$Recycle.Bin` with the local FS, the target file cannot be found by name. This is why the Recycle Bin is treated as the only exception
in the shell namespace.

#### Conditions not accepted, and the reasons

All of them are made `AppError::SearchUnsupported` ("Cannot use this condition in the Recycle Bin")
inside `create`. **They do not fall to a recursive walk** — unlike the clouds, the Recycle Bin has no alternative way to collect.

| Condition | Reason |
| --- | --- |
| `content:` | A shell item has no read route (`open_read`) |
| `empty:folders` | "Substantively empty" cannot be decided without looking at the recursive composition underneath |

**Do not silently accept a condition whose answer cannot be produced.** `SearchMatcher` excludes "items for which satisfying the condition cannot
be confirmed", so accepting it would **always give 0 results** without even an error.

`after:` (`modified_since`) was in this table as of #1564 — because the shell's enumeration did not
return a modification time and `last_modified` was always `None`. In #1571 values began to be filled in from `PKEY_DateModified`, and
the very grounds for rejection disappeared, so it was moved to the accepted side. `the_matcher_keeps_items_that_carry_a_timestamp` in `shell_filesystem.rs`
pins the asymmetry "it stays if it has a time, and drops if it has none" in both directions, and this is the very grounds for the decision.

#### Restore and permanent deletion from result items

`SearchFileSystem` delegates `as_shell_actionable()` to the base FS, so items in the search results can also be
restored and permanently deleted by the same route as the Recycle Bin's list (`ShellActionFileSystem::restore_items` /
`ShellActionFileSystem::delete_recycle_bin_items`). The item's `path` is
`SIGDN_DESKTOPABSOLUTEPARSING` = the real path inside the Recycle Bin, in exactly the same form as when operating from the list.

The paths (the enabling conditions of menus and palette, the show/hide of the context menu) ride on the single
`VirtualPath::is_recycle_bin()`, which is transparent to the base point of `VirtualPath::Search`. **They cannot be decided from the item side**
(the real path is a local physical path `C:\$Recycle.Bin\…`, not a shell namespace), so there is no clue other than looking at the base point.

## Everything backend (#651)

If voidtools Everything is resident, it takes in advance the search of local folders from the NTFS index.
If the index cannot answer the base point or is absent, **the same `SearchFileSystem` falls back to a walk on the spot**
— the set of results does not change, only the speed does. The implementation is divided into `src/infrastructure/everything_search.rs`
(`EverythingIndex` / `EverythingSearchBackend`), `src/infrastructure/everything_search/ipc.rs`
(the IPC client), `syntax.rs` (the query mapping), and `coverage.rs` (the coverage decision of whether the index covers the whole base).

### Measurement of the route

The SDK's DLL (`Everything64.dll`) is not bundled with Everything itself, and the HTTP server is also
disabled by default, so the only route that can talk to the resident `Everything.exe` is **QUERY2 over `WM_COPYDATA`**
(measured on the development machine 2026-09-14). It builds the protocol (`Everything_IPC.h`) directly without adding a dependency.

The round trip is completed on the enumeration worker's thread. It creates a message-only window (`HWND_MESSAGE`) on its own thread,
puts it in the request, and Everything sends the result back to that window with `WM_COPYDATA` — the reply arrives by
`SendMessage`, so the receiving side must be running a message pump
(`ReplyWindow::query` runs `PeekMessageW` while watching the deadline and cancellation). If it were run on the UI thread, then while waiting for the reply
it would also handle unrelated messages such as painting and input.

Any process on the desktop can send the reply window a `WM_COPYDATA`, so the window takes only the reply the outstanding request
waits for (#3283): its `dwData` must be the random id drawn for that request (put in `reply_copydata_message`; Everything returns
it zero-extended), and its `wParam` must be Everything's IPC window (Everything passes the same `HWND` that `FindWindowW` returns;
both measured on 1.4.1.1032, 2026-11-28). Anything else, and anything with no request outstanding, is dropped as if it never came,
and the wait goes on for the genuine reply. The `wParam` is chosen by the sender and only drops stray messages; the id, which is
not visible from outside, is what keeps a fake reply out. It is only 32 bits (the header holds a DWORD), so a sender that keeps
trying values within one deadline still has a small chance per request. A wrong guess deliberately does not end the wait: that
would let a single message turn every result page into a search error (`PAGE_DEADLINE`, then `search-everything-no-reply`).

### Division of `supports` and `covers`

The decision is split into two stages because the threads that call them differ.

- **`EverythingSearchBackend::supports`** (the UI thread, the registry's first match) is a **static** decision that looks only at
  "an absolute local base" ∧ "`EverythingIndex::supports_query` is true", and does not touch the external process. It does not look at the settings switch either
  (`SearchStrategy::Index` below).
- **`EverythingIndex::covers`** (called only from the enumeration worker, `SearchFileSystem::list_directory`)
  queries for one item, with a 3-second deadline, the same `"<base>\"` that would be placed at the head of the search string, and
  if even one is returned regards it as "the index has the base point". If Everything is absent, the location is outside the index (by default network drives), or the deadline is exceeded, the result is false = fall to a walk.
- **Having one item is not enough.** If only a **part** of the base is in the index, the index does not return that part, and
  the later re-matching cannot recover what is not there (the review point of PR#2096). IPC 1.4 has no means to ask "is this path
  in the index?", so `coverage.rs` reads Everything's own settings (`Everything.ini`)
  and confirms **coverage of the whole base** from two directions:
  - **The index range**: it assembles the "roots that go into the index" from the list of volumes (`ntfs_volume_paths` / `_roots` / `_includes` /
    `_include_onlys`, and `refs_` likewise) and the folder index (`folders`),
    and if no root contains the whole base, it is not covered (`D:\share` when only `D:\share\public` is
    indexed). A volume that has include-only is treated as out of range.
  - **Exclusions**: if there is any of hidden/system exclusion, file name pattern exclusion/limitation, or an excluded folder that overlaps the base (inside, an ancestor, or
    containing a wildcard), it is not covered.
  The location of the settings file is decided first by `-config <ini>` in the **command line** of the IPC window's process (read from the PEB), and
  if there is none, by `app_data` in the `Everything.ini` next to the executable, which determines whether it is the `%APPDATA%` side or
  portable (a switch can begin with either `-` or `/`). When neither the command line nor the settings
  file can be read, it falls to a walk — assuming defaults and accepting would silently drop results only in setups that have `-config` or exclusions. For a quoted comma list (`"a","b"`),
  **a `,` inside the quotes is not a separator** (splitting a folder name such as `C:\foo,bar` would miss an overlap).
- **Only 1.4.x is accepted.** For 1.5 alpha, the settings are `Everything-1.5a.ini` with different key spellings, and
  coverage cannot be proven. The default window (`…_(1.5a)`) is not looked up, and when `alpha_instance=0` exposes the same window as 1.4,
  it is rejected by the `WM_USER` version query (`is_supported_version`).

### How `SearchStrategy::Index` falls

It is implemented as one of the strategies of `SearchFileSystem` (`SearchStrategy::Index { index, toggle }`).

- **The settings switch is looked at at every enumeration, and only here.** A search FS stays alive in a tab and is re-enumerated (F5, redisplaying
  the tab), so if looked at in `supports` (at creation), that tab keeps using the
  index even if the setting is turned off after opening (the review point of PR#2096). Conversely, if also looked at in `supports`, a
  tab opened while off would be fixed with the walk backend's FS and would not use the index even when turned back on. A single place at enumeration time
  takes effect on existing tabs in both directions. If switched off, it goes to `walk` without asking the index.
- `covers` is false → **the same `SearchFileSystem` switches as it is to `walk`** (the same recursive
  walk as the default backend). The caller cannot tell the difference, and the results do not change.
- Communication was interrupted while making the index answer (`EverythingIndex::search` returns `Err`)
  → **it does not fall to a walk.** Rows have already been flowed, so switching to a walk would duplicate them.
  Instead it is shown as an error of the search itself (`search-everything-no-reply`).

### Query mapping

The mapping was settled on 2026-09-14 by throwing queries by IPC directly at the development machine's Everything 1.4.1.1032
(the same table as the module doc of `syntax.rs`). The mapping of masks was additionally measured on 2026-09-22:

| Condition | Everything syntax | Basis |
| --- | --- | --- |
| Under the base | `"C:\base\"` (a quoted path with a trailing `\`) | A term containing `\` is matched against the full path, and the trailing `\` rejects `C:\base2\` |
| Partial match of the name | `"term"` | Inside quotes, `\|` `!` `:` `<` `>` `.` are **all literal** |
| Wildcard mask of the name | `"*.docx"` | Even inside quotes `*` / `?` are wildcards and **match the whole name** = the same as `NameMatcher`'s mask (`"*.rs"` 711 items = the same number as the walk, `?` is one code point, and case-insensitivity covers non-ASCII too. Measured 2026-09-22) |
| `type:<group>` | `ext:a;b;c` | Multiple extensions separated by `;` |
| `type:folder` / `type:file` | `folder:` / `file:` | |
| `after:YYYY-MM-DD` | `dm:>=YYYY-MM-DD` | From 0:00 local time (the same as `SearchMatcher`) |

`size:` / `before:` / `attr:` (#1356) are not sent to the index. The hits the index returns already carry size, modification time and
attributes, so `SearchMatcher::matches` narrows them in `SearchFileSystem`'s later-stage matching (`ItemFilter`)
— the form where **the index returns a superset and the narrowing is left to the later stage** (the same division as `tag:`).

`tag:` (#1319) is also not sent to the index, and `supports_query` does not refuse it (`syntax.rs`). The assignment table is in the local
`tags.toml`, and in both the walk and the index `SearchFileSystem` itself narrows at the later stage with the same predicate (`ItemFilter`)
(the convention of #1319). The metadata conditions (`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`,
#2572) are the same: `ItemFilter::matches` → `metadata_matches` reads the real file and matches at the later stage
(not sent to Everything or to server search).

### Conditions not accepted, and the reasons

When `EverythingIndex::supports_query` returns false, the registry moves on to the next backend (the recursive walk)
— it does not silently drop a condition and pretend that it "matched".

| Condition | Reason |
| --- | --- |
| A mask (a term containing `*` / `?`) that contains `;` or `[` | Both are literal inside quotes (`"*.rs;*.ftl"` 0 items and `"[s]earch_query.rs"` 0 items were measured), and the answer differs from `NameMatcher`'s OR / character set |
| A regular expression term (`m/…/`) | Everything's regular expression mode has a different dialect (the `regex:` prefix, and the syntax does not match the `regex` crate), so the answer does not line up with the walk's `regex` crate (#1444) |
| A term with whitespace before or after | `NameMatcher::parse` trims, but Everything's quoted phrase reads whitespace as literal, so it is not a superset |
| A term containing `"` | It would close the quote (it is also a character that cannot be placed in a Windows file name) |
| A raw extension of `type:` containing `;` `\|` `!` `<` `>` `"` `*` `?` `:` whitespace `\` | The value of `ext:` cannot be protected with quotes, and `;` is read as the separator of multiple extensions (`type:foo;bar` → "`foo` or `bar`", and an `x.foo;bar` that would match in a walk does not come as a candidate) |
| `content:` | Everything 1.4's `content:` is a real read rather than an index, and is no faster than a walk |
| `empty:folders` | "Substantively empty" cannot be decided without looking at the recursive composition underneath, and it is not in the index |

`tag:` is not in this table (`supports_query` does not refuse it, and it is narrowed at the later stage by `ItemFilter`. The paragraph at the end of "Query mapping" above).

### Pitfalls found by measurement

- **An item directly under a drive returns `PATH` as `C:` (without `\`).** `Path::join` would make it
  `C:pagefile.sys` (a drive-relative path), so request `FULL_PATH_AND_NAME` and use
  that.
- **Since #2217, the search term also reads masks, so it is now the same meaning = answered by the index.**
  Only `;` and `[` go to the walk (the table above).
- **Even an index with `index_attributes=0` returns `ATTRIBUTES` / `DATE_CREATED`** (Everything picks them up from
  disk. +0.3 seconds for 20000 items). Attributes and creation time are usable regardless of the index settings.
- **An item that was just moved or deleted is still returned for about 1 to 2 seconds**, with
  `0xFFFFFFFFFFFFFFFF` (unknown) as `DATE_CREATED`, and as `SIZE` for a folder; `DATE_MODIFIED` keeps its
  value. `filetime_to_system_time` turns such a date into "no date" (#3407). The size is passed through: the
  size of a folder is neither shown nor added up, so it only affects the order by size until the row goes away.
- **Right after `subst`, Everything is indexing the new volume and replies are several seconds late**
  (7 seconds measured). The deadline of `covers` (3 seconds) just falls to a walk if it cannot wait it out here, so
  it is kept short to cut the situation where "walking is faster than waiting for Everything".

### Settings

It is switched with `[search] everything` (`SearchConfig::is_everything_enabled`, unset means enabled).
The shared switch is `SearchIndexToggle` (a handle of `Arc<AtomicBool>`), carried around via
`CloudFileSystems::everything_search()` / `set_everything_search_enabled()`.
The writers are two places: at startup (`SharedServices::new` in `shared_services.rs`; since #798, multiple windows share the same store) and when settings are applied
(`on_settings_changed` in `main_window/app_messages.rs`) — the same form as `ExportFormatCell`
(the export format of Google native formats), which only swaps the contents of the switch, so
there is no need to rebuild a per-tab registry (the reader is a single place at the enumeration of `SearchStrategy::Index`, and it takes effect on tabs that remain open too).
The settings dialog is "Search > Index"
(`panel_search.rs`), and it also shows the version of the resident Everything (`probe_version()`).

### Tests

`live_everything_answers_for_the_repo_source_tree` in `src/infrastructure/everything_search/tests.rs` is
a test in the running application that actually queries the resident Everything, and since CI has no Everything it carries `#[ignore]`
(only the development machine runs it, with `cargo test -- --ignored`).

## Steps to add a new backend

Everything (#651) was plugged in by this procedure. When the index is not an FS, you can also choose the form of implementing `SearchIndex` and putting it on
`SearchFileSystem::with_index` ([the section above](#everything-backend-651)).
This is for backends that replace the search engine itself, and an extension that merely adds a condition to the existing walk, like content search (#800), is handled
by adding a condition to `SearchQuery` (see [content search](#content-search-content-800)).

### 1. Implement the backend

Implement `SearchBackendProvider`. Declare the supported base and query conditions with `supports`, and
return the search results' `FileSystem` from `create`.

```rust
struct MyBackend { /* specific handles, etc. */ }

impl SearchBackendProvider for MyBackend {
    fn supports(&self, base: &VirtualPath, query: &SearchQuery) -> bool {
        // Example: accept only for a local base and conditions this backend can handle
        matches!(base, VirtualPath::Physical(p) if p.is_absolute())
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        // Create and return the corresponding search-result FileSystem
    }
}
```

### 2. Register it in the registry (one line)

Add it to the vector in `build_search_backends()` (`src/infrastructure/search_filesystem.rs`).
**Put more specific backends before the default (`RecursiveWalkSearchBackend`).** The actual registration order
([`RecycleBinSearchBackend`](#recycle-bin-based-backend),
[`EverythingSearchBackend`](#everything-backend-651), `CloudSearchBackend`,
[`ConnectionSearchBackend`](#connection-based-backends), and
`RecursiveWalkSearchBackend`):

```rust
pub fn build_search_backends(
    local_fs: Arc<dyn FileSystem>,
    base_resolver: Arc<dyn LocationFileSystemResolver>,
    tags: Arc<dyn TagStoreSource>,
    everything: SearchIndexToggle,
) -> Vec<Arc<dyn SearchBackendProvider>> {
    vec![
        Arc::new(RecycleBinSearchBackend::new(base_resolver.clone(), tags.clone())),
        Arc::new(EverythingSearchBackend::new(
            Arc::new(EverythingIndex),
            local_fs.clone(),
            tags.clone(),
            everything,
        )), // ← Everything went in this way (#651. Specific ones go first)
        Arc::new(CloudSearchBackend::new(base_resolver.clone(), tags.clone())),
        Arc::new(ConnectionSearchBackend::new(base_resolver, tags.clone())),
        Arc::new(RecursiveWalkSearchBackend::new(local_fs, tags)),
    ]
}
```

If all you need is an FS that can read the base location, use `LocationFileSystemResolver` (the cloud's lazy creation and authentication are held
beyond it). The three backends Cloud / Connection / RecycleBin hold
`resolver: Arc<dyn LocationFileSystemResolver>`. If you need other dependencies, add arguments to `build_search_backends()` and
pass them from the caller (`build_scheme_providers`, `scheme_provider.rs`).

**Assemble the search provider after the other providers are in place.** `build_scheme_providers` lines up
everything other than search first, passes that list as a `SchemeLocationResolver` to both `SearchSchemeProvider` and
tag aggregation (`TagQuerySchemeProvider`), and also returns it to the router. Search and tag aggregation are not included in the list,
so the resolution of the base does not become circular (a `search://` base never becomes
`search://` either — the address bar's re-search inherits the base).

### 3. Put the location on result items

The `FileSystem` that returns search results puts, in each item's `FileItem.relative_dir`, **the relative display path of the folder of the location as seen from the search
origin** (`None` for directly under the origin). The "Location" column (#653 / #1303) looks only at this value.
Forgetting to fill it still type-checks and the column just becomes blank on every row, so it is hard to notice.

A backend that uses `SearchFileSystem` **passes the base point `VirtualPath` as is**. Both the separator and
the origin of the walk (in FS boundary form) are derived from that value by the constructor — deriving from the same material twice
makes it easy to forget to update only one (#1645 / #1774).

### 4. Write tests

Verify the capability boundary of `supports` (supported/unsupported bases and conditions) and that `create` returns the
expected `FileSystem`. The default backend's tests (`recursive_walk_backend_*`) are the template. For the location,
`results_carry_their_location_relative_to_the_base` /
`flat_id_cloud_results_carry_their_location` are the templates.

## Steps to add server-side search to a new FS

When growing a search endpoint on an existing FS, do not add a backend.

1. Implement `SearchableFileSystem` and expose it with `FileSystem::as_searchable()`.
   Those under `RestCloudFileSystem<P>` (Dropbox / Box / Google Drive) have this done already, so
   you only need to implement the provider's `supports_search` / `search_page`.
2. For tests, use `mockito` and pin down even that **the query is correctly mapped into the request URL / body**. If you look at only the response side,
   dropping the parameter that limits to a subtree still passes green because "the results happened to be the same". The same goes for the continuation of paging and the cutoff condition,
   which you confirm with a response that declares remaining items.
3. Confirmation with a real account is needed separately. A mock can pin down only "the form we send", and it cannot tell
   whether the service accepts that syntax, nor **what is in the response**. In #1301, when we implemented on the premise that
   `parentReference.path` is returned, only SharePoint did not return it, and it became 0 for all items while staying
   `200 OK`. You cannot notice by looking only at the status and count, so
   in the first connectivity check look **at the raw body of the response**.

### What the in-app verification can and cannot tell

If you open search results with startup tab restoration (writing `search://…` in `left_tabs` of `config.toml`),
**`AppError::SearchUnsupported` does not become a toast but a 0-item display of "No items match your search"**.
With this procedure you cannot confirm the notification for conditions the backend does not accept (such as a cloud's `content:`). This is the behavior of startup restoration, not limited to search, and
it looks the same for a base that cannot be walked (a relative path). The notification itself appears on the route of searching from the address bar.

## Compatibility with the current specification

The default `RecursiveWalkSearchBackend` has the same behavior as the `SearchFileSystem` that `SearchSchemeProvider` used to create directly,
and the old "fixed to absolute local" decision was moved to this backend's `supports`. There is no regression in the behavior of search by name / `type` / `modified_since` (local base).
