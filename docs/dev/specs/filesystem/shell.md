# Shell Namespace

The specification of `ShellFileSystem`, the file system behind the places of the Windows shell
namespace — This PC, the Recycle Bin, Network, Control Panel, libraries and the `shell:` folders:
which places it serves, how it enumerates them and builds each row, how it takes attributes and
values, what it can and cannot do, and how the operations started in such a place reach the real
items.

The implementation is `src/infrastructure/shell_filesystem.rs`. The operations on the items of the
Recycle Bin live in `src/infrastructure/local_filesystem/shell_action.rs`, shared with the local
file system. This document is the map; the details it links to stay in their own documents:

| Topic | Document |
| --- | --- |
| The `Shell` variant of `VirtualPath` and its parent rule | [Path Handling](path_handling.md) §2.3, [VirtualPath](../../architecture/virtual_path.md) |
| Restore, delete inside the bin and emptying it | [Local File System Operations](local.md) §6 |
| Searching the Recycle Bin | [Search Backends](../../development/search_backends.md) (Recycle Bin backend) |
| The servers added to Network | [SMB](smb.md) §9 |
| How each listing kind resolves the FS of its rows | [ListView](../ui/listview.md) (source resolution) |
| The rule on `FileItem::attributes` every file system follows | [FS Implementation Requirements](../../development/filesystem_requirements.md) |
| What the user sees for each command | [Command Specification](../operations/commands.md) |

---

## 1. Places and how they are reached

### 1.1 Which paths are Shell paths

A path is `VirtualPath::Shell(parsing_name)` when its string starts with `::{` or `shell:`
(`VirtualPath::is_shell_parsing_name`), or when it has the persisted form `shell://<parsing name>`
(`from_string` strips the prefix). The string is the shell's own parsing name and is passed to
`SHCreateItemFromParsingName` unchanged.

| Place | Parsing name |
| --- | --- |
| This PC | `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` |
| Recycle Bin | `::{645FF040-5081-101B-9F08-00AA002F954E}` (`RECYCLE_BIN_PARSING_NAME`) |
| Network | `::{F02C1A0D-…}` (`NETWORK_SHELL_PARSING_NAME`) |
| Any `shell:` folder | `shell:Desktop`, `shell:Downloads`, `shell:RecycleBinFolder`, … |

The places reach a tab from several sides, and all of them build the same variant:

- **Parents.** The parent of a drive root (`C:\`) is the "Drives" section, but the parent of a
  server-only UNC path `\\HOST` is the Network node (`VirtualPath::parent`, #1489). The parent of a
  Shell path is the part before its last `\`, or none (the top of the hierarchy).
- **Rows.** A row of a Shell listing carries its parsing name as its path (§3), and
  `child_for_listing_item` opens a row whose path starts with `::{` or is absolute as that path, not as
  `current\name` — so stepping into a drive of This PC lands on `C:\` (`Physical`), and into
  Control Panel lands on its `::{…}`.
- **Commands and the tree.** "Open the Recycle Bin", the tree's Recycle Bin and Network nodes
  ([TreeView](../ui/treeview.md)), the address bar, argv / IPC and the jump list.

### 1.2 One instance, one provider

The router hands every `VirtualPath::Shell` to `ShellSchemeProvider`, which returns the one
`ShellFileSystem` built at startup (`main.rs`, `ShellFileSystem::with_network_hosts`). `resolve`
checks the place with `exists` (§6) and fails with `AppError::PathNotFound` when the parsing name
does not resolve, so navigating to a nonexistent CLSID stops there, before any enumeration. Only the
per-location resolution (`resolve_unverified`, #2138) skips the check.

### 1.3 Normalization on navigation

`Navigator::resolve_location` — the merge point of `prepare_set_path` and `set_path` — rewrites two
kinds of Shell path before the place is opened, so that a place has one identity whatever route
named it:

| Input | Rewritten to | Why |
| --- | --- | --- |
| A Shell place that is a real folder (`shell:Downloads`, `shell:SendTo`, `shell:Fonts`, the `::{This PC}\::{Downloads}` form) | `Physical(<real path>)`, resolved again through the router (#2299) | `ShellFileSystem` can be neither read nor written; opened as Shell, sync, comparison and writing would not work |
| A `shell:` alias of a namespace place (`shell:RecycleBinFolder`, `shell:MyComputerFolder`, `shell:Libraries`, …) | `Shell(<::{CLSID} form>)` (#2416) | The Recycle Bin context (`is_recycle_bin`) and the path-keyed settings match by parsing name; under the alias, restore, delete inside the bin and search would not work |

The decisions are the file system's (`FileSystem::filesystem_location` /
`FileSystem::namespace_parsing_name`), implemented by `shell_location_filesystem_path` and
`shell_location_namespace_parsing_name`:

- **Real folder** — the item has `SFGAO_FILESYSTEM`, `IShellItem::GetParent` succeeds, and
  `SIGDN_FILESYSPATH` is an absolute path. **The root of the namespace is excluded:**
  `shell:Desktop` returns `C:\Users\<u>\Desktop`, but has no parent and lists This PC, the Recycle
  Bin and the like besides the files (113 rows against 74 in the real folder, measured 2026-09-28),
  so it stays Shell. Whether the listing equals the real folder is not examined otherwise —
  `shell:Fonts` (153 families against 402 files) is normalized too. A library item lacks
  `SFGAO_FILESYSTEM` and stays Shell.
- **Alias** — the input starts with `shell:`, `SIGDN_DESKTOPABSOLUTEPARSING` starts with `::{`, and
  the two differ. A path that arrives as `::{…}` is already canonical and does not touch COM.

Back, forward and reload do not normalize: a tab whose first enumeration of an alias failed keeps
the alias. The operations therefore judge the bin by its rows as well (§8.2).

Navigating **into** the Recycle Bin is refused: a path below the bin (`::{645FF040-…}\<name>`) or
the internal representation `C:\$Recycle.Bin\{SID}\$R…` is `is_recycle_bin_internal` and does not
open (#1672). The check is not in `resolve_location` but in `prepare_set_path`, before and after the
normalization, and in `FileExecuteController::open_file_item` for an item that is opened; the
synchronous `set_path` does not look at it. The unit the shell can restore is only the entry
directly under the bin.

---

## 2. Capabilities

| Capability | Answer | Notes |
| --- | --- | --- |
| `list_directory` / `get_item` / `exists` / `get_display_name` | Yes | §3–§6 |
| `as_shell_actionable` | Yes | Open, edit, properties, and the four Recycle Bin operations (§7) |
| `as_searchable` | Yes, **for the Recycle Bin only** | §7.2 |
| `filesystem_location` / `namespace_parsing_name` | Yes | §1.3 |
| `as_writable` | No | Nothing is written through this file system (§8) |
| `open_read` | No | A shell item has no content stream. This is why a phone shown under This PC is reached through [WPD](wpd.md), not here |
| `as_watchable` | No | The listing is not watched; the existence probe skips Shell places too (#1310 / #2164, [Directory Watching](../../architecture/directory_watcher.md)) |
| `list_drives` | Empty | |

Commands that write into the current place (new folder, paste) are therefore disabled in every
Shell place. Commands that change the selected rows are a different matter: §8 shows where they are
carried to another file system.

---

## 3. Enumeration

### 3.1 The route

`list_directory` parses the path with `SHCreateItemFromParsingName`, binds `BHID_EnumItems` to get
an `IEnumShellItems`, and takes the children one at a time with `Next`.

| Failure | Error |
| --- | --- |
| The parsing name does not resolve (a nonexistent CLSID) | `AppError::PathNotFound` |
| It resolves but cannot be bound to the enumeration handler (a plain file, some namespaces) | `AppError::ShellEnumUnsupported(<display name>)` — a toast with the name only; the HRESULT goes to the log (#1572) |

There is no second route. Binding `BHID_SFObject` and calling `IShellFolder::EnumObjects` gave the
same result on every one of more than 120 items under the desktop (measured 2026-08-12).

The whole result is handed to the sink in **one batch**, and the cancel flag is not consulted: the
Recycle Bin with more than 3300 items is enumerated in 0.3 seconds (#1564). The enumeration runs on
a job worker thread, STA-initialized by `ComScope`.

### 3.2 What each row carries

| `FileItem` field | Source |
| --- | --- |
| `name` | `SIGDN_PARENTRELATIVEFORUI`, falling back to `SIGDN_NORMALDISPLAY`. In the Recycle Bin `SIGDN_NORMALDISPLAY` is the **full original path**; the former is the file name. Elsewhere the two were measured equal (`Local Disk (C:)`) |
| `path` | `SIGDN_DESKTOPABSOLUTEPARSING`, read **losslessly** as an `OsString` (#1789) |
| `file_type` | `classify_shell_item` (§4) |
| `size` / `last_modified` / `created` | The property store (§5.3); 0 / none when the namespace has no value |
| `attributes` | `merge_attributes` of the SFGAO bits and the real attributes (§5) |
| `reparse_tag` | Looked up for rows with a real reparse point (§5.4) |

The **path is the identity of the row**. It is the real path for anything on the file system —
`C:\` for a drive of This PC, `C:\Users\<u>\Desktop\a.txt` for a file on `shell:Desktop`,
`C:\$Recycle.Bin\<SID>\$R….txt` for an item of the Recycle Bin — and a `::{…}` form only for items
that have no real counterpart (Control Panel applets, This PC itself). A name may contain a lone
surrogate (#1563); converting the path through `String` would point at a place that does not exist
and merge two rows into one, so only the display name is converted lossily (`pwstr_to_string`) and
the path never is (`pwstr_to_os_string`). Every method that takes a path (`exists`, `get_item`,
`get_display_name`, execution) widens it from `OsStr` directly.

### 3.3 Network: known servers added

When the path is exactly the Network folder and the instance was built `with_network_hosts`, the
servers the user already uses are appended as `\\HOST` rows (`supplement_listing`, #2561). The rules
— sources, the SMB-only filter, deduplication — are in [SMB](smb.md) §9. Every route that lists
Network (the listing, tree expansion, the breadcrumb flyout) goes through this one enumeration, so
the rows are the same everywhere.

---

## 4. Item kind

`classify_shell_item` alone decides the `FileType` of a row, for `list_directory` and `get_item`
alike — two answers would make stepping in from the list and typing the path behave differently.

| Item | Kind | What a double-click does |
| --- | --- | --- |
| No `SFGAO_FOLDER` (`.lnk`, Internet Options, …) | `ShellNamespace` | Executes it (§7.1) |
| `SFGAO_FOLDER`, and `SFGAO_FILESYSTEM` (real folders, drives, items of the bin) | `Directory` | Opens it |
| `SFGAO_FOLDER` without `SFGAO_FILESYSTEM`, judged a **page** | `ShellNamespace` | Executes it |
| `SFGAO_FOLDER` without `SFGAO_FILESYSTEM`, otherwise | `Directory` | Opens it |

A **page** is a namespace folder that has nothing to list: a Control Panel applet such as Power
Options (#1580). Explorer draws such a page in its own frame; NextFiler cannot host another place's
view, so it runs the default verb instead. The bits cannot tell a page from a list — Power Options
and Programs and Features both have `0xA0000004`, every bit equal — so it is judged by two
observations, and only both together decide (`has_columns_and_listing_mean_a_page`):

| Detail columns beyond the name | Enumeration | Example | Kind |
| --- | --- | --- | --- |
| None | Empty | Power Options, AutoPlay, Default Programs, Credential Manager | Page |
| None | Not empty | Control Panel (root) | Folder |
| Some | Empty | An empty Recycle Bin, an empty library, an empty real folder | Folder |
| Some | Not empty | Programs and Features, This PC | Folder |

The columns are the headings `IShellFolder2::GetDetailsOf(NULL, 1)` returns — static information of
the folder implementation, present even when the folder is empty. **The columns are asked first,
and the enumeration only when there are none.** This order is a requirement, not an optimization:
enumerating Network took 2.24 seconds and returned nothing on the development machine, while its
columns answered in 3 ms (measured 2026-08-15). `get_item` runs on the UI thread, and measuring the
enumeration first would freeze it and open Network as a page. The enumeration probe takes one item
by the same route as `list_directory`, so a folder judged empty is empty when opened. The two
probes fail in opposite directions: when the columns cannot be asked (no `IShellFolder2`), the item
is a folder; when the enumeration handler cannot be bound (the `0x80070490` of #1572), it lists
nothing, so an item without columns that also cannot be enumerated is a page and is executed.

---

## 5. Attributes and values

### 5.1 The SFGAO query

`GetAttributes` is asked with `SFGAO_QUERY_MASK` only: the five bits that are converted
(`SFGAO_FOLDER` / `HIDDEN` / `SYSTEM` / `ENCRYPTED` / `COMPRESSED`) plus `SFGAO_FILESYSTEM`, which is
used for classification and never stored. Asking for every bit is forbidden: the result holds only
the bits asked for, and a wide mask brings in bits that invalidate the shell's cache
(`SFGAO_VALIDATE`), cost a probe (`SFGAO_HASSUBFOLDER`), or end up in `attributes` (#1564).

### 5.2 From SFGAO to `FILE_ATTRIBUTE_*`

`FileItem::attributes` holds `FILE_ATTRIBUTE_*` bits, and the SFGAO values collide with them:
`SFGAO_CANMOVE` is `0x2`, the value of `FILE_ATTRIBUTE_HIDDEN`, and every item of the Recycle Bin is
movable. Storing SFGAO as is made the whole bin hidden and the list empty (#1564). The bits are
therefore converted one by one (`sfgao_to_file_attributes`):

| SFGAO | Becomes |
| --- | --- |
| `SFGAO_FOLDER` | `FILE_ATTRIBUTE_DIRECTORY` |
| `SFGAO_HIDDEN` | `FILE_ATTRIBUTE_HIDDEN` |
| `SFGAO_SYSTEM` | `FILE_ATTRIBUTE_SYSTEM` |
| `SFGAO_ENCRYPTED` | `FILE_ATTRIBUTE_ENCRYPTED` |
| `SFGAO_COMPRESSED` | `FILE_ATTRIBUTE_COMPRESSED` |
| `SFGAO_LINK` | Nothing — a `.lnk` is not a reparse point, and mapping it would trip the reparse guard of the recursive walk (#1402) |
| `SFGAO_READONLY` | Nothing — on a folder it means "nothing can be created inside", a namespace capability, not the file's read-only bit |

### 5.3 The real attributes and the other values

The size, the modification and creation times and the real file attributes come from one property
store, `IShellItem2::GetPropertyStore(GPS_FASTPROPERTIESONLY)`, read with `PKEY_Size`,
`PKEY_DateModified`, `PKEY_DateCreated` and `PKEY_FileAttributes` (`read_item_properties`, #1571 /
#1500):

- **`GPS_FASTPROPERTIESONLY`, never `GPS_DEFAULT`.** For an item with no value the default goes to
  the real item; one unreachable NAS drive on This PC blocked for 513 ms. `get_item` runs on the UI
  thread.
- **One store, opened once.** The cost is in opening the store, not in the `GetValue` calls: 547
  items of the bin took 44 ms this way and 64 ms with the per-property getters of `IShellItem2`,
  which also cannot choose the flag. A new property belongs inside this function.
- A namespace without values (Control Panel) falls to the defaults.

`merge_attributes` alone decides what goes into `attributes`:

- `DIRECTORY`, `HIDDEN` and `SYSTEM` come **from SFGAO only** (`NAMESPACE_OWNED_ATTRIBUTES`). The
  real attribute of a volume root is `0x16` (hidden, system, directory) — taken from there, every
  drive would vanish from This PC while hidden files are not shown, which Explorer does not do
  either.
- Every other bit — `READONLY`, `ARCHIVE`, `REPARSE_POINT`, … — comes from the real attributes, the
  only place the shell exposes them.
- `0xFFFFFFFF` (`INVALID_FILE_ATTRIBUTES`) is treated as no value. It appears as is for a DVD drive
  without media and for an unreachable NAS drive, and taken as bits it would set hidden, reparse
  and directory at once.

`DIRECTORY` in `attributes` is not the answer to "can it be opened" — §4 is — and no consumer reads
it.

### 5.4 Reparse tags

The property store has no reparse tag. A row whose merged attributes have `REPARSE_POINT` **and**
whose path is absolute gets its tag from one local lookup (`local_filesystem::query::get_item`,
`reparse_tag_of`, #2407); every other row, and a failed lookup, has 0. Without the tag a
deduplicated file would be skipped by the recursive walk when a job descends through this file
system (§8.3). The cut-off (`needs_reparse_tag_lookup`) keeps the lookup off the great majority of
rows, which matters because `get_item` is called on the UI thread.

---

## 6. Single-item calls

| Method | Route | Notes |
| --- | --- | --- |
| `exists` | `SHCreateItemFromParsingName` succeeds | No enumeration; a failure is `false` |
| `get_item` | Parse, then the same classification, attributes and values as a row | The row's path is the input path, not the parsing name read back |
| `get_display_name` | `SIGDN_NORMALDISPLAY` | Used by the breadcrumb |
| `filesystem_location` / `namespace_parsing_name` | §1.3 | One parse and one or two attribute / name calls; resolving a parsing name was measured at 0.1–26 ms (2026-09-27) |

All of them can be called on the UI thread, which is initialized for COM at startup. The two free
functions behind §1.3, and `shell_location_is_filesystem` (whether a Shell place is a real folder,
asked by commands that need one, #2298), hold their own `ComScope`, so they also work on a thread
that is not.
`exists` does not, and `try_exists` is the default `Ok(exists())`: on a worker without COM a live
place would read as definitely absent, which is why the existence probe skips Shell places (§2).

---

## 7. Shell actions and search

### 7.1 Opening, editing, properties

| Method | Route |
| --- | --- |
| `execute` | `ShellExecuteW` with the default verb and the parsing name, `SW_SHOWNORMAL` |
| `edit` | `ShellExecuteW` with `edit`, `SW_SHOW` |
| `show_properties` | Shared with the local FS: the parsing name is resolved to a PIDL and opened with `ShellExecuteExW` + `SEE_MASK_INVOKEIDLIST` (the `properties` verb fails through `ShellExecuteW`, #1514) |

A return value of 32 or less is an `AppError::Io`. An external viewer configured by the user is
refused for rows of this file system (`ViewerBlocked::NotLocal`), since the path is a parsing name a
process cannot open (#1278).

### 7.2 The Recycle Bin

| Method | Route |
| --- | --- |
| `restore_items` / `restore_all_items` | `undelete` verb |
| `delete_recycle_bin_items` | `delete` verb |
| `empty_recycle_bin` | `SHEmptyRecycleBinW` |

These are the implementations in `shell_action.rs`, shared with the local file system; the rows are
matched by their real `$R` path. How each works and how its result is measured is in
[Local File System Operations](local.md) §6.

**Search** is taken on only when the base is the Recycle Bin itself and the query needs nothing but
a flat listing (`supports_search`: no `content:`, no `empty:folders`); `search` is then
`list_directory` of the bin, and `SearchFileSystem` applies the conditions. The bin is the one place
whose original names are visible only through the shell, and only its direct entries can be
restored, so it is not recursed. Other Shell places answer "cannot search from this location". The
backend and the condition table are in [Search Backends](../../development/search_backends.md).

---

## 8. How operations reach the real items

`ShellFileSystem` writes nothing and reads no content, so an operation started in a Shell place
either goes to the shell (§7), is carried by another file system, or is refused. Which one depends
on the kind of place, decided from the current path alone:

| Place | Predicate | Kind |
| --- | --- | --- |
| The Recycle Bin, and a search based at it | `VirtualPath::is_recycle_bin` | §8.1 |
| Any other Shell place (`shell:Desktop`, This PC, Control Panel, …) | `FileOperationController::is_shell_listing` (`is_shell() && !is_recycle_bin()`) | §8.2 |

### 8.1 Inside the Recycle Bin

| Operation | What happens |
| --- | --- |
| Delete, permanent delete | Both become the `delete` verb on the selected entries (`delete_recycle_bin_selection`, #1600); there is no point in sending an item of the bin to the bin |
| Restore, restore all, empty | §7.2 |
| Copy, move, link, transfer to a bookmark, drop on a pane | Refused (`SourceResolveFailure::RecycleBinItems`, #2408). The row is the internal `$R` representation; looked up on the local FS it would be copied under its obscured name, and a move would leave its `$I` record behind. "Restore" is the way out |
| Drag to another application, copy or cut to the OS clipboard | Nothing is handed over: no `CF_HDROP` is built from the rows (`drag_source_local_paths`) and no virtual stream either (`selected_virtual_source`). The clipboard commands answer with the copy-unsupported / cut-local-only toast |
| Compress | Refused as unsupported — the bin takes the route of §8.3, and this file system cannot compress |
| Rename, duplicate, timestamps | Disabled — the bin's items have no `rename` verb, and the current file system is not writable |

### 8.2 Other Shell places: rows carried by the local FS

The rows of a Shell place other than the bin are real paths (§3.2), so the operations that take the
selection resolve **each row to the local file system** instead of the pane's file system
(`shell_listing_sources`, #2408 / #2414):

- A row in the bin's internal form is refused as a bin item — this catches a place that is the bin
  under an alias that was not normalized (§1.3).
- A row whose path is not an absolute real path (`::{…}`: Control Panel items, This PC) fails the
  whole selection (`SourceResolveFailure::NotFileSystemRows`, with the count and the first name).
  Carrying the rest would transfer part of the selection silently.
- The name carried is **the last component of the path**, not the row's display name. The display
  name may lack the extension or be the localized alias of `desktop.ini`, and a link or a restored
  file would be created under it.

| Operation | Notes |
| --- | --- |
| Copy, move, link, delete, transfer to a bookmark | `selection_sources_inner` → `shell_listing_sources` |
| Rename, batch rename, inline rename | `shell_listing_rename_target` (the inline edit: `shell_listing_row`); a root row (`C:\` on This PC) is refused. The inline edit checks the row again on commit, since `Tab` moves to a neighbor without the entry gate |
| Lift folder contents | Into the rows' **common parent**; refused when the parents differ |
| Compress, extract | `shell_listing_compress_target` / `shell_listing_extract_target`; the archive is created in the rows' common parent, and compressing rows with different parents is refused |
| Drag out, copy to the OS clipboard | `CF_HDROP` of the real paths (`drag_source_local_paths`); no virtual stream is made from this file system |

The Undo record of a move uses the rows' common parent as the place to return to.
`shell:Desktop` mixes the user's and the public desktop, so when the parents differ the move is
recorded as irreversible.

The command availability follows the same predicate, so a command is never enabled only to fail:
`CommandContext::rows_resolve_own_fs` enables move and delete, and `CommandContext::shell_listing`
enables rename, batch rename and lift, although the current file system is not writable.

### 8.3 Everything else: the pane's file system

An operation that takes its target through `selection_operation_target` gets the pane's
`ShellFileSystem` with the selection. Commands that change the target (duplicate, timestamps) are
disabled, because the target is not writable. Commands that only read descend **through this file
system**: it can enumerate a real folder by its absolute path, so folder size works on a folder of
`shell:Desktop`, and the reparse tags of §5.4 keep its walk correct. A command that needs the
contents of a file fails at `open_read` — duplicate search on this route finds its candidates but
cannot read them (#2408).

---

## 9. Threads and COM

Every call needs COM on the calling thread:

- **Job workers** — `JobManager` initializes each worker as STA through `ComScope`; enumeration and
  search run there.
- **The UI thread** — initialized at startup. `get_item`, `exists`, `get_display_name`,
  `filesystem_location` and `namespace_parsing_name` are called there, which is why §4 and §5 keep
  every probe on the fast side.
- **Other threads** — only the three free functions of §6 initialize COM for themselves. A worker without COM
  must not call into this file system (§6).

---

## 10. Tests

The COM route is exercised against the real shell by `live_shell_tests`: This PC, Network, Control
Panel, known folders (`shell:Downloads`, `shell:Fonts`, `shell:Personal`), temporary real folders,
and the Recycle Bin (a test sends a file there). A test whose place does not resolve on the machine
is skipped. The decisions themselves are pure functions with their own tests. The table lists the
tests by topic; it is a selection, not every test in the file.

| What | Tests |
| --- | --- |
| Enumeration and its failures | `this_pc_enumerates_at_least_one_drive`, `plain_file_is_reported_as_not_enumerable`, `nonexistent_clsid_fails_at_parse_not_at_enumeration` |
| Values and attributes of real rows | `listing_carries_size_modified_and_real_attributes`, `listing_carries_the_creation_time_from_the_property_store`, `listing_carries_the_reparse_tag_of_real_items`, `drives_never_carry_hidden_or_the_failure_value` |
| Classification (§4) | `a_control_panel_applet_is_not_navigable`, `namespace_folders_with_contents_stay_navigable`, `an_empty_real_folder_stays_navigable`, `containers_that_can_legitimately_be_empty_keep_their_columns`, `the_network_node_is_settled_by_its_columns`, `a_control_panel_applet_has_no_columns_to_show`, `classification_does_not_make_listing_slow`, and the pure `a_page_needs_both_no_columns_and_nothing_to_list`, `the_listing_is_not_measured_once_columns_settle_it`, `only_non_filesystem_folders_are_probed` |
| Reparse tag lookup (§5.4) | `only_reparse_rows_with_a_real_path_are_looked_up` |
| Normalization (§1.3) | `filesystem_bit_splits_namespaces_from_real_folders`, `filesystem_location_resolves_known_folders_but_not_the_desktop_root`, `namespace_parsing_name_maps_shell_aliases_to_the_clsid_form` |
| Recycle Bin rows and search | `a_recycle_bin_row_names_exactly_its_own_item`, `the_shell_does_not_resolve_a_path_below_the_bin`, `only_the_recycle_bin_is_searchable_through_the_shell`, `conditions_that_need_more_than_a_flat_listing_are_declined`, `the_matcher_keeps_items_that_carry_a_timestamp` |
| Attribute conversion (§5) | `capability_bits_do_not_leak_into_attributes`, `recycle_bin_items_are_not_hidden`, `shell_link_does_not_become_a_reparse_point`, `shell_readonly_does_not_become_a_file_attribute`, `the_attribute_mask_covers_exactly_the_bits_the_conversion_consumes`, `namespace_owned_bits_are_all_supplied_by_sfgao`, `the_failure_value_of_get_file_attributes_is_not_carried`, `a_drive_root_does_not_become_hidden_from_its_real_attributes` |
| Network supplement (§3.3) | `network_listing_is_supplemented_with_known_hosts`, `other_listings_and_unsupplied_fs_are_left_as_is`, `shell_fs_does_not_supplement_other_locations` |
