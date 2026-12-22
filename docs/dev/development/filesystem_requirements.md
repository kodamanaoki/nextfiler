# Minimum Requirements for a New FileSystem Implementation and a Foundation Selection Guide

When you add a **new kind of file system** to NextFiler (a cloud, a connection-based protocol, a pseudo root, and so on), this document gives
the **minimum requirements checklist** and the **decision flow for which common foundation to build it on**.

- For the concrete steps to add a cloud (HTTP), see
  [`cloud_storage_providers.md`](cloud_storage_providers.md) (this document is the higher-level decision guide).
- To add an archive format, see [`archive_providers.md`](archive_providers.md).

---

## 1. Which foundation to build on (decision flow)

A new FS first considers whether it can ride on an existing **generic foundation**. If it can, you only "plug in a provider (a trait implementation)"
to get `FileSystem` / `WritableFileSystem`, and you can reuse the common body for enumeration, progress, cancel, error formatting and so on.
Only if it fits none of the three foundations do you implement `FileSystem` from scratch.

```text
You want to add a new storage/protocol
│
├─ Is it HTTP-based?
│   ├─ Yes ─ Is it OAuth + stateless REST (count-based sequential delete/copy/move and
│   │        cursor / offset / pageToken paging)?
│   │        ├─ Yes → ① RestCloudFileSystem<P> + trait CloudProvider
│   │        │         (e.g. Dropbox / Box / Google Drive)
│   │        └─ Is it Microsoft Graph (root:/{path}, 202 + monitor polling)?
│   │            └─ Yes → ② GraphFileSystem<P> + trait GraphProvider
│   │                      (e.g. OneDrive / SharePoint)
│   │        * WebDAV (PROPFIND/XML multistatus) is HTTP, but its structure differs from REST-JSON/cursor and
│   │           it does not ride on ① or ② → implement FileSystem directly (see the mapping in §4).
│   │        * S3 (SigV4 signatures + XML) likewise. Its authentication is a per-request signature, which does not fit ①'s
│   │           "one token per operation" → implement FileSystem directly (§4).
│   │        * Seafile (Web API + fixed token) likewise. It is not OAuth, and because on a conflict the
│   │           server silently renames, the FS holds the pre-check → direct implementation (§4).
│   │        * MEGA (its own API + end-to-end encryption) likewise. Names and contents are decrypted on the client,
│   │           and it has to hold the whole tree, so it does not ride on ① or ② → direct implementation (§4).
│   └─ No ── Is it a stateful connection-based protocol (needs session establishment, keeping the connection, reconnecting)?
│            └─ Yes → ③ ConnectionFileSystem<P> + trait ConnectionProvider
│                      (e.g. SFTP / FTP and FTPS. Even if it is not a network, a device API
│                        used by opening a session fits — WPD (MTP/PTP), §4)
│
└─ It fits none of the generic foundations
   (synthetic/pseudo roots, archives, delegation to the OS, etc.)
   → implement FileSystem directly (satisfying the minimum requirements of §3)
      e.g. SectionRootFileSystem / ArchiveFileSystem (a ZIP that is a physical archive also returns `as_writable`.
          Write batches and `backing_file`, #1477. §3.2 / §3.4) / LocalFileSystem /
          ShellFileSystem / SmbConnectionManager (delegates to the OS's UNC mount)
```

### Summary of the three generic foundations

| Foundation | trait | Location | Suitable protocols | Characteristics |
|------|-------|------|------------------|------|
| ① `RestCloudFileSystem<P>` | `CloudProvider` | `infrastructure/rest_cloud_filesystem.rs` | Dropbox / Box / Google Drive | OAuth + stateless HTTP. Bridges async (reqwest) to synchronous with `block_on_async`. Cursor paging. |
| ② `GraphFileSystem<P>` | `GraphProvider` | `infrastructure/graph_filesystem.rs` | OneDrive / SharePoint | Microsoft Graph twin. 202 + monitor polling. |
| ③ `ConnectionFileSystem<P>` | `ConnectionProvider` | `infrastructure/connection_filesystem.rs` | SFTP / FTP and FTPS / WPD | Stateful connection. Shares session/pool/reconnect/timeout handling. **Synchronous implementation** (no tokio needed). |

> **SMB is an exception that does not ride on a foundation**: SMB delegates file operations to `LocalFileSystem` through Windows' UNC mount
> (`WNetAddConnection2W`), so it is a different thing from ③, which speaks the protocol in user space. Only connection management is handled by
> `SmbConnectionManager`.

---

## 2. Overview of the `FileSystem` / `WritableFileSystem` traits

See `src/domain/file_system.rs`. `FileSystem` is the **read side** of a path, and `WritableFileSystem` is the
**change side**; a writable FS returns the latter from `as_writable()`.

---

## 3. Minimum requirements checklist (when implementing `FileSystem` directly)

When building on a generic foundation, the provider trait side (the table in §1) takes over most of this, so this is
the list of required items for when you **implement from scratch without riding on a foundation**.

### 3.1 Required methods (no default implementation = must implement)

| Method | Role | Minimum implementation |
|----------|------|--------------|
| `list_directory(path, sink, cancel)` | Directory enumeration | Pass the items obtained to `sink.push_batch()` in one or more batches. When `cancel` is set, it may return `Err(AppError::OperationCancelled)`. |
| `exists(path)` | Existence check | Return a boolean (it may be substituted by the success or failure of `get_item`). **An FS that has a failure type (one involving communication or authentication) also overrides `try_exists`**, passing the `Result` of `get_item` / `stat` through `exists_from_lookup` so that only `PathNotFound` becomes `Ok(false)` and anything else becomes `Err` (`exists` is the `unwrap_or(false)` of that, #2139). The default `try_exists` wraps `exists` in `Ok`, so a failure turns into "certainly absent" and becomes the basis for permanent deletion in tag cleanup. |
| `list_drives()` | Drive list | `Ok(vec![])` if there is no such concept. |
| `get_item(path)` | Metadata of a single item | Return a `FileItem` (name/path/file_type/size/last_modified/attributes). |

**The creation time (`FileItem::created`, #1500) is optional.** It is attached with a later `with_created()` rather than as an argument of `FileItem::new`, so an FS that cannot supply it **need write nothing**
(`None` is the default, and the "Created" column becomes `----`).

The condition for attaching it is "the cost of enumeration does not visibly increase", and **the judgment is made by measurement**. The local FS already has
`WIN32_FIND_DATAW.ftCreationTime` in hand, at zero additional cost. `ShellFileSystem` adds one `GetValue` to the property store it has already opened, but in a
`list_directory` of 547 items it went from 19.30ms to 19.34ms (buried in the run-to-run variation of 19.3 to 21.4ms; measured 2026-08-17). Conversely, **you must not add
a per-item round trip or API call just to attach it** — the column is hidden by default, so there are more folders where the cost paid is
used by no one.

Cloud FSes (#1748) **only add one field to a request they were already sending**, so they satisfy this condition. For Graph (OneDrive / SharePoint), `createdDateTime` is a default property of a driveItem and
`$select` is not attached, so the request does not even grow. Google Drive adds `createdTime` to `fields=`, Box adds `created_at` to
`fields=`, and WebDAV adds `DAV:creationdate` to the requested properties of PROPFIND.
The number of round trips does not change in any of them.

**For an FS that does not supply it, also write the reason it was decided so.** "Not implemented yet" and "no such concept"
both make the column `----`, so they cannot be told apart from the code alone.

| FS | Creation time | Reason |
| --- | --- | --- |
| Local / SMB | ✅ | `WIN32_FIND_DATAW.ftCreationTime` (zero additional I/O) |
| Shell namespace | ✅ | `PKEY_DateCreated` of the property store that is already open |
| OneDrive / SharePoint | ✅ | `createdDateTime` (a default property of a driveItem) |
| Google Drive | ✅ | `createdTime` |
| Box | ✅ | `created_at` (not `content_created_at`; that one is a self-declaration and optional) |
| WebDAV | ✅ | `DAV:creationdate` (an **optional** property of RFC 4918. A server that does not support it returns it in a 404 propstat, so `None`. **Some servers fill in the Unix epoch** — Nextcloud 33 does this for collections, and unless it is discarded as a sentinel every folder is displayed as "1970/01/01") |
| S3 | ❌ | An object has no concept of creation time (only `LastModified`) |
| Seafile | ❌ | The listing and detail of the Web API return only `mtime` |
| MEGA | ✅ | The `ts` of an `f` node (the time the node was created). The modification time is the attribute `c` if present, otherwise `ts` |
| SFTP / FTP | ❌ | POSIX has no creation time |
| Archives | ❌ | Most formats do not store it (`ArchiveEntry` does not have it either) |
| Dropbox | ❌ | There is no equivalent item in the metadata (`client_modified` is **the client-side modification time**, not the creation time) |

**`FileItem::attributes` is a set of Win32 `FILE_ATTRIBUTE_*` bits.** An FS with no equivalent concept puts 0.
**Do not attach an FS-specific flag raw.** The shell's `SFGAO_*` has colliding bit values, such as
`SFGAO_CANMOVE == FILE_ATTRIBUTE_HIDDEN == 0x2`, and attaching it raw makes `FileItem::is_hidden()` / `is_reparse_point()` misjudge. In fact, because `ShellFileSystem` attached SFGAO
as is, every item in the Recycle Bin was judged to be a "hidden file", and with the hidden-files-off filter (#835) the list always had 0 items (#1564). Conversion is the responsibility of each FS implementation.

**An FS that takes the real attributes from another route collides with the namespace side's answer** (#1571). Such an FS must not
attach the real attributes as they are: which bits come from the namespace side and which from the real attributes is decided per FS. For
`ShellFileSystem`, see [Shell Namespace](../specs/filesystem/shell.md) §5.

### 3.2 Methods with defaults that are often overridden

- `open_read(path)` — a read stream. The default is an `Unsupported` error. **Required if it can be read.**
- `open_read_bounded(path, limit, cancel)` — a read stream up to the first `limit` bytes (#1091). The default is
  `open_read()` + `take(limit)`, and **an FS that returns a lazy stream can leave it as is** (if dropped midway,
  no further transfer happens). `cancel` is an entry point for delivering it to an FS whose reader can be stopped (#2108) — an archive passes it to
  `ArchiveProvider::read_entry_bounded()` to make it take effect on the wait for resumption after a transient NAS error and on the
  entry boundaries of tar families, and if the provider's failure occurred after cancellation it is folded into `OperationCancelled`
  (the same rule as `list_directory`). The default implementation does not look at the token. Overriding is needed in two kinds of cases:
  - **An FS whose `open_read()` builds the whole entity before returning** — `ArchiveFileSystem` expands the entire entry into a `Vec<u8>` with
    `ArchiveProvider::read_entry()` and then returns a `Cursor`, so truncating on the reading side
    is too late once it comes back. Delegate to `ArchiveProvider::read_entry_bounded()` to limit the amount extracted itself.
  - **An FS that delegates `open_read()` to another FS** — if it delegates like `SearchFileSystem`,
    forward `open_read_bounded()` to the same party too, together with `cancel`. With the default, the delegate's override is not called and the defense is
    silently disabled.

  A pre-guard of the "look at the size first and then read" form is not enough. `FileItem::size` is a **declared value** from the FS and
  does not guarantee an upper bound on the number of bytes that can actually be read (zip reads to the end without looking at the header's declaration, the ISIZE of `.gz` is
  modulo 2^32, and the enumerated size of single-file compression `.bz2` / `.xz` / `.zst` / `.lz4` is `0`). Callers that need only the first N bytes
  (preview, link file resolution, content search) must always use this entry point.
- `read_many_bounded(paths, limit, cancel, on_entry)` — reads multiple paths together, the first `limit` bytes of each, and
  delivers them one at a time to `on_entry(index, result)` (#2636; exactly once for each index, in any order). The default is a repetition of
  `open_read_bounded()` read to the end for each item. `ArchiveFileSystem` delegates to `ArchiveProvider::read_entries_bounded()`
  and decodes a solid 7z in one pass (one at a time would be O(N²) for N items). It is used for thumbnails of images inside archives
  (`ArchiveReadCoordinator` in `thumbnail.rs`). **An FS that delegates to another FS is correct even without forwarding** — the default implementation calls its own
  `open_read_bounded()`, so that side's forwarding takes effect as is.
- **There are three more read entry points that an FS that delegates `open_read()` to another FS (such as `SearchFileSystem`) should forward, just like `open_read_bounded()`.**
  The defaults of all of them are the equivalent of `open_read()`, and if not forwarded the delegate's override is not called and they are silently
  disabled.
  - `open_read_for_verify(path)` (#1387) — in post-copy verification, the entry point that rereads the destination just written. An FS that can
    bypass the cache (local) overrides it.
  - `open_read_with_password(path, source)` (#2187) — a version that can open while procuring the key of an encrypted archive. Asking is allowed only on routes
    the user started explicitly (copy / move jobs), and the preview, content search and nested entry do not call it.
    If not forwarded, only copies sourced from search results or the tag list would stop asking for the key.
  - `file_identity(path)` — the identifier of the entity (the volume serial number and FileId). `None` if it cannot be obtained
    (`None` does not mean "a different thing"). It opens a handle, so do not call it from the UI thread.
- `preserves_listing_order()` — `true` when you want to fix the display order in a synthetic listing.
- `name_equivalence()` — how far the FS regards names as identical (#970 / #1162). `NameEquivalence::Exact` if path case is distinguished.
  The default is `IgnoreCase` (the behavior of the Windows local FS). Conflict detection in batch rename switches the key normalization by
  this declaration, so servers that distinguish case (`sftp://` / `ftp://` / `webdav://`) must
  declare it. Archives (`ArchiveFileSystem`, #1477) are also `Exact` (because the provider's matching is exact). If you forget to declare it, `readme.txt` → `README.TXT` is mistaken for "a rename to itself" and a conflict with an existing
  file cannot be detected (depending on the server, it silently becomes an overwrite). OneDrive / SharePoint /
  Dropbox can stay at the default. Box does not distinguish diacritics as well as case, so it is `IgnoreCaseAndAccents`
  (#1162). Google Drive allows same-named items to coexist, so it cannot be handled by a path key, and it is the domain of capability-based unique name resolution
  (`resolve_existing`), hence `Exact`.
  **Do not tilt too far to the coarse side**: if folded coarser than reality, different things are read as conflicting, and a cloud transfer's overwrite
  deletes an unrelated file. A declaration that is too fine just stops with a 409 and no entity is lost.
- `name_equivalence_in(dir, names)` — the rule for the names directly under `dir` (#3386). `names` is its listing, usable as evidence only when the rule cannot be read. The default returns `name_equivalence()`. Override it only when
  the rule can differ between folders of one FS (`LocalFileSystem`: the case-sensitive attribute of NTFS, and WSL shares; otherwise it answers `IgnoreCaseAsWindows`, where `path_identity::same_name` and not the key decides, #3391). **A wrapper FS forwards it**
  to the FS it wraps. It is called on the UI thread, so do not wait for the network in it.
- `get_display_name(path)` — the display name of this location (the tab caption). The default is
  `Path::file_name()`, and **only an FS where the last segment of the boundary path can be shown as is** may
  leave the default. Overriding is needed in two kinds of cases:
  - **An FS that has a name you cannot tell from the path** — the shell (the COM-derived `Recycle Bin`), search
    (`Search: report type:image`), tag aggregation (the tag name held by the definition table), Seafile (a library `/<repo_id>` is
    the library name. It answers only when it has been noted, and otherwise `None`), and MEGA (the segments are always node handles,
    so the name is looked up from the already fetched tree. The root is the sign-in name. If not yet fetched, the handle as is).
    Pseudo roots (OneDrive / SharePoint / section headings / the host name of a server share) and local
    (the localized names of known folders, #2320) also override it. Archives also override it, but what they return is the same last
    segment as the default. The exhaustive list of FSes that override is the grep of `fn get_display_name`.
  - **An FS where the spelling of the boundary path is not the display name** — URL-based clouds (segments are percent-encoded)
    and flat-ID clouds (what `to_fs_path()` returns is the bare id). In this case
    **return `None`**. The caller (`Navigator::get_display_name`) looks for a name in the order
    `FS → VirtualPath::file_name() → address_bar_path()`, so `None` falls to the domain side's decoded spelling / segment display name.
    If left at the default here, only the tab becomes `%E6%97%A5%E6%9C%AC%E8%AA%9E` (#1791. Both the REST and Graph foundations have already declared it,
    so a new service riding on them need do nothing). **Do not go around adding branches by service name to the caller** —
    an allowlist will always miss the next service.
- `parent(path)` / `canonicalize_path(path)` / `resolve_canonical_path(path)` — as needed.
- `resolve_virtual_path(path)` — **only for an FS whose location representation has no ancestors** (the default passes through).
  Flat-ID clouds (`gdrive://{id}` / `box://{id}`) are this, and it fills in a chain **up to the root** for a single-segment path with the API. `go_up()` and the "Location" column of tag aggregation (#1778)
  share this one entry point. **Do not return a partial chain** — an absolute location that starts midway becomes self-consistent
  and the matching on the receiving side cannot notice it. If it cannot be completed, return the input as is and fall back to blank.
- `unresolved_cause()` — **a new FS does not implement it** (default `None`). Only
  `UnresolvedFileSystem` implements it, to announce that it is a stand-in for "a location not yet resolved"
  (#1802). A tab always holds some `FileSystem`, so the original defect was that a cloud / connection-based tab restored before sign-in or connection was
  **filled with the local FS** — only that tab had its name become the spelling of
  the boundary path, and enumeration and transfer received the URL as a local path and gave "Invalid file name".
  `Navigator::prepare_refresh` uses this as the sole basis to look up the FS again, so after sign-in
  it recovers on a tab switch or re-enumeration. The stand-in's `exists` is `false` (for the use of unique name resolution asking "is it free?"), but `try_exists` is an `Err` with its reason (#2163) — the default
  `Ok(false)` violates the contract of "certainly absent". At present the consumers (tag cleanup goes through the resolver, and the discarding of Undo goes through the
  gate of `as_shell_actionable`) do not receive the stand-in, but once there is a consumer that pulls `try_exists` from a tab's `current_fs`, a tab that is not signed in becomes
  the basis for permanent deletion, so it is blocked in advance.
- `retire()` (#1593, default no-op) — **do not let this instance be used from now on**. Call it in the same place where the holder removes it from the cache.
  The `Arc<dyn FileSystem>` has already been handed out to tabs and running jobs, and removing it does not reach the recipients, so
  this is the only means of invalidating it including the recipients (subsequent operations fail with `AppError::FileSystemRetired`).
  **It is mandatory to implement for an FS that holds credentials or a session itself** (connection-based FSes, WebDAV, S3, Seafile, MEGA). A cloud FS
  has its credentials on the shared `AuthService` side and the token disappears at sign-out, so it does not implement it. A retired instance
  is not revived, and on reopening the holder creates a new instance from the saved profile.
- `resource_key(path)` (#1475) — the resource key that decides whether parallel execution is allowed. `None` means "the FS instance itself is the
  key" (the default for clouds / connection-based). **Only local and archives override it.**
- `backing_file()` (#1477) — the physical file on which this whole FS rests (the archive file for the archive FS of a physical archive).
  Default `None`. An archive FS is a separate instance per pane, and with pointer comparison (`is_same_filesystem`), even the same archive opened in
  two panes would be "different FSes", so `is_same_store` (which regards another instance with a matching `backing_file` as
  the same) is used to decide self-transfer and redundant transfer. `refuse_archive_self_move`, which refuses an archive's self-move
  (`application/job_manager/jobs.rs`), and the drag-and-drop decision (`domain/drop_target.rs`) read this entry point.
  A nested archive (a temporary copy) is `None`.
- `filesystem_location(path)` (#2299) — if the location corresponds to a real folder, its absolute path. If it does not,
  `None` (the shell's namespace root is also `None`).
- `namespace_parsing_name(path)` (#2416) — if `path` is an alias of a namespace location, the canonical parsing name (the shell's
  `shell:RecycleBinFolder` → `::{645FF040-…}` and the like). `None` if no normalization is needed.

### 3.3 Capability accessors (default `None` = unsupported)

- `as_writable()` → `Option<&dyn WritableFileSystem>` (`Some(self)` if it supports change operations)
- `as_compressible()` → compress/extract
- `as_shell_actionable()` → execute/properties via the OS shell
- `as_web_openable()` → providing a Web URL for external open (#857 / #858)
- `as_watchable()` → watching for external changes (#693)
- `as_searchable()` → a server-side search API (#1301). Returning `Some` makes the backend
  switch to a one-request search (otherwise a recursive walk of `list_directory`). The implementers are cloud FSes and `ShellFileSystem` (an FS that does not implement it, such as S3, falls back to a walk)
- `as_live_search()` → an entry point that makes a search result list follow the watch events of the origin folder (#2250). `SearchFileSystem` returns `Some` only when
  it is collecting results by walking, the base FS has `as_watchable()`, the condition is not empty, and it is not an empty-folder search (`empty:folders`)
- `as_exportable()` → **conversion export** of items that have no body bytes (#1874). `Some(self)` does not mean "always convert"; whether to convert is answered per item by `export_plan`. **Only copy and drag-and-drop / paste to outside look at it**; hash verification, file splitting and duplicate scanning call `open_read` directly

**If you delegate all of these to another FS instance, announce the base FS with `delegation_base()`**
(#1763). Identity decisions (`is_same_filesystem`) are answered by the address of the instance, so if you do not announce it,
you get the state "reading, writing and OS shell operations are all done by the base, yet it is a different FS from the base". The redundant (no-op)
guard, the refusal of moving into oneself or a descendant, the default move of drag and drop, and the dispatch of native transfer **all stop working
the moment that FS is made the source** — this actually happened with search results (`SearchFileSystem`). You need to announce only one level below yourself, and nesting is
peeled off completely by `is_same_filesystem`. Forgetting it fails `tests/filesystem_delegation_identity_test.rs`.

`as_shell_actionable()` and `as_web_openable()` are **the receivers of execution (Enter / double-click)**, and
`FileExecuteController::open_file_item` evaluates them against the active pane's FS in the order
shell capability → Web URL capability. An FS where both are `None` has its file fetched with `open_read` into a
temporary copy and opened from there (#2880, `RemoteOpenController`; the copy is read-only and
writing back is *Edit*), so implementing `open_read` is enough to be openable. The copy is marked
with the Mark of the Web zone that `fetched_copy_zone()` answers (#2896): the default is the
Internet zone, which is right for any remote origin; override it only when the origin has a mark
of its own to carry over (the archive FS answers with the mark of its physical archive, the local FS
with the file's own), and a wrapper FS delegates it to its base (the search FS to its base, the tag
view to each item's own FS). The same answer also marks every file the streaming copy
(`copy_one_item`) lands, through the destination's `WritableFileSystem::write_zone_identifier`
(#3213; the default does nothing, the local FS writes the `Zone.Identifier` stream) — so a wrapper
that forgets to delegate puts a false Internet mark on local files copied out of it. It is also the zone a drag or paste to another application
offers (`CFSTR_ZONEIDENTIFIER`, for the first entry only, #3259). An FS that the OS
shell cannot open directly and that wants the browser / Office to open it (clouds) implements
`as_web_openable()`; without it the file is fetched and opened instead.
`ExternalOpenUnavailable` is shown only when the URL cannot be prepared or the source FS of the row cannot be resolved.

**Before** this evaluation comes the resolution of the target of link files (`.lnk` / `.url`) (#1054 / #1055 /
#1062). Submission does not depend on the FS kind, and `ShortcutResolveJob` chooses the entry point of resolution with the same `as_shell_actionable()`:

| FS of the location | Entry point | How it reads |
| --- | --- | --- |
| Has shell capability (local / shell namespace / search) | `ShortcutResolver::resolve` | Passes the path as is to the shell API |
| No shell capability (cloud / WebDAV / S3 / Seafile / MEGA / FTP / SFTP / archive) | `ShortcutResolver::resolve_remote` | `open_read()` → a temporary file → the same interpretation |

Therefore **an FS that may hold link files must implement `get_item()` and `open_read()`**
(if it cannot be read or exceeds the limit, it becomes `Unresolved` and falls back to the conventional route in the table above, and is never left unresponsive).
The size limit is applied in two stages: **reject in advance by the size from `get_item()`** (a fast path that causes neither a download nor an extraction),
and in addition the actual read **passes the limit to `open_read_bounded()`** (#1091). The declared size can be
smaller than the real one (a zip with a lying header, the modulo of `.gz`'s ISIZE), and the former alone lets such a file through.
**Size 0 (a substitute value for "unknown"; single-file compression `.bz2` / `.xz` and the like are enumerated as `0`) is not rejected** —
the latter limits the amount extracted, so it is fine to go and read.

For a link file on a remote, **how the target is opened** also changes:

- If the target of a `.lnk` is a file → the link file itself cannot be passed to the shell, so the resolved local path is
  executed (`ShortcutTarget::LocalFile`; arguments and the working directory are lost)
- If the target of a `.url` is a general Web URL → the parsed URL is carried as `ShortcutTarget::WebUrl` and handed to the browser
  (if, as with local, the `.url` itself were left to the shell, the link file itself would open).
  Only `http` / `https` are passed directly

`WebOpenableFileSystem` has two methods by purpose (#858), because for some services the URL to give to desktop
Office and the URL to give to the browser are different things even for the same item:

| Method | Required | What it returns |
| --- | --- | --- |
| `browser_url(path)` | ✅ | The URL for displaying in the default browser |
| `document_url(path)` | Default `Err` | A **direct document link** for opening in desktop Office |

At run time, only when "the extension is an Office target and `document_url()` returns a direct link" is it wrapped in an Office URI
(`ms-excel:ofe|u|{url}` and the like), and otherwise `browser_url()` is handed to the browser. A service
without a direct link (Google Drive / Dropbox / Box) can leave `document_url()` at the default `Err`.

This dispatch is consolidated in `web_open_uri()` in `application/web_open.rs`. Both the in-pane execution
(`FileExecuteController::open_file_item`) and the case where the target of a `.url` is a file on a cloud
(`ShortcutResolveJob`, #1063) go through this function, so the way of opening does not diverge between routes.

The extension check (`office_uri::is_office_document`) is done **before** calling `document_url()`.
Some FSes need an API round trip to obtain the direct link, so do not make the UI thread wait on a call that is known to discard the result.

### 3.4 `WritableFileSystem` (if you return `Some` from `as_writable`)

Implement `create_dir_impl` / `create_file` / `rename` / `delete_items` / `copy_items` / `move_items` /
`duplicate_item` / `update_timestamps` / `set_attributes`
(`create_dir` is a provided method with a gate, and what you implement is `create_dir_impl`; see below).
`open_write` has a default implementation (`Unsupported`), so it is not required (an FS that can be written to implements it).
`requires_create_before_write` / `supports_native_transfer` / `resolve_existing` have
defaults, and id-based FSes and FSes without native transfer override them.

**The default of `supports_native_transfer` is `true`** (`WritableFileSystem`). The default of `ConnectionProvider::supports_native_transfer` in §4 is `false`, which is **the opposite**. A `WritableFileSystem` without
native transfer returns `false`, and sends even same-instance copy / move to
`cross_fs_copy_items` (streaming).

Declarations and entry points that have defaults and are overridden only by the FSes that need them (the exhaustive list is the definition of `WritableFileSystem`):

- `supports_exclusive_create()` (#1391 / #2627, default `false`) — a declaration that `create_file` **does not change an existing entity**.
  `true` only when it either returns `AlreadyExists` without touching the existing one, or can create and return a new entity separate from the existing one.
  The ones that declare it are Local / SFTP / WebDAV / S3 / Seafile / MEGA / Graph (OneDrive / SharePoint) / Box / Dropbox /
  Google Drive, and FTP and archives stay at the default `false` (all confirmed by grepping the implementations as of 2026-10). For an FS where it is false,
  processing that "cleans up only what it created as its own", such as checksum files, does not hold.
- `reports_landed_identity()` / `landed_identity(written)` (#2763, default `false` / `None`) — a declaration for an FS whose
  boundary-path segments are an identity (a node handle) rather than a display name, and an entry point to look up again the boundary path of the item that landed by writing.
  The job layer passes a new file to `open_write` as a composed path `parent/name`, but that form is not the key of a row in the listing.
  For streaming transfer to an FS where this is true (`copy_one_item`), the landing of a file is looked up again with `landed_identity` and
  put into the results (the apex and what is underneath), the landings underneath are also noted, and a failure of `create_dir` is propagated (a composed path cannot be a parent).
  `landed_identity` **does not communicate** (it looks up from the state at hand right after the write) and **does not look up by name**. Only
  MEGA declares it. Tag following builds the destination key from these results.
- `supports_permanent_delete()` (#862, default `false`) — whether permanent deletion that does not go through the Recycle Bin can be guaranteed.
  An FS where normal deletion goes to a server-side trash stays `false`.
- `supports_trash_restore()` / `restore_trashed(items: &[TrashedItem], names, ..)` (#2712 / #2713 / #2756, default
  `false` / unsupported error) — whether an item sent to the server-side trash by normal deletion can be returned to its original place by Undo. Only an FS that **can obtain
  the key to restore (`TrashedItem::trash`) from the result of sending to the trash** may declare it (Google Drive, Box,
  OneDrive Personal, Dropbox, MEGA. For OneDrive Business / SharePoint, `items/{id}/restore` gives 400 `notSupported`, so they restore via
  the site's recycleBin (Graph beta). Only a deletion for which the key could be obtained from the difference between the listings before and after the deletion can be undone, and if it cannot be obtained
  that deletion has no key = it cannot be undone. #2750. For a Dropbox folder, `files/restore` requires a rev and the contents cannot be enumerated after deletion, so
  the contents recorded before deletion are used as the key (#2751). A folder for which a record cannot be taken (too large, or enumeration failed) has no key).
  An FS that declares it has `delete_items` return `TrashedItem{src: original path, trash: key}` (the key is not necessarily the same as the original path.
  It is returned **only when all the items that could be deleted have a key**, and if even one lacks a key, there is no material). The `src` of `restore_trashed` is
  for checking the original location for a conflict before restoring, and the results (`TrashRestoreOutcome`) are returned **by key**. For a service that overwrites or
  renames on its own, if another item is there it stops with `AlreadyExists` without calling the restore.
  Permanent deletion (`delete_items_permanently`) is not put on this route.
  `can_move_to_trash(path)` (#1706, default true) is a declaration **per item**, and on local it makes false an item that cannot be sent to the Recycle Bin because of the shape of its name
  (a trailing period / space, a bare reserved device name), and also a path too long for the Recycle Bin
  (a full path of `MAX_PATH` (260) UTF-16 units or more on a location that has a Recycle Bin; the shell would delete it permanently and silently, #3048).
- `native_move_rewrites_data(srcs, dest)` (#2621, default `false`) — whether a native move is effectively
  "copy and delete". If true, a verified move goes the route "copy → verify → delete only the sources that matched".
  Local is true when any of the sources is on a different volume from the destination. When unsure, true (it only gets slower and the source is not lost).
- `rename_batch(items, intent, owner, cancel, progress)` (#2346) — the entry point for batch rename. The default runs the per-item
  `rename` sequentially and stops at the first failure (no automatic rollback).
- `set_attributes_masked(path, attributes, mask)` (#1464) — changes only the bits of `mask`. The default delegates to
  `set_attributes`. The value of `set_attributes` is the absolute value of all bits, and on local the difference of compressed `C` / encrypted `E`
  becomes real processing (decompression, decryption), so use this when writing from a value in the list or in a record.
- `open_overwrite_existing(path)` (#1369) — a write entry point that replaces only the contents of an existing file (does not create it and
  does not change attributes). The default is `open_write`.
- `begin_write_batch()` / `commit_write_batch()` (#1477) — a paired entry point that brackets the writes of one transfer job.
  The default does nothing. Only formats that rewrite the whole (archives) hold the writes in between provisionally and finalize them together at commit.
  A commit that is an `Err` has the contract that none of the provisional writes has been finalized, and the caller reverts the items it had reported as successes to failures.
  The self-transfer guard that uses `backing_file()` is in §3.2.
- Declarations and entry points for timestamps and zones (`timestamp_change_support` / `read_timestamps` /
  `supports_attribute_change` / `supports_zone_identifier_removal` / `remove_zone_identifier`) — the defaults are
  all unsupported. Do not list FS names in `timestamp_change_support` (#1862; the only table on the documentation side is §4.3 of
  `docs/dev/specs/ui/dialogs/properties.md`).

- **Creation and rename receive `(parent, name)`** (#1855). `create_dir(parent, name, owner)` /
  `create_file(parent_path, base_name, owner)` / `rename(target, new_name, owner)` /
  `resolve_existing(dir, name)` all take the name as a separate argument, and **the caller does not concatenate**.
  A form that concatenates and then splits back with `Path::file_name()` / `Path::parent()` **breaks on an FS where names can
  contain a separator** — Google Drive allows `/` and `\` in item names, so `a/b` splits into the name `b` and
  the parent "a nonexistent id". A path-based FS may `join_child` on the implementation side (`Path::join` for local).
  Whether to reject a name containing a separator is **decided by the server**, and it is not uniformly dropped at the entrance of the boundary.

- **The `name` of `create_dir` is not empty** (#1871). What you implement is `create_dir_impl`, and
  the provided method `create_dir` of the same name rejects an empty one with `InvalidPath` and then delegates (the same form as `resolve_context`, #1794). **Do not call `create_dir_impl` directly.** If an empty name is let through, the way it fails splits
  by FS, and S3 alone does not fail — `join_key` absorbs the empty name so that the marker's key is just `/` directly under a bucket and
  **the parent's own key** under a key, and the former leaves an entity named `/` while the
  latter adds nothing yet is reported as a success. Unlike a separator, **an empty name cannot exist in any FS**,
  so there is no room to leave the decision of whether to accept it to the server.

- `copy_items` / `move_items` return a `TransferDest` (the real destination and whether it overwrote) **per top-level item**.
  An FS that cannot capture the real destination (cloud / connection-based) returns an empty `Vec`, and the caller treats that as irreversible
  (not a target of Undo). `delete_items` likewise returns a `TrashedItem` (the path inside the trash).
- **The `dest_names` of `copy_items` / `move_items` are "the names to use at the destination"** (#1479). In the same order as `srcs`, and
  both `None` for the whole column (a call that does not rename) and `None` per element (this item keeps the source's name) give the conventional
  behavior. Only centralized copy / centralized move fill it in. Every element is guaranteed on the caller's side to
  satisfy `file_name::is_generatable_name`, so **the receiving side need not validate the names again**.
  It is stricter than `is_plain_child_name` — that one is about whether an already existing name can be pointed to as one level of the destination, but
  this one is about **creating a new name**, so it errs on the side of not producing spellings that Windows does not allow (`* ? " < > |`, control characters, trailing
  dots / spaces, reserved device names, and over 255 UTF-16 units). The decision for reserved names is
  shared with the local FS's input validation (`validate_new_file_name`) through `file_name::is_reserved_device_name` — if kept separately, a **spelling that only one of them
  accepts** appears (`CON.txt` with the separator being `.` was actually such a case).
  - **Only top-level items are renamed when placed.** Even if you pass a folder, the names of its contents do not change.
  - **Detect a same name at the destination with this name.** If you search by the source's name, you end up asking about the presence of an item other than the one being placed, and
    overlook a conflict or show an overwrite confirmation for an unrelated item. The alternative name for "keep both" is also
    taken from this name. What you read is `domain::file_system::dest_name_at` /
    `dest_rename_at` (the window so that the three branches are not written out in six FSes).
- **An FS that can proceed partway in one call should override `*_partial`** (#1720 / #1764).
  `copy_items_partial` / `move_items_partial` / `delete_items_partial` /
  `delete_items_permanently_partial` are the versions that "return the results even on failure", and the job layer calls these.
  The default delegates to the non-partial version (success = all, failure = no results), so **only an FS where the success of each item is
  decided independently** needs to override. A `Result` puts "success" and "results" in the same slot, so
  making it an `Err` means that what was actually transferred/deleted does not reach the job layer, and with nothing recorded in the history the Undo that follows
  would cancel **the previous unrelated operation**.
  - The results of a transfer are `NativeCopyOutcome` (the return value of `copy_items_partial` / `move_items_partial` is
    `(NativeCopyOutcome, Result<(), AppError>)`; #1904). Separately from the real destination for Undo (`TransferDest`), it also carries
    the modification times of the folders that the transfer reproduced (#1854) and the items that were not carried. Only `copy_items_partial`
    takes `collect_verify_pairs: bool` at the end, and only when true does it build the per-file landings
    (`NativeCopyOutcome::verify_pairs`) (#1387. Building them requires computing the attribution of all the captured items, so a transfer that does not verify is not made to pay for it).
    An FS that resolves conflicts through `ConflictResolver` need not put the items it skipped into `unfinished`; the job layer
    lists them (#3420), and an item it does put there is not listed twice. An FS whose conflict name can differ from the name the job
    submitted (MEGA resolves the node's current name) must attach the source with `ConflictInfo::for_source`, so that the skip is
    attributed to the item and not to a name.
  - The results of a deletion are `DeleteOutcome`, which separately holds `trashed` (**the material for restoring**), `deleted` (**the identity of what disappeared**), and `deleted_any` (**the mark of a real change**). Even an FS that cannot capture the path inside the trash
    must fill in `deleted` and `deleted_any` — having no material is not "it did not disappear".
    If derived from counts, a successful cloud deletion turns into "nothing happened"
    (`DeleteOutcome::from_progress` holds the rule in one place).
  - `deleted` should be **conservative** and `deleted_any` **aggressive**. The former is the slot that consumers read as "it is fine to touch this item"
    (if you put an item that really exists in it, that item's tag silently disappears), and the latter is the slot for "do not let the history be skipped over"
    (the entity may be lost merely because it cannot be named). **If you combine them,
    it will be a lie on one side or the other.**
  - The default of `delete_items_permanently_partial` delegates to `delete_items_permanently`.
    It must not delegate to `delete_items_partial` — in an FS that holds permanent deletion as a separate implementation
    (local's route that removes `FOF_ALLOWUNDO`), that would turn it into sending to the Recycle Bin.
- **If `supports_native_transfer` is `true`, `copy_items` / `move_items` must always use the `ConflictResolver` they are given**
  (#1153). This route does not go through the job layer's `cross_fs_copy_items`
  (= the place that asks about conflicts), so detecting the same name at the destination and reflecting `Overwrite` / `Skip` / `KeepBoth` /
  `Cancel` becomes the FS's responsibility. If ignored, the existing item is broken without confirmation. Only an FS that has the OS's native confirmation UI (local) is an exception, but even then it **has an obligation to read two values from the resolver**
  — suppress the double confirmation with `ConflictResolver::is_preapproved()` (#940), and
  apply the unattended mode's default behavior in place of its own UI with `ConflictResolver::unattended()`
  (#1448). If it reads neither, the operation stops at a confirmation dialog with no one to answer.
  The four policies of unattended mode (overwrite / skip / keep both / keep the newer) **merge into an existing folder and apply
  per conflicting file** — `cross_fs_copy_items` does so, so
  dropping or renaming the whole top-level item would make the same setting and the same operation a different thing depending on the kind of destination.
  Leaving it to the OS shell may not align the granularity (local's `FOF_RENAMEONCOLLISION` does not
  merge a folder but renames it wholesale; measured), so **do not leave it entirely to the flag, and measure the granularity on a real FS**.
  **An overwrite must not delete an item of the other kind, or a folder** (#3423). When a folder is on either side and the FS cannot merge,
  it either calls `ConflictResolver::refuse_overwrite` and goes on (both items stay and the job layer lists the item with the reason), or
  stops with `AppError::OverwriteUnsupported` before sending. A kind that cannot be read is an error, not "a file".
- **The deletion that "removes only when empty" is `remove_empty_dir`, and it must always return `Err` if not empty**
  (#2029). It is the primitive for disposing, in depth order, of source folders that were opened after the descent aggregation (#1984) move has finished carrying, and
  the lifting up of subfolder contents (#1439) removes the container with the same primitive. **An implementation that deletes children is forbidden**
  (equivalent to `remove_dir_all`). A form that first enumerates to confirm "is it empty?" and then calls a recursive delete is also forbidden — a race enters between the confirmation and
  the deletion, and it deletes even when children the enumeration did not return, children skipped by policy, or children that could not be carried remain. What holds is only a primitive where the deletion itself fails if not empty, or a structure where the deletion does not
  touch the children at all, and **the default is "not provided" = do nothing** (being unable to remove is not losing).
  An FS whose API has only recursive deletion does not override it (do not write an implementation that calls `delete_one` again).
  The current state of support:
  - Local: `std::fs::remove_dir` (`crud::remove_empty_dir`. A reparse point is looked at with
    `symlink_metadata` and refused — a junction would be removed even if its target is not empty)
  - SFTP: `SSH_FXP_RMDIR` (`SSH_FX_FAILURE` if not empty) / FTP: `RMD` (major servers are
    equivalent to `rmdir(2)` and give 550 if not empty). The default of `ConnectionProvider::remove_empty_dir` is
    "not provided"
  - Box: `DELETE /folders/{id}` **without** `recursive=true` (409
    `folder_not_empty` if not empty). The default of `CloudProvider::remove_empty_dir` is "not provided"
  - pCloud: `deletefolder` (not `deletefolderrecursive`; 2006 if not empty)
  - WPD (MTP/PTP): enumerate the children and refuse if there is even one, and then `IPortableDeviceContent::Delete` without the recursive flag. Even if children are added after the enumeration, the deletion itself is non-recursive so they are not caught up
    (this is where it differs from the forbidden form of enumerating first and then deleting recursively)
  - S3: a folder is a marker key + `CommonPrefixes`, and `DeleteObject` of the marker does not touch the children.
    The contract's "fails if not empty" is satisfied with one round trip enumerating what is underneath (an exception allowed because it is a structure where nothing is lost even if a race occurs)
  - **Not provided**: Google Drive (`DELETE /files/{id}` is recursive) / Dropbox (`files/delete_v2` is
    recursive) / Graph = OneDrive and SharePoint (`DELETE driveItem` is recursive) / WebDAV (RFC 4918's
    `DELETE` takes the whole collection) / Seafile (`DELETE` of a directory is recursive) / MEGA (both `d` and `m` to the trash move
    the whole subtree. #2785)
- **In an FS that has links, `delete_items` / `delete_items_permanently` / `update_timestamps` /
  `read_timestamps` must target the link itself and not follow the link's target** (#1402). Following it would break the target's
  real data (for deletion, the contents disappear; for a timestamp change, the target's times are rewritten).
  On the Windows local FS, pass `FILE_FLAG_OPEN_REPARSE_POINT` to `CreateFileW` and use `symlink_metadata` for reading metadata
  (`std::fs::metadata` follows). SFTP too, for the same reason, goes through the kind decision of
  `symlink_metadata` before deleting (`delete_recursive` in `sftp_filesystem/provider.rs`). If the target of reading and writing disagree, Undo would write the target's old value into the link itself.
- **An FS whose rename can show an elevation confirmation or UAC should override `rename_without_elevation` and fail with insufficient
  permissions without showing the confirmation** (#2347). The default is `rename` (without owner), and an FS with no elevation UI
  does not override it. The local FS's `rename` goes through the shell (which shows a confirmation and UAC in a protected location), so
  it overrides with the direct rename by `MoveFileExW` (`crud::rename_without_shell`). The caller uses this in steps where the subsequent
  write cannot elevate (setting aside and returning when replacing with a link).
  Permanent deletion is the same: **an FS whose deletion can show an elevation confirmation or UAC should override `delete_permanently_without_elevation`**
  (#2368). The default is `delete_items_permanently` (without owner). The local FS retries items left over from access denied with an elevation confirmation
  (#1450), so it overrides with a deletion that omits only that retry
  (`crud::delete_items_permanently_without_elevation`). The caller uses this for the deletion of what was set aside when replacing with a link, and for removing the link created during rollback.
- **Do not rewrite access rights (ACLs) or the owner inside the transfer itself** (#1476 / #1583). The local
  FS hands everything off to `IFileOperation`'s `CopyItem` / `MoveItem` and does not
  touch the security descriptor during that (the local FS's route for every operation:
  [Local File System Operations](../specs/filesystem/local.md)). The result is the same rule as Explorer — a copy / duplicate creates a new
  object that has only the destination's inheritance, and a move within the same volume reattaches the same object including its explicit ACEs and `SE_DACL_PROTECTED` (blocked inheritance).
  **This difference is the kind of accident where "permissions change where you cannot see", so the measurement is pinned in
  `local_filesystem/acl_tests.rs`.** The owner is not reassigned on any route.
- **The DACL is rewritten in only one place, after the transfer has finished** (#1583). The entry point is
  `WritableFileSystem::adjust_transfer_acl` (the default is a do-nothing implementation, and only an FS that has ACLs
  overrides it), and the substance is in `local_filesystem/acl.rs`. The job layer does not decide the kind of FS, and passes as is the instruction resolved from settings
  (`crate::domain::acl::AclAction`). When adding a new FS there is no need to add an implementation here
  — an FS without ACLs (clouds / connection-based, SMB shares that do not preserve ACLs) can stay at the
  default. The decided handling is as follows:
  - It touches **only the top-level items that were transferred** and does not descend underneath (the OS propagates inherited ACEs).
    What `TransferDest` can capture is only the top-level part, so trying to rewrite what is underneath
    would match, by relative path, existing items that were skipped / renamed in a folder merge.
  - An item with `TransferDest::overwrote` set is **out of scope**. The destination is not "something this transfer created".
  - It touches only when **the source and destination are both on local volumes that preserve access
    rights** (the same volume or two different ones). The decision needs a volume GUID on both sides
    (`GetVolumeNameForVolumeMountPointW`) and `FILE_PERSISTENT_ACLS` on both, and if it looked only at
    "does it preserve access rights", **an SMB share backed by NTFS** would slip through (it has no
    volume GUID) — it would act more broadly than the scope promised to the user (the settings
    description and `commands.md`). Across volumes, what Windows does was measured in #1589: the
    transfer becomes a copy (a move is the shell's copy plus delete), so only the destination's
    inheritance applies. `"preserve"` puts the blocking and the explicit ACEs back for a copy there
    (#2968); a move across volumes ends with only the destination's inheritance unless `move_acl = "preserve"` (#2970).
    **If you widen the scope, first align the contract of the UI and the user documentation.**
  - **A partial failure returns the results** — returned as a pair `(snapshot, Result)`, and even if it fails midway
    what was rewritten up to that point is delivered to the caller (the same form as `copy_items_partial`). The
    error of the transfer itself is propagated with priority, and a failure of permissions alone is made into a form from which "the transfer has been done" can be seen, with `AppError::AclNotAdjusted`.
  - **Undo consistency is a matter of moves only.** A move is the reattachment of the same object, so the DACL before the adjustment is carried as
    `TransferUndoInfo::acl_snapshots` → `OperationRecord::Move` and passed to the job of the transfer back as
    `AclAction::Restore` to write it back. For copy / duplicate, Undo sends the destination as a whole to the Recycle Bin, so
    it is not recorded.
- `supports_link_creation` / `create_link(dest_dir, name, target, kind)` have defaults
  (unsupported by default). An FS that can create links (currently only local) overrides both, and `create_link`, like
  `create_dir`, returns **the place it actually created**. Converting to the relative form of `LinkKind::Symbolic { relative: true }` is the implementation side's responsibility
  (`domain::link::relative_link_target`; if it cannot be converted, the absolute one is kept). #1342.

### 3.5 Wiring and cross-cutting requirements

- **`VirtualPath` variant** (`src/domain/virtual_path.rs`): add an enum variant that represents the new scheme
  (reuse `Physical` if it can be expressed as a local physical path).
- **Scheme registration** (`src/application/navigator/scheme_provider.rs`): implement `SchemeProvider` and register it in
  `build_scheme_providers()` (first-match dispatch. Place it before the catch-all `LocalSchemeProvider`). For clouds/sections, also add a descriptor to the unified table in `scheme_registry.rs`.
- **Errors**: map everything to `AppError` (`src/domain/error.rs`) and propagate with `?`.
  Turn a `reqwest::Error` into text only with `http_client::error_text`, which drops the URL of the request (#3486; `tests/http_error_url_test.rs` checks).
- **i18n**: put user-visible strings in Fluent (`assets/i18n/*/nextfiler.ftl`).
- **Module layout**: `module.rs` + a `module/` subdirectory (`mod.rs` is forbidden).
- **Tests**: `MockFileSystem` for domain/application, `tempfile` for infrastructure. Tests run on Windows only.

---

## 4. Mapping a connection-based protocol onto ③ `ConnectionProvider`

`ConnectionFileSystem<P>` has already implemented the connection lifecycle
(lazy connection, session reuse, disconnect detection + one reconnect, and timeouts, handled by [`ConnectionPool`]) and the
`FileSystem` / `WritableFileSystem` bridge (enumeration, open_read/open_write, count-based progress, cancel).
A new protocol boils down to **one implementation of the `ConnectionProvider` trait + scheme registration**.

The key points of `ConnectionProvider` (`src/domain/connection_provider.rs`):

- `type Session` — an established live connection. The pool lends out `&Session`, and for transfers (read/write)
  a `SessionLease` **holds one exclusively** (safe even for a protocol like FTP in which other commands cannot be sent on the control channel
  during a data transfer).
- `scheme()` / `default_port()` — the URL scheme name, and the default port used when the profile's port is `None`
  (no default implementation).
- `connect(profile, credential, timeout)` — establishes a session from the [`Credential`] of #885.
- Unit operations — `list_dir` / `stat` / `create_dir` / `create_file` / `rename` / `delete_one` /
  `remove_empty_dir` (#2029; the default is "not provided") / `copy_one` / `move_one` /
  `update_modified_time` (the default is `Err`; pair it with the declaration of `timestamp_change_support`) /
  `open_read` / `open_write`.
- `is_fatal_disconnect(err)` — the decision of a session break. You can use as is the default `is_disconnect_io_error` (socket-derived
  `ConnectionReset` / `BrokenPipe` / `UnexpectedEof` / `TimedOut` and so on).
- Policy hooks — `finalize_listing` / `progress_name` / `requires_create_before_write` /
  `supports_native_transfer` / `name_equivalence` / `timestamp_change_support` (default `None`) /
  `supports_exclusive_create` (default `false`; SFTP is `true`, FTP stays at the default).
- `name_equivalence()` — **the default is `Exact`** (the counterpart of a connection-based protocol is mostly a POSIX-family server, where
  `readme.txt` and `README.TXT` can coexist, #970). `ConnectionFileSystem` exposes this declaration as is as
  `FileSystem::name_equivalence`. Even if the declaration is off for a case-insensitive server (an FTP server on Windows, etc.), as long as the conflict decision is matched against the actual spelling of the directory listing
  (the normal route of batch rename), a rename that changes only case goes through as before. The false positives appear only in the fallback route that checks existence
  against the server one item at a time, which is safer than the side that overlooks it and loses an existing file.

**Contracts the foundation guarantees (points a provider may rely on):**

- **Automatic retry on disconnect is for reads only.** `ConnectionPool` reconnects and retries an idempotent **read** (`list_dir` / `stat`)
  just once on a disconnect (`with_session_read`), but **operations with side effects** (`create_*` /
  `rename` / `delete_one` / `copy_one` / `move_one`) are not automatically rerun (`with_session_write`).
  This is to avoid a double copy or a false `AlreadyExists` /
  `PathNotFound` when "only the response was disconnected right after the server committed". When a retry of a write is needed, the caller (the job) does it explicitly.
  On a disconnect (read or write) the pool also closes **every idle session**, since they share the endpoint, so the retry and the next
  operation connect anew rather than take another dead session (#3335); the read retry itself always opens a new connection. A poisoned transfer lease drops only its own session.
- **A transfer session returns to the pool.** `open_read` / `open_write` receive a `SessionLease`, and the
  reader/writer they return holds it. When the transfer finishes healthily and the lease is dropped, the session returns to the
  pool and is reused by the next transfer (a multi-file transfer does not reconnect and reauthenticate SSH/FTP every time).
  If I/O fails and the session is broken, **call `SessionLease::poison()` inside the reader/writer to suppress the
  return**.
- **The default of `ConnectionProvider::supports_native_transfer` is `false`** (the default of `WritableFileSystem::supports_native_transfer`
  is `true`, the opposite; §3.4). The default of `copy_one` / `move_one` is `Unsupported`, and
  if left at the default (no native support), copy/move within the same FS falls back to cross-FS streaming.
  A provider that has server-side operations opts in by **implementing both `copy_one` and `move_one`** and
  then returning `true`.

### SFTP (#539) mapping

Implemented (`infrastructure/sftp_filesystem/`). The async `russh` is bridged to the synchronous contract by `block_on` on the tokio
runtime that the provider owns. The table below is a summary of the mapping, lined up with the other connection-based ones, and the specification including
authentication, host key TOFU, where it is stored, timeouts and the handling of links is in the
[SFTP specification](../specs/filesystem/sftp.md).

| Element | Implementation |
|------|----------|
| Crate | `russh` 0.66.0 + `russh-sftp` 4.0.0 (async; the default `aws-lc-rs` backend shared with rustls, a C dependency (`aws-lc-sys`) accepted in #3353) |
| `Session` | The SSH connection handle + the opened `SftpSession` subsystem |
| `connect` | Authenticates with `Credential::PrivateKey` (key + passphrase) / `UsernamePassword` / `SshAgent` (#949). The host key is verified with TOFU against known_hosts. Applies `timeout` to connection establishment (the SSH transport layer is capped by keepalive) |
| Agent authentication (#949) | `sftp_filesystem::agent` connects in the order `SSH_AUTH_SOCK` → OpenSSH's default pipe `\\.\pipe\openssh-ssh-agent` → Pageant. `AgentClient` is russh's `Signer` implementation, so it is passed as is to `authenticate_publickey_with`. Which key the server will accept is not known in advance, so, as with `ssh`, they are tried one at a time in the order the agent returns them. The private key does not enter the process (signing is on the agent side) |
| `list_dir` / `stat` | `SftpSession::read_dir` / `metadata` |
| `open_read` | Wraps the `File` of `SftpSession::open` in `SftpReader` (`Read`) and holds one exclusively with a `SessionLease` (returned to the pool on a healthy end / `lease.poison()` on I/O failure) |
| `open_write` | Wraps the `File` of `SftpSession::create` (`CREATE\|TRUNCATE\|WRITE`) in `SftpWriter` (`Write`). `flush` is for waiting for the write response (ack) to detect a server-side error, and the durability of data does not depend on it (WRITE goes into the send queue before `CLOSE`). Cancellation aborts with `ErrorKind::Other` (`Interrupted`, which `write_all` retries, is not allowed) and `poison`s |
| `create_dir` / `create_file` / `rename` | `create_dir` / `CREATE\|EXCLUDE\|WRITE` of `open_with_flags` (O_EXCL. Closes leaving an empty file. An existing one is not truncated but made to fail, #2627) / POSIX `rename` (rename within the same directory) |
| `delete_one` | Decides the kind with `symlink_metadata`. A directory is deleted recursively underneath and then `remove_dir`, anything else is `remove_file` (a symbolic link is not followed; the link itself is deleted) |
| `copy_one` / native | Plain SFTP has no server-side copy. The capability flag covers copy/move as one, so `supports_native_transfer` is **left at the default `false`** and copy/move go to streaming (copy = download + upload, move = copy + delete). A native optimization of same-server move using POSIX `rename` is to be considered in a follow-up Issue |
| `is_fatal_disconnect` | The default (socket break) |

### FTP / FTPS (#871) mapping

Implemented (`infrastructure/ftp_filesystem/`); the full specification is [FTP / FTPS](../specs/filesystem/ftp.md). It uses `suppaftp`'s **synchronous** API, so no tokio runtime is
involved, and `&Session` → `&mut FtpStream` is bridged with the interior mutability of `RefCell` (the pool lends one session to only one thread and one operation at a time,
so runtime borrows do not conflict).

| Element | Implementation |
|------|----------|
| Crate | `suppaftp` 13.1.0 (synchronous; reuses the `aws-lc-rs` shared with rustls via the `rustls-aws-lc-rs` feature, a C dependency (`aws-lc-sys`) accepted in #3353) |
| `Session` | One control connection (`RustlsFtpStream`). It handles `ftp://` (plaintext) and `ftps://` (Explicit TLS) with a **single type** (if `into_secure` is not called, it works in plaintext through the internal `DataStream::Tcp`). A data connection is opened for each data transfer (**two channels**). The default is **EPSV** (extended passive; single port, IPv6-capable, stable across NAT) |
| `connect` | `Credential::UsernamePassword` (anonymous is user = `anonymous`). `ftps://` upgrades with AUTH TLS and verifies the server certificate by **fingerprint TOFU** (`infrastructure::cert_tofu`; it matches the SHA256 fingerprint against the trust store rather than verifying a public CA chain. It can connect to self-signed and in-house CA servers too) |
| `list_dir` / `stat` | Parses `LIST` with `suppaftp::list::ListParser` (POSIX → DOS fallback). There is no single stat command, so `stat` does a LIST of the parent and looks up by name match. When the name is absent, if even one line could not be parsed it is not collapsed into `PathNotFound` but is `Io` ("unknown"), and only when all lines could be parsed is it `PathNotFound` (blank lines are ignored. The leading `ls -l` summary `total N` is excluded only when the same listing has POSIX lines, and otherwise it cannot be told from a bare name `total 12`, so it is `Io`. #2162) |
| `open_read` | Wraps the `TransferStream` of `RETR` (`retr_as_stream`) in `FtpReader` (`Read`) and holds one exclusively with a `SessionLease`. At EOF, `TransferStream::finish` (closes the data connection and reads 226 on the control channel); on an early end, it `shutdown`s both sockets and then discards and `poison`s (`TransferStream` waits for the response even on drop, so dropping it as is would stall until `op_timeout`. #2767) |
| `open_write` | Wraps the `TransferStream` of `STOR` (`put_with_stream`) in `FtpWriter` (`Write`). On `flush`/drop, `TransferStream::finish` finalizes the transfer + detects errors. Cancellation aborts with `ErrorKind::Other` (`Interrupted`, which `write_all` retries, is not allowed), and, as with an early end of `open_read`, discards without waiting for the response and `poison`s |
| `create_dir` / `create_file` / `rename` | `MKD` / `STOR` of an empty byte string (unlike touch, it **empties an existing file**, so `supports_exclusive_create` stays `false`, #2627) / `RNFR` + `RNTO` (rename within the same directory) |
| `delete_one` | First tries `DELE` (file deletion), and if it fails, deletes the contents recursively as a directory and then `RMD`. The decision "`LIST <path>` succeeded = a directory" is not possible (vsftpd/proftpd return the file's own line for `LIST <file>` and would misjudge) |
| `copy_one` / native | No server-side copy. The capability flag covers copy/move as one, so `supports_native_transfer` is **left at the default `false`** and copy/move go to streaming (copy = download + upload, move = copy + delete) |
| `is_fatal_disconnect` | The default (socket break) |

The assets of certificate TOFU are the mapping of SFTP's host key TOFU (`sftp_filesystem::host_key`) to certificates
(`infrastructure::cert_tofu`, rustls-independent and unit-testable). We did not adopt public CA verification (webpki-roots and the like), and prioritized
being able to connect by TOFU to any FTPS server (self-signed included). Non-UTF-8 file names,
active mode (PORT), FXP and REST resume are outside the initial scope (separate Issues if needed).

### WebDAV (#870) mapping

Implemented (`infrastructure/webdav_filesystem/`); the full specification is [WebDAV](../specs/filesystem/webdav.md). **It is not put on any of the three foundations, and `FileSystem` /
`WritableFileSystem` are implemented directly.** There are two reasons:

- The connection-based foundation ③ presupposes "speaking a non-HTTP stateful connection with a synchronous crate" (**no dependence on tokio** is
  a design principle), and putting HTTP WebDAV on it would bring tokio in via the provider.
- ①'s `CloudProvider` presupposes "OAuth + REST-JSON + cursor paging", and its structure does not match
  `PROPFIND`'s XML multistatus and path-based operations.

Async reqwest is bridged to the synchronous contract with `block_on_async` (the same async → sync approach as ①).
Reuse of HTTP connections is handled by reqwest's internal pool, so there is no connection pool layer.

| Element | Implementation |
|------|----------|
| Crate | The existing `reqwest` (rustls) + `quick-xml` (PROPFIND parsing). No high-level WebDAV crate is used (we prioritized applying a custom `ClientConfig` for certificate TOFU and freedom in streaming control) |
| Connection unit | `WebDavClient` (origin + credentials + learned Digest challenge). Endpoint identity is **(scheme, host, port)** (`webdav://` and `davs://` are separate) |
| Authentication | Basic / Digest (`Credential::UsernamePassword`). With no credentials, `Authorization` is not sent (anonymous). **The method is chosen automatically following what the server presents**: it first sends with Basic, and on receiving `401` + `WWW-Authenticate: Digest` it learns the challenge and resends just once (#961). Digest supports MD5 / SHA-256 / SHA-512-256 and each `-sess`, `qop=auth` and no qop (RFC 2069). `auth-int` is not adopted because it cannot pay the body hash of a streaming `PUT` |
| TLS | `davs://` verifies the server certificate with **fingerprint TOFU** (`infrastructure::cert_tofu`, shared with FTPS). A rustls `ClientConfig` is plugged in with `use_preconfigured_tls` |
| `list_directory` / `get_item` | `PROPFIND` (Depth:1 / Depth:0). Namespace prefixes are ignored and decided by local name, and **only the properties of a 2xx propstat** are adopted (do not crush them with the empty values on the 404 side). The display name is derived from the href, not from `displayname` (prioritizing path consistency) |
| `open_read` | Streams `GET` with the shared `spawn_streaming_download` (the same helper as the clouds). Streaming cannot resend even on a 401, so authentication is set up with `OPTIONS` before the transfer (refetching the nonce when Digest is in use, and settling the method when authentication has not yet passed even once. Zero round trips for a server known to pass with Basic and for anonymous) |
| `open_write` | `PUT`. Plain WebDAV has no chunked upload session (Nextcloud's specific extension is out of scope), so it is sent in one `PUT`, but **the whole is not loaded into memory** with a bounded channel + `Body::wrap_stream`. If `size_hint` is known, `Content-Length` is stated explicitly (a measure against servers that do not support chunked). `flush` checks the server response (the same contract as the FTP writer). As with `open_read`, authentication is set up before the transfer |
| `create_dir` / `create_file` / `rename` | `MKCOL` / `PUT` with an empty body plus `If-None-Match: *` (if it exists, 412 → `AlreadyExists`, and the contents do not change, #2627) / `MOVE` (within the same directory) |
| `delete_one` | `DELETE`. A collection is deleted recursively on the server side per RFC 4918 §9.6 |
| `copy_one` / native | **Both `COPY` / `MOVE` are implemented server-side**, and it opts in with `supports_native_transfer = true`. Copy and move within the same server complete without download + upload (in contrast to FTP being `false`) |
| Number of round trips | Deletion, copy, move, rename and duplicate are **one request per target** (#960). Whether the target is a collection is not checked (no `Depth` is sent, leaving it to the default infinity of RFC 4918 §9.8.3 / §9.9.2, and a trailing `/` is supplied by a redirect retry). The existence of the destination is also not checked beforehand; it is detected by the 412 of `Overwrite: F` and the overwrite is resent only on a conflict |
| Redirects | Automatic following is **disabled** (reqwest's default drops the method to GET and breaks `PROPFIND`). It supplies a trailing `/` and retries just once. `DELETE` / `COPY` / `MOVE` depend on this retry (because the kind is not checked) |
| `name_equivalence` | `Exact` (#970). On the premise that the case of resource paths is distinguished, batch rename matches a "new name that differs only in case" against existing resources |
| External open | Implements `as_web_openable()` (#1030). The item URL `https://{host}[:{port}]/{path}` is a **direct link ending in the extension**, so `browser_url` and `document_url` are the same value (the same type as SharePoint). URL composition is `domain::cloud_web_url::webdav_web_url` (shared with path copy #863. The default port is omitted and credentials are not included). **NextFiler's credentials and certificates accepted by TOFU are not carried over to Office / the browser**, and `ShellExecuteW` returns success the moment the URI is handed over, so **failure cannot be detected** (an empty Office just launches and that is the end). So `document_url` is returned **only for anonymous connections** (for HTTPS it additionally requires "a certificate that Windows can verify"), and everything else falls to the browser (the browser asks for authentication on a 401 and warns if the certificate looks suspicious). The table confirmed in the running application: plaintext + anonymous = opens / plaintext + Basic or Digest = gives up at the 401 / HTTPS (a verifiable certificate) + anonymous = opens (#1035) / HTTPS (same) + Basic = gets past TLS but never sends `Authorization` and gives up (#1035. The same even when Windows has the credentials cached, and `net use` can get into the same server with Basic, so the cause is that Office's `ofe\|u\|` route does not ask for credentials) / HTTPS + a certificate accepted only by TOFU = disconnected in the TLS handshake. HTTPS can be discriminated because, separately from fingerprint TOFU, **chain verification against the Windows certificate store is done during the handshake** (#1035, `infrastructure::cert_tofu::platform_trust`. It looks at the same store as Office / schannel so the decisions do not disagree. It also matches the host name with `CERT_CHAIN_POLICY_SSL` = filling in here what TOFU does not look at, the name. AIA fetching and revocation checks are not done so as not to make the handshake wait, and when it cannot decide it falls to the browser route) |
| Timeouts | No overall limit on a request is set (so as not to cut off large transfers). Only `connect_timeout` and `read_timeout` (time with no traffic) |

Locking (`LOCK`/`UNLOCK`), versioning (DeltaV), Nextcloud's specific extensions (the sharing API, chunked upload), and
server-side change watching are outside the initial scope (separate Issues if needed).

### S3 / S3-compatible (#407) mapping

Implemented (`infrastructure/s3_filesystem/`); the full specification is [S3](../specs/filesystem/s3.md). **It is not put on any of the three foundations, and `FileSystem` /
`WritableFileSystem` are implemented directly.** The reasons are the same type as for WebDAV, and in addition the authentication method is decisive:

- ①'s `CloudProvider` presupposes "**OAuth + REST-JSON + cursor paging**", and `CloudHttp` carries around
  a bearer token for one operation. S3 **signs every request with AWS Signature Version 4**,
  so it does not fit this form (`OAuthTokenProvider` cannot be reused either).
- The connection-based foundation ③ has no dependence on tokio as a design principle, and HTTP S3 does not fit.

We did not adopt the AWS SDK (`aws-sdk-s3`), and implemented SigV4 ourselves on top of the existing reqwest + rustls + quick-xml
(the same judgment as WebDAV, where we did not adopt `reqwest_dav`). The SDK brings its own HTTP stack and TLS backend
(by default the aws-lc-rs family, which since #3353 the project uses for rustls / `russh` / `suppaftp` anyway, but the SDK's HTTP stack would still be a second one), whereas
the own implementation **adds not a single new crate to Cargo.lock** (`hmac` is already pulled in by `zip` and `hex` by `ssh-key`,
at the same versions).

| Element | Implementation |
|------|----------|
| Crate | The existing `reqwest` (rustls) + `quick-xml` (response XML) + `hmac` / `sha2` / `hex` (SigV4) |
| Connection unit | `S3Client` (endpoint + access key). Endpoint identity is **(scheme, host, port, access key ID)** — the reason the access key is included, unlike WebDAV, is that using the same endpoint with multiple accounts is normal in S3 |
| Scheme | **`s3://` is HTTPS** and `s3http://` is plaintext HTTP (the assignment is the reverse of FTP / WebDAV. Because `s3://` has become established as the spelling in AWS's tools that points at the real service) |
| Authentication | `Credential::AccessKey` (access key ID + secret + **region**). The region goes into the credential scope of the signature, so it is saved in DPAPI as a set with the secret key. Anonymous connections are not handled (without a signature even the bucket list cannot be obtained). The pre-verification at connect time is **not fixed to `ListBuckets`** — that is a separate action, `s3:ListAllMyBuckets`, and a least-privilege key granted permissions only on a specific bucket would not even be registrable. If the start path has a bucket, it is verified by enumerating that bucket |
| Signature | `sigv4.rs` (HTTP-independent). The expected values were taken from the real files of the **official AWS test suite** (`aws-sig-v4-test-suite`). Specific to S3: **the URI path is not normalized** (because a key can contain `..`) and `x-amz-content-sha256` is required |
| Addressing | path-style (`https://host/bucket/key`) and virtual-hosted-style (`https://bucket.host/key`) are **automatically decided from the host name** (everything other than `*.amazonaws.com` and direct IP is path-style). Which one is chosen affects **both** the canonical URI and the `host` header. Furthermore **virtual-hosted is used only when "the bucket name can be a DNS name"**, and otherwise it falls to path-style per request — a bucket containing a dot (`logs.example.com`) cannot connect over HTTPS because `logs.example.com.s3.amazonaws.com` does not match the wildcard certificate `*.s3.amazonaws.com` (if not dropped, you get a **bucket that appears in the listing but cannot be opened**). Legacy buckets with uppercase letters or underscores are treated the same. **When the key is exactly `soap`, it is also path-style** (AWS's [Naming Amazon S3 objects](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-keys.html) states explicitly that virtual-hosted-style is not supported; it is separate from the EOL of the SOAP API, and an addressing constraint on the key value). Derive `host` and the path **from the same decision** (if only one is dropped, the signature and the actual request disagree) |
| TLS | Normal certificate verification (it has no fingerprint TOFU like FTPS / WebDAV). The targets are services with certificates from public CAs, and a self-signed development server can use plaintext `s3http://` |
| How the hierarchy is shown | The S3 key space is flat. When `delimiter=/` is passed to `ListObjectsV2`, `CommonPrefixes` is shown as folders and `Contents` as files. The root (`/`) is **`ListBuckets`** = the bucket list, and **all pages are fetched** (AWS rejects unpaginated requests for accounts whose bucket quota exceeds 10,000. The element name of the continuation token is `<ContinuationToken>`, which differs from `ListObjectsV2`'s `<NextContinuationToken>`) |
| A prefix with the same name as an object | S3 can **hold an object `foo` and `foo/bar.txt` at the same time**. Both appear in the listing, but the paths at the FS boundary are both `/bucket/foo` and cannot be told apart. Display (`get_item`) prefers the object, and **the entry point of a destructive operation (`expand_source`) detects the conflict and stops before sending** — to prevent "you meant to delete a folder and a file is deleted" |
| Leading and trailing whitespace in keys | The `Key` / `CommonPrefixes/Prefix` of the response XML are **not trimmed**. `" report.txt"` and `"report.txt"` are different objects, and folding them would operate on a different thing with a path obtained from the listing and make the real one unreachable. Only values where whitespace carries no meaning, such as numbers, booleans, tokens and error codes, are trimmed |
| Folders | Two kinds, explicit (a 0-byte marker of `key/`) and implicit (merely having keys underneath), are treated as the same folder. The marker is **hidden** in the listing (showing it would line it up as its own child). `create_dir` does a `PUT` of the marker |
| `create_file` | An empty `PutObject` with `If-None-Match: *` attached (`put_object_if_absent`). If it exists, 412, and a conflict with a simultaneous conditional write is `AlreadyExists` only when it is `ConditionalRequestConflict` among the 409s (#2627) |
| `get_item` | At most 2 round trips (`HeadObject` → on failure, list just one item with `prefix={key}/`). A marker is included in the prefix enumeration, so a dedicated round trip is unnecessary |
| `open_read` | Streams `GetObject` with the shared `spawn_streaming_download` (the same helper as WebDAV) |
| `open_write` | **Buffers per part and then attaches the real hash** (`UNSIGNED-PAYLOAD` is not used. It can be rejected by a plaintext-HTTP compatible server, and the body is not protected by the signature). If it fits in one chunk, it is one `PutObject`, and if it exceeds that, it switches to multipart. The part size takes `ceil(size/10000)` as a lower bound so as not to hit the 10,000-part limit (a fixed 8 MiB would cap out at 80 GiB). It creates the entity even for 0 bytes. **On `Drop` it aborts rather than finalizing** — the common layer returns on cancel or read failure without calling `flush()`, so if it finalized there, S3's unconditional overwrite would break the existing destination into 0 bytes or partial content (the same type as #1080) |
| `copy_one` / native | There is `CopyObject`, so `supports_native_transfer = true`. **The price is that conflict resolution becomes the FS's responsibility** (#1153). However, S3 has no mechanism equivalent to WebDAV's `Overwrite: F` (both `PutObject` and `CopyObject` overwrite unconditionally), so it **checks the existence of the destination before transferring** (one more round trip). This check **does not collapse "could not confirm" into "does not exist"** — reading a 403 or a timeout as absence would result in an unconfirmed overwrite, so when it cannot decide it stops the transfer. An overwrite of a folder onto a folder gives `OverwriteUnsupported` before sending (the same judgment as #1102 / #1124). A transfer onto oneself or into one's own subtree is also rejected beforehand (move is "copy and then delete", so the entity would be lost) |
| Large copies | An object over 5 GiB cannot be handled by a single `CopyObject` (an S3 specification). It switches to a chain of `UploadPartCopy` and **completes within the server** (it does not fall to download + upload). The size is already in the listing response, so no additional round trip is needed for the decision |
| Move and rename | S3 has no move / rename. **Copy and then delete** (deleting first would lose the entity on failure) |
| Recursive operations | Copying and deleting a folder gathers all the keys underneath with `ListObjectsV2` without `delimiter` and processes them one at a time (the batch deletion of `DeleteObjects` is not used, to align count-based progress and cancellation with the other FSes) |
| `name_equivalence` | `Exact` (S3 keys are compared as byte strings and distinguish case) |
| Creating and deleting buckets | **Out of scope.** Creation, deletion and transfer directly under the root are stopped up front with an error whose reason is clear (so that a bucket is not deleted by a mistaken operation) |
| External open | Does not implement `as_web_openable()`. An S3 object URL is private by default, so handing it to the browser would give a 403 (presigned URLs are a separate Issue) |
| Server-side search | Unsupported (`as_searchable()` is not implemented). S3's listing can do only prefix forward match and cannot express `SearchQuery` (following #652's "return false for conditions that cannot be expressed") |

IAM roles / STS AssumeRole / instance profiles, storage class operations, bucket policies /
ACLs, versioning, presigned URLs, and HTTPS endpoints with self-signed certificates are outside the initial scope
(separate Issues if needed).

### Seafile (#2537) mapping

Implemented (`infrastructure/seafile_filesystem/`); the full specification is [Seafile](../specs/filesystem/seafile.md). As with WebDAV and S3, it is **not put on any of the three foundations, and
`FileSystem` / `WritableFileSystem` are implemented directly.** ①'s `CloudProvider` presupposes OAuth, and Seafile's
authentication is **one fixed API token per user** (`Authorization: Token …`). ③ has no dependence on tokio as a principle, and
HTTP does not fit. There are no new crates (reqwest's `json` / `form` / `multipart` / `stream` and serde_json).

All of the behavior was measured by running Seafile CE 13.0.28 in Docker ("measurement" in the table below).

| Element | Implementation |
|------|----------|
| Scheme | **`seafile://` is HTTPS** and `seafilehttp://` is plaintext HTTP (the same assignment as S3) |
| Connection unit | `SeafileClient` (origin + API token). Endpoint identity is **(scheme, host, port, user name)**. As with S3, the user name is also put in `ConnectionProfile.path` (because `credential_key` is built only from the path) |
| Authentication | Obtains a token by passing the password to `POST /api2/auth-token/`. **What is saved is only `Credential::ApiToken`** and the password is not saved (it cannot be reused with two-step verification. The token is the same value at every sign-in = measured). With two-step verification and no OTP, **400 + the response header `X-Seafile-OTP: required`** (measured) → reopen the dialog and ask for the code. Deleting a connection does not revoke the token (other clients would be signed out too) |
| TLS | Normal certificate verification (no TOFU. A self-signed development server uses plaintext `seafilehttp://`) |
| How the hierarchy is shown | The root `/` is the library list (`GET /api2/repos/`, deduplicated by id). The boundary path is **`/<repo_id>/<path inside the library>`** — **libraries with the same name line up** (you can create the same name yourself, and shared ones appear with the same name; measured), so they cannot be identified by name. The display name (row name, tab name) is the library name, and the address bar shows the ID |
| Encrypted libraries | Enumerating without unlocking gives **an empty array with 200** (measured) → this would turn into an empty folder, so it is rejected first by `encrypted` in the library info. In the listing they are distinguished by attaching `FILE_ATTRIBUTE_ENCRYPTED`. Unlocking is out of scope |
| Read-only | The share's permission `r` is `FILE_ATTRIBUTE_READONLY`. Writing gives 403 |
| `get_item` | At most 2 round trips (`file/detail` → on 404, `dir/detail`). `dir/detail` returns 400 for the root `/` (measured), so the library itself is built from the library info |
| `open_read` | Obtains a download link with `GET /api2/repos/{id}/file/?p=` and uses `spawn_streaming_download`. **The link expires after one use** (measured). Authorization is not attached to the link |
| `open_write` | An upload link (per parent folder) → multipart POST (`replace=1`). It goes through chunked even if the length is unknown (measured). **It does not finalize on `Drop`** — a POST cut off partway does not break the existing contents (measured) |
| Creation and rename | **Even on a conflict, it does not fail but renames to `x (1)` and succeeds** (mkdir, create, rename, copy and move, all measured). So the existence of the destination is checked first (not collapsing "could not confirm" into "does not exist"), and after sending, if the `obj_name` of the response differs from the request, it returns `ServerRenamed` as a race |
| `copy_one` / native | `supports_native_transfer = true`. `sync-batch-copy/move-item` is **not used** (it returns success even when the source does not exist and does not return the landing name; measured). One top-level item at a time with `POST /api2/repos/{id}/fileops/{copy,move}/` (returns the landing name. It can cross libraries). **`file_names` is split on `:`** (measured), so names containing `:` are not sent. A transfer onto oneself or into a subtree is rejected beforehand (the server gives 500 for a move into a subtree with `sync-batch-move` and 520 with `fileops/{copy,move}`; measured) |
| Conflict resolution | The FS's responsibility (#1153). KeepBoth and `dest_names` are "land → rename to the intended name". An overwrite of a file goes in the order "land under another name → delete the old destination → rename" (the contents are not lost wherever it fails). An overwrite of a folder is `OverwriteUnsupported` (the same judgment as S3). The real destination is not returned (not a target of Undo; the same as the other cloud FSes) |
| Deletion | `DELETE /api/v2.1/repos/{id}/{file,dir}/`. It goes to the library's trash (there is no permanent-deletion API for a single item), so `supports_permanent_delete` is false. It has no `remove_empty_dir` (only recursive deletion exists) |
| `name_equivalence` | `Exact` (`a.txt` and `A.txt` coexist; measured) |
| External open | `browser_url` of `as_web_openable()` (file `/lib/{id}/file{path}`, folder `/library/{id}/{name}{path}`. If not signed in, via the sign-in page) |
| Creating, deleting and renaming libraries | **Out of scope.** Operations directly under the root are stopped with an error whose reason is clear |

Changing modification times (the upload has `last_modify`, but `open_write` does not receive the original time), unlocking encrypted
libraries, Seafile placed under a subpath (`SITE_ROOT`), server search, and items whose name contains `\` are
outside the initial scope.

### MEGA (#2536) mapping

Implemented (`infrastructure/mega_filesystem/`); the full specification is [MEGA](../specs/filesystem/mega.md). As with Seafile, S3 and WebDAV, it is **not put on any of the three foundations, and
`FileSystem` / `WritableFileSystem` are implemented directly.** MEGA is end-to-end encrypted, and the server holds none of the names,
attributes or contents in plaintext. Both listing and transfer require the client to unlock keys, and it does not fit the form of ①'s `CloudProvider`
(OAuth + REST-JSON + cursor paging). The only direct dependencies added were the cryptographic parts (`aes` / `ctr` / `cbc` / `pbkdf2` / `num-bigint`), all of which existing dependencies already pull at the same versions, so no new crate was added to `Cargo.lock`.
The primary source of the specification is the MEGA SDK (C++), and the expected values were taken from the SDK's official unit tests.

The behavior was measured with a real account (2026-10-21; "measurement" in the table below).

| Element | Implementation |
|------|----------|
| Scheme | **`mega://` only** (fixed to HTTPS. The destination is fixed to `g.api.mega.co.nz`, so it has no host / port). **The whole authority is the sign-in name** (a canonical form that is case-insensitive = trim + lowercase) |
| Connection unit | `MegaClient` (session) + a node tree. Endpoint identity is the **sign-in name**. The sign-in name is also put in `ConnectionProfile.path` (because `credential_key` is built only from the path) |
| Authentication | Signs in with `us` (v1 / v2. Obtains `sid` by raw decryption of the RSA private key. Two-step verification is `mfa`). **What is saved is only `Credential::MegaSession` (`0x01 \|\| ECB(sek, master) \|\| sid`)** and the password is not saved. Even when a saved session is resumed, `sek` is not rotated (measured: it passes even after resuming 8 times). **A session is a separate thing for each sign-in**, so deleting a connection sends `sml` to close it on the server side too (sent in the background without waiting). **It does not resume during scheme resolution (UI thread)** — it returns an FS that only holds the saved session, and sends `us` at the first operation (a worker). An FS that learned at the first operation that it was **expired** carries a mark, is removed from the cache at the next resolution, and gives `Unauthorized` (no communication) = the address bar guides the user to the connect dialog. The sign-in in the connect dialog and the check right after it use a policy with tightened wait limits (3 resends on connection failure, 30 seconds for 1 PoW round), and the client the FS keeps holding uses the default policy. Neither at sign-in nor in normal operation did 402 / `X-Hashcash` appear (measured. The implementation already supports PoW) |
| TLS | Normal certificate verification (no TOFU) |
| How the hierarchy is shown | The root `/` is the root of the Cloud Drive. The boundary path is **`/<handle>/<handle>/…`** — **a folder and a file of the same name can be created under the same parent** (the server does not refuse; measured), so they cannot be identified by name. The display name and the segment diverge **at every level** (Seafile only directly under the root), so the merge points that build a child's location by name (`child_for_listing_item` / `child_location_of` / completion / appending an alias) build it from the row's boundary path. What is under the Rubbish Bin and the Vault does not appear in the boundary path |
| Node tree | Fetches all nodes at once with `f` into a `MegaTree` (there is no per-folder fetch API). After that it **follows by differences** (#2757): on an access after 10 seconds (`DEFAULT_SC_POLL_INTERVAL`) have passed since it last tried to catch up, it issues `POST /sc?sn=<sn>&sid=<sid>` (empty body) starting from the `sn` of the response to `f`, applies the action packets, and advances `sn`. Refetching the whole is the fallback route, only when `sc` returns `-6` (`sn` is too old) and when communication failures continue and the TTL (30 seconds) has passed since it last caught up (a failure within the TTL proceeds with the tree at hand). `-15` marks the session as expired. Its own operations are reflected directly in the tree from the response, so they appear in the listing without waiting for `sc`. **Do not attach `ca:1` to `f`** (a stale tree comes back that lacks the node just created; measured) |
| Measurements of `sc` (2026-10-25) | The response is `{"a":[…],"sn":…}`, and once it is exhausted `{"w":"<wait URL>"}` (without `sn`) is returned **without waiting** (about 0.9 seconds. It does not go to `w`). A response with packets has no `w` attached, and `w` is returned in the **next request**. As in the SDK, exhaustion is decided by "having finished applying a response without `ir: 1`", and a normal access does not wait for `w`. Only the check right before a restore (strict) keeps pulling until it receives `w`, and if it cannot exhaust within the limit (8 responses) it refetches with `f`. Creation is `t` (`t.f`), rename is `u` (`at`), **move is `d` (`m:1`) followed by a `t` of the whole moved subtree**, sending to the trash has the same form, and permanent deletion is `d` (without `m`). **An overwrite (`ov`) is `d` (`m:1`, `v`) of the old node, plus `t.f` of the new node and a `t.f2` of the version that made the old node a child of the new file** (the old handle does not disappear but remains as a version — its parent is a file, so it hits neither the listing nor a direct match of the boundary path, and is reread as the new node by the successor table). **Its own operations all arrive as echoes too** (the exclusion with `i` works for everything except `m`; SDK `notself`), so application is idempotent: a `t` of a known handle only reassigns the parent and does not overwrite attributes, and a `d` is deferred to the end of a bundle and revived by a `t` in the same bundle. If its own operation was written to the tree while waiting for a response, it re-pulls just once (the response being waited for was the state before the operation). Packets unrelated to the tree, such as `ua` / `fa` / `ph` / `s2`, are skipped |
| Large accounts (measured 2026-10-25, `--release`) | Varying the number of folders, we measured `f` (communication and JSON interpretation) and decryption: 73 nodes 1.3 seconds / 0.3 to 1 ms, 10,000 nodes 3.3 seconds / 14 ms, 50,000 nodes 7.6 seconds / 60 ms. **What is heavy is communication and interpretation, and decryption is negligible.** `sc` is about 0.9 seconds regardless of scale when there are no changes, 3.5 seconds (application 25 ms) for a response that takes in 10,000 creations, 5.2 seconds (application 105 ms) for 50,000, and the permanent deletion of 50,000 is 0.9 seconds with a single `d`. The former TTL approach refetched the whole `f` every 30 seconds (7.6 seconds each time at 50,000 nodes) |
| `get_item` / `resolve_existing` | Looks up only the tree (communication only at fetch time). `resolve_existing` takes the **first** name match (there can be multiple of the same name). `name_equivalence` is `Exact` |
| `open_read` | `g` (one URL without `v`) → `spawn_streaming_download` of a ranged GET `0-(size-1)`, and decrypts with AES-128-CTR. **Only when read to the end is the condensed MAC checked against the node key**, and a mismatch is a read error (measured: matched). A ranged read is not checked. 0 bytes does not communicate |
| `open_write` | `u` (requests the total size first. If unknown, accumulates in a temporary file) → for each chunk (up to 1 MiB; the boundary follows the SDK's rule), MAC + CTR encryption and `POST <url>/<offset>`. The response to the last chunk (36 characters) is the completion token, and `flush` turns it into a node with `p`. The responses in the middle of chunks pass when empty and without `?d=` (measured). 0 bytes is `u`(s=0) → an empty POST `<url>/0` → `p`. **Do not attach `v:4` to `p`** (the response becomes `{"e":[],"fh":[]}` and the new node is not returned; measured). **It does not finalize on `Drop`** (the completion token shows nothing until it is turned into a node with `p`) |
| Overwrite | `p` with `ov` creates a **new node**, and the old node disappears from the listing of `f` (measured). **The handle changes after an overwrite**, so the boundary path the caller built before writing (the job layer's `chain of parents/name`, the old handle that a remote edit held) can become invalid. So **only the last segment is resolved in the order handle → successor (the table of old handles replaced by overwrites; it is carried over even when the tree is refetched) → name (an exact match among the parent's children, the first for the same name)** (`path::resolve` / `resolve_for_write`. A name match is an overwrite onto an existing one. An unknown string shaped like a handle is treated as a name, so a vanished handle that is not in the successor table can become a new creation). Verification after copy, Undo, and the repeated write-backs of a remote edit go through with the same path (PR#2754 review) |
| Creation and rename | **The server does not refuse a same name**, so it checks for a same name at the destination in the tree first, and if there is one, `AlreadyExists`. `requires_create_before_write = false` (an empty node cannot be created and then written. The job layer composes a new file as `chain of parents/name` and passes it to `open_write`). `create_file` is an upload of 0 bytes that does not use `ov`, so `supports_exclusive_create = true` |
| `copy_items` / native | `supports_native_transfer = true`. Within the same account it completes with **server-side copy** (`p` with the existing `h` + a re-attached `a` / `k`), move (`m`) and rename (`a`) (measured: all succeed). Conflicts are left to the conflict dialog (#1153). An overwrite of a file goes in the order **land first and then move the old destination to the trash** (the contents are not lost wherever it fails). An overwrite involving a folder is `OverwriteUnsupported`. **A move returns the real destination** (#2755): `m` does not change the node's handle, so the real destination is determined as `/<destination's chain>/<original handle>`. It is pushed at the moment of landing, so it appears in the results even if a later stage (rename, sending the old destination to the trash) fails. It is a cloud move within the same FS, so the record remains out of scope of Undo (`build_transfer_record`). A copy does not return the real destination (even what is underneath gets new handles). **Tags**: the boundary path is a chain of handles, so the key changes even for a move within MEGA. Only a native move within the same FS instance follows by building the destination key from the real destination (`natively_moved_identity_key`. What is underneath keeps its handles, so it moves by prefix replacement). Streaming transfers to MEGA from another FS (including another instance) also follow (#2763): `open_write` notes the handle of the node it created, and after the write the job layer looks it up again with `landed_identity` as `/<chain>/<new handle>` and puts it into the results (for a folder, the return value of `create_dir`). Both the apex and what is underneath have new handles, so what is underneath is built one item at a time from the noted landings rather than by prefix replacement. A copy within MEGA does not follow (the landings underneath are unknown; a known limitation) |
| Deletion | Normally an **`m` to the trash (Rubbish Bin)** (measured: succeeds). `delete_items` returns `TrashedItem{src: input path, trash: key}` (#2756). The key is the canonical boundary path at deletion time, `/<chain>/<handle>`, and `m` does not change the handle, so the end is the node, and what precedes it (the root if none) is the original parent. Permanent deletion (`d`) returns no key. `supports_trash_restore = true`. `restore_trashed` decides per item **after always catching up with the server regardless of the interval** (`sc`; if it cannot catch up, refetch with `f`. #2757) (it does not depend on the attribute `rr`. Measured: the attributes of a node sent to the trash with a plain `m` are only `n`, and `rr` is not attached — an attribute that clients such as the web version attach themselves): (1) the node does not exist / is at a different place outside the trash / the original parent does not exist / the original parent was moved to something other than the trash (Vault, etc.) → `PathNotFound` (it can no longer be restored = removed from the record), (2) it is already at the original place (the same chain as the key) → success (no `m` is sent), (3) the original parent is under the trash, or the original parent (or its ancestor) was moved to a different level inside the Cloud Drive (the current chain disagrees with the key. Restoring to the destination it moved to would deviate from the original path in the history and `Y` could not be resolved, PR#2770 review) → failure with the record kept (it can be restored with `Z` after returning the parent), (4) another node of the same name directly under the original parent → `AlreadyExists` (no `m` is sent. MEGA does not refuse a same name, so it is confirmed beforehand), (5) otherwise `m` to the original parent. `supports_permanent_delete = true` (`d`; does not go through the trash). `delete_items_partial` and `delete_items_permanently_partial` are overridden as a pair (#1764). It has no `remove_empty_dir` (#2029) — both `d` and `m` to the trash move the whole subtree, so a source folder that became empty by collapsing the hierarchy and moving remains (#2785) |
| Capabilities | Changing modification times is **unsupported** (`timestamp_change_support` is the default `None`). It has no `as_web_openable()` (issuing sharing links is out of scope). It has no `as_searchable()` either (search is a recursive walk by `ConnectionSearchBackend`) |
| Error mapping | The API's negative codes, HTTP statuses and reqwest errors are mapped to `AppError` (the table in `mega_filesystem/error.rs` is authoritative). `-3` (EAGAIN) uses exponential backoff, and `-4` (ERATELIMIT) waits and resends. Retries resend the same `id` and the same body (the server keeps idempotency by `id`) |

Outside the initial scope: browsing the trash and the Vault (restoring is supported with `Z` in #2756), sharing (sharing folders and links), changing modification times, server search,
overwriting a folder, and transfer to nodes of another account.

### WPD (MTP/PTP, #1401) mapping

Implemented (`infrastructure/wpd_filesystem/`). It handles a smartphone or digital camera connected over USB as `wpd://<device name>/<storage>/…`.
**It was put on ③ `ConnectionFileSystem<WpdProvider>`** — it has a session (the opened device), and can use the pool, disconnect detection,
one reconnect and `SessionLease` as they are. It is not a network, but it is the same as a connection-based one in that it is "opened and used".
It did not go through the shell namespace because `ShellFileSystem` has no route to read and write contents from a shell item, and because MTP's parsing name (`\\?\usb#…`) contains `\`, which would also break the computation of the parent.
Details: [`specs/filesystem/wpd.md`](../specs/filesystem/wpd.md).

| Element | Implementation |
|------|----------|
| Scheme and path | `wpd://<device name>/<storage>/…` (`VirtualPath::Wpd { device, path }`). It has neither a port nor authentication, so it is **not put into `REMOTE_SCHEMES`** (`parse_wpd` parses it as its own prefix). `ConnectionFileSystem::item_location` maps `"wpd"` to `Wpd` |
| Connection unit | One provider (`WpdProvider`) = one device (PnP ID). There are no credentials or saved connections (`connect` does not use `profile` / `credential`). The shared holder `WpdDevices` enumerates devices at every resolution and looks one up by name, and reuses a `ConnectionFileSystem` per PnP ID. When `connect` cannot open it (a PnP ID after unplugging), it is mapped to `AppError::DeviceNotConnected` (with `PathNotFound` as is, `try_exists` would assert "that place does not exist"). In use or not responding (`ERROR_BUSY` (after retrying) / `ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG` / `ERROR_SEM_TIMEOUT`) is `AppError::DeviceUnresponsive` (#2760). `Open` and the read side (listing, metadata, starting a download) retry up to 5 times at 200ms when refused with `ERROR_BUSY` (a concurrent request). If a read after opening is still refused, it is `AppError::DeviceBusy` (guidance that a transfer is in progress, #2759). A read that finds the device jammed (`ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG`, #3331) or that the driver gave up waiting for (`ERROR_SEM_TIMEOUT`, about 2 minutes on a locked phone, #3330) is `AppError::DeviceUnresponsive` |
| ID resolution | WPD objects are **pointed to by ID, not by path**. From the root (`DEVICE`) it enumerates children one level at a time and matches by name, accumulating the results in `ObjectIdCache` (path → ID). A name that is not in an enumerated folder gives `PathNotFound` without enumerating again. `list_dir` **always enumerates again and replaces the record**. A stale ID (`PathNotFound`) is looked up again just once (`with_object`). **On `connect` (when the device is reopened), all records are discarded** — MTP handles are not guaranteed to be preserved across sessions, and an old ID can point to a different object that really exists (in that case the operation succeeds and no signal for lookup again is raised) |
| Hierarchy | Directly under the root, only functional objects (storage) are shown. Nothing can be created directly under storage (the device's root) (`Unsupported`). Storage itself cannot be deleted |
| `open_read` | Wraps the stream of `IPortableDeviceResources::GetStream` (the default resource `WPD_RESOURCE_DEFAULT`) in `WpdReader` (`Read`) and holds one exclusively with a `SessionLease`. On a disconnect (`NotConnected`), `lease.poison()` |
| `open_write` | `WpdWriter`. If there is a `size_hint`, it starts creation with that length and writes directly. If not (the export route), it accumulates in a temporary file and fixes the length at the time of `flush` before sending. **It is finalized by `flush`, and a drop without `flush` is discarded** (it leaves no half-made object. The opposite of FTP's `FtpWriter`) |
| Overwrite | MTP has no "swap the contents", and depending on the device it does not let you create an object of the same name (measured on Android). **Rename the old object to a set-aside name → write under the intended name and finalize → delete the set-aside one** (on failure or cancel, restore the set-aside one to the original name). For a device that refuses renaming, it falls back to "create under the same name and finalize and then delete the old one". On either path the original is not deleted before the new contents are finalized. **If the same name is a folder or storage, `AlreadyExists` before writing** (the deletion of the old one is a recursive deletion, so letting it through would delete the folder together with its contents) |
| `create_dir` / `create_file` / `rename` | `create_dir` and `rename` give `AlreadyExists` for an existing same name (MTP can create same names side by side, so it stops first). `create_file` replaces an existing file with an empty file, and gives `AlreadyExists` if the same name is a folder. Rename is a rewrite of `WPD_OBJECT_ORIGINAL_FILE_NAME`, and gives `Unsupported` if the device refuses |
| `delete_one` | The device has no Recycle Bin (`supports_permanent_delete` is true). A folder is deleted recursively. As is the default of `ConnectionFileSystem`, normal deletion is set aside to the Virtual Trash. `remove_empty_dir` does not delete if there are children |
| `copy_one` / native | **It does not opt in** (`supports_native_transfer` is the default `false`). Few devices support `IPortableDeviceContent::Copy` / `Move` and Android's MTP does not accept them, so even within the same device it is left to the common layer's cross-FS streaming (copy = download + upload, move = copy + delete) |
| Changing modification times | Unsupported (`timestamp_change_support` is the default `None`) |
| `is_fatal_disconnect` | The default (`NotConnected` is attached by `io_error_of` from the disconnect HRESULT. It rides on `is_disconnect_io_error`) |
| COM | The device is created with **`PortableDeviceFTM`** (free-threaded marshaler aggregated). A `WpdSession` may be lent to another thread (with `PortableDevice` it gives `RPC_E_WRONG_THREAD` from anywhere other than the apartment that created it). Objects live in the **process's MTA** (held with `CoIncrementMTAUsage`, and the device is opened on an MTA thread. The entry point is `ComScope::new_mta`). The form that takes and releases an STA at every call had the apartment folded up right after opening on a worker thread, and gave `E_INVALIDARG` in the running application |
| Timeouts and pool | **No limit is applied to WPD operations** (there is no way to pass a timeout to `Open`, and `connect` does not use the pool's `timeout`. Waiting for an unresponsive device is left to the driver). The sessions left in the pool are 2 (MTP processes requests to one device serially) |
| Tests | The layers that do not touch COM are run with fakes: `ObjectSource` (ID resolution, caching, absence and lookup-again of stale IDs with a fake tree) and `UploadDevice` / `UploadStream` (finalization, discard, overwrite and cancel with a fake device). The mapping of HRESULTs is tested as a pure function. **Behavior on real devices (actual smartphones and cameras) is verified manually** |

The connection management dialog, thumbnails, native Copy/Move and changing modification times are outside the initial scope. Automatic reflection of plugging and unplugging was handled in #2758 ([WPD](../specs/filesystem/wpd.md) §3.1).

---

## 5. Precedents (existing code worth referring to)

| Precedent | Location | What it is an example of |
|------|------|-----------|
| `ConnectionProvider` | `domain/connection_provider.rs` | The trait for the specific points of a connection-based protocol |
| `ConnectionFileSystem<P>` / `ConnectionPool<P>` | `infrastructure/connection_filesystem.rs`, `.../connection_filesystem/pool.rs` | The generic body and connection pool of the connection-based one |
| `MockConnectionProvider` | `infrastructure/connection_filesystem/mock.rs` | A template for a provider implementation + disconnect-injection tests |
| `RestCloudFileSystem<P>` / `CloudProvider` | `infrastructure/rest_cloud_filesystem.rs` | The HTTP-REST generic body and trait |
| `Credential` / `ConnectionProfile` | `domain/credential.rs`, `domain/connection_profile.rs` | Common abstractions for credentials and connection profiles (#885) |
| `DpapiCredentialStore` / `JsonConnectionProfileStore` | `infrastructure/credential/` | DPAPI-protected storage of credentials and JSON persistence of profiles |
| `SchemeProvider` / `build_scheme_providers()` | `application/navigator/scheme_provider.rs` | Registry-based dispatch for scheme → FS resolution |
| `SeafileFileSystem` | `infrastructure/seafile_filesystem/` | A Web API type FS that does not ride on the three foundations (pre-checks conflicts; display name ≠ boundary path segment). A template for the live verification `live_server_test.rs` |
| `MegaFileSystem` | `infrastructure/mega_filesystem/` | An end-to-end encrypted FS (fetches the whole tree, follows by `sc` differences, TTL is the fallback route, segments are handles at every level, only the session is saved). Live verification resumes a saved session |

---

## 6. Verification steps

1. `cargo check` — there are no compile errors.
2. `cargo clippy --all-targets -- -D warnings` — there are no warnings, including in test code.
3. `cargo test` — the unit tests of the provider / foundation pass.
4. (If a real protocol was wired up) access it by its scheme, and confirm that list / open / copy / move / delete /
   upload and automatic reconnection after a connection break work.

[`ConnectionPool`]: ../../../src/infrastructure/connection_filesystem/pool.rs
[`Credential`]: ../../../src/domain/credential.rs
