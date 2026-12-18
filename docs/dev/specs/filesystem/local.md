# Local File System Operations

The specification of how `LocalFileSystem` carries out each operation on local drives, network
drives and UNC paths: which Windows API it goes through, how the Recycle Bin, UAC elevation,
attributes, timestamps and links are handled, and what it reports when part of an operation fails.

The implementation is `src/infrastructure/local_filesystem.rs` (the trait implementations, one
short method each) and the modules under `src/infrastructure/local_filesystem/`, where the bodies
live. This document is the map from an operation to its route; the details it links to stay in
their own documents:

| Topic | Document |
| --- | --- |
| Long paths, the `\\?\` form, names the shell cannot address | [Path Handling](path_handling.md) §4.8 |
| What each elevation prompt looks like, measured | [UAC Elevation](../operations/elevation.md) |
| Jobs, lanes, progress, the native / streaming choice | [File Operation Jobs](../../architecture/file_operation_jobs.md) |
| The Undo records each operation leaves | [Undo / Redo](../../architecture/undo_redo.md) |
| What the user sees for each command | [Command Specification](../operations/commands.md) |
| Compress and extract | [Archive Format Providers](../../development/archive_providers.md) |
| The Recycle Bin and other shell places as a file system | [Shell Namespace](shell.md) |
| The trait contract every file system meets | [FS Implementation Requirements](../../development/filesystem_requirements.md) |

---

## 1. Routes at a glance

There are three routes. Each step of a write goes through one of them, and some operations chain two
(a duplicate, a creation that falls back to the shell, a permanent deletion of an abnormal name):

- **Shell** — `IFileOperation` (`CopyItem` / `MoveItem` / `RenameItem` / `DeleteItem` /
  `NewItem`). Only this route can show the overwrite confirmation, send to the Recycle Bin, keep
  the shell's own Undo, notify Explorer and **elevate** (the shell shows the prompt and UAC;
  NextFiler never elevates itself).
- **Shell verb** — `IContextMenu::InvokeCommand` on an item of the Recycle Bin namespace
  (`undelete` / `delete`), and `SHEmptyRecycleBinW`. Used only inside the Recycle Bin.
- **Direct API** — `std::fs` and kernel32 (`MoveFileExW`, `SetFileTime`, `SetFileAttributesW`,
  `FSCTL_*`, …). It cannot elevate: an access denial at a local path becomes
  `AppError::WriteAccessDenied` (`write_denied::admin_required_or`, #2343), and at a network path
  it stays the plain I/O error, since elevation would not fix it there. Two exceptions: a
  `DecryptFileW` denial is `AppError::DecryptKeyUnavailable` (another user's EFS key, #2668), and
  `remove_empty_dir` returns its error unmapped.

| Operation | `WritableFileSystem` method | Body | Route | Elevates |
| --- | --- | --- | --- | --- |
| Copy | `copy_items` / `copy_items_partial` | `transfer::transfer_items` | Shell `CopyItem` | Yes, except in unattended mode |
| Move | `move_items` / `move_items_partial` | `transfer::transfer_items` | Shell `MoveItem` | Yes, except in unattended mode |
| Duplicate | `duplicate_item` | `transfer::duplicate_item` | Shell `CopyItem` under a temporary name, then `MoveFileExW` (shell `RenameItem` on access denial) | Yes (twice) |
| Rename / batch rename | `rename` / `rename_batch` | `crud::rename_batch` | Shell `RenameItem`; `MoveFileExW` for names the shell cannot address | Yes (shell part) |
| Rename without elevation | `rename_without_elevation` | `crud::rename_without_shell` | `MoveFileExW` | No |
| Send to the Recycle Bin | `delete_items` / `delete_items_partial` | `crud::delete_items_partial` → `run_delete` | Shell `DeleteItem` with `FOF_ALLOWUNDO`, two passes | Yes (second pass) |
| Permanently delete | `delete_items_permanently` / `…_partial` | `crud::delete_items_permanently_partial` → `run_delete` | Shell `DeleteItem` without `FOF_ALLOWUNDO`, two passes; direct API for names the shell cannot address | Yes (second pass) |
| Permanently delete without elevation | `delete_permanently_without_elevation` | `crud::delete_items_permanently_without_elevation` → `run_delete` | First pass only | No |
| Remove an empty folder | `remove_empty_dir` | `crud::remove_empty_dir` | `std::fs::remove_dir` | No |
| New folder | `create_dir_impl` | `crud::create_dir` | `std::fs`; shell `NewItem` only on access denial | Yes (fallback) |
| New file | `create_file` | `crud::create_file` | `std::fs` (`create_new`); shell `NewItem` only on access denial | Yes (fallback) |
| Attributes | `set_attributes` / `set_attributes_masked` | `crud::set_attributes_masked` | `SetFileAttributesW`, `FSCTL_SET_COMPRESSION`, `EncryptFileW` / `DecryptFileW` | No |
| Timestamps | `update_timestamps` / `read_timestamps` | `crud::update_timestamps` / `crud::read_timestamps` | `SetFileTime` on the item itself | No |
| Unblock (Mark of the Web) | `remove_zone_identifier` | `crud::remove_zone_identifier` | Deletes the `Zone.Identifier` stream | No |
| Mark a received file (Mark of the Web) | `write_zone_identifier` | `crud::write_zone_identifier` | Writes the `Zone.Identifier` stream on a file a streaming copy landed (#3213) | No |
| Create a link | `create_link` | `link::create_link` | `std::fs::hard_link`, `symlink_file` / `symlink_dir`, `FSCTL_SET_REPARSE_POINT` | No |
| Write a file | `open_write` / `open_overwrite_existing` | `local_filesystem.rs` | `std::fs` | No |
| Adjust the ACL after a transfer | `adjust_transfer_acl` | `acl::adjust_transfer_acl` | `SetNamedSecurityInfoW` | No |
| Compress / extract | `compress_items` / `extract_items` | `archive` | Direct API | No |

The capability answers that steer the job layer are fixed for this file system:

| Method | Answer | Why |
| --- | --- | --- |
| `supports_permanent_delete` | `true` | Removing `FOF_ALLOWUNDO` guarantees the item is not in the Recycle Bin (#862) |
| `supports_virtual_trash(path)` | `true` for UNC paths, network drives and removable drives | The shell's Recycle Bin is not available there, so a delete would be permanent (#1434; §5.4) |
| `can_move_to_trash(path)` | `false` for a path with a name the shell cannot address, or a full path of `MAX_PATH` (260) UTF-16 units or more on a location with a Recycle Bin. Stays `true` on UNC paths, network drives and removable drives | The Recycle Bin is a shell feature (#1706). The shell deletes a too-long path permanently and silently (#3048; §5.2); on the locations without a Recycle Bin the Virtual Trash takes the item (#1434) |
| `native_move_rewrites_data(srcs, dest)` | `true` when any source is on another volume than `dest` | The shell carries out such a move as a copy plus a delete (#2621; §2.4) |
| `supports_exclusive_create` | `true` | `create_file` opens with `create_new` (#1391) |
| `timestamp_change_support` | `All` | `SetFileTime` sets creation, modification and access times (#939) |
| `supports_attribute_change` / `supports_zone_identifier_removal` / `supports_link_creation` | `true` | Only the local file system has attributes, alternate data streams and links |

### 1.1 How a path is handed to each route

Every per-item operation resolves its path in one of two forms, and the form decides which item is
touched:

- The **shell route** passes the ordinary form to `SHCreateItemFromParsingName`, which does not
  accept `\\?\`. A name the shell cannot address (a trailing period or space, a bare reserved
  device name) is **removed before it is handed over** with
  `win32_path::has_shell_unaddressable_component`: the shell would drop the trailing period and
  resolve the neighbor (`dot.` → `dot`), so a copy would carry, and a move would move, an item the
  user did not choose.
- On the **direct route**, the operations that touch an **existing item** held from the list — the
  streams (§10), attributes and timestamps (§8), `remove_empty_dir` — anchor a relative path to the
  current directory, normalize it, and convert it to the form that points at "that very item" even
  when its name is abnormal, with `\\?\` so paths beyond `MAX_PATH` work (`crud::resolved_target`
  followed by `win32_path::existing_item_path` / `existing_item_wide`; together
  `crud::resolved_item_path`; #1327 / #1727). `rename_without_shell` normalizes and converts the
  same way but does not anchor a relative path. Creation (§7) and links (§9) only normalize and
  pass the ordinary form, since the new name has already been validated as a normal name.

The rules and the measurements behind them are in [Path Handling](path_handling.md) §4.8.

---

## 2. Copy and move

### 2.1 When this route is used

The job layer calls `copy_items_partial` / `move_items_partial` only for a **native transfer**: the
source and the destination resolve to the same `LocalFileSystem` instance (`use_native_transfer` in
`job_manager/jobs.rs`). The application creates one instance in `main.rs`, so every transfer
between local locations, network drives and UNC paths takes it. A transfer to or from any other file
system takes the streaming route instead (`open_read` / `open_write` here, §10), described in
[File Operation Jobs](../../architecture/file_operation_jobs.md).

The items are queued into **one `IFileOperation`** and run with one `PerformOperations` call. The
shell creates the destination folders, carries the alternate data streams and the attributes, and
merges a folder into an existing folder of the same name.

### 2.2 Flags

`transfer::native_flags` maps the conflict policy onto the flags; the policy cannot be passed any
other way, because the shell never calls back into `ConflictResolver`.

`FOF_ALLOWUNDO` and `FOF_SILENT` are always set; the table lists what is added to them.

| Situation | Flags added | Collision behavior |
| --- | --- | --- |
| Ordinary copy / move | none | The shell's own confirmation (replace / skip / compare) and folder merge, as in Explorer (#576) |
| Approved before execution (folder sync, #940) | `FOF_NOCONFIRMATION`, `FOF_NOCONFIRMMKDIR` | Overwrite without asking |
| Unattended mode, Overwrite | `FOF_NOCONFIRMMKDIR`, `FOF_NOERRORUI`, `FOF_NOCONFIRMATION` | Overwrite what was there before, but not another item of the same transfer (§2.3) |
| Unattended mode, Keep newer | the same plus `FOFX_KEEPNEWERFILE` | Per file inside the merge |
| Unattended mode, Keep both | the same plus `FOF_RENAMEONCOLLISION` | Renamed by the shell; the spelling of the new name belongs to the OS and the locale and is not promised |
| Unattended mode, Skip | `FOF_NOCONFIRMMKDIR`, `FOF_NOERRORUI` | Colliding items are removed before handing over (§2.3) |

- `FOF_SILENT` only hides the shell's progress window; the app shows its own progress from
  `IFileOperationProgressSink` (`progress_sink.rs`) with the byte total computed by `total_bytes.rs`
  (#1021 / #1234).
- `FOF_NOERRORUI` is set **only in unattended mode** (#1904), so a failed item does not stop an
  unattended transfer on a modal. Without it the shell offers retry on the spot.
- Skip does not add `FOF_NOCONFIRMATION`: if another process creates a colliding name after the
  check, the shell asks instead of overwriting.

### 2.3 Collisions the shell cannot express

`transfer::expand_colliding_folders` runs before the items are queued, only for unattended Skip
and Keep both (#1448):

- **Skip** has no flag, so colliding files are dropped here and returned as policy skips (shown in
  the completion list, not reported as failures).
- **Keep both** with `FOF_RENAMEONCOLLISION` would create a colliding folder wholesale under another
  name, so colliding folders are opened and their children queued one by one; only files get
  renamed.

`transfer/collisions.rs` runs before that, for Overwrite, Skip and Keep newer (#3388). It looks for
items of **the same transfer** that would land on the same name: two `a.txt` from different folders,
or `a.txt` and `A.txt` of a case-sensitive folder going to an ordinary one. One is carried (the
first; under Keep newer, the newest; before either, an item that already is at the destination under
that name) and the others stay at the source and are listed as
`UnfinishedKind::SameNameInTransfer`. Folders of the same name are merged and the rule applies to
the files in them; a file and a folder never replace each other. Keep both is left to the shell,
which renames the second one.

- The content of a submitted folder is looked through too, which reads its whole tree before the
  transfer. A folder that is only renamed (a move within the volume, with nothing of that name at the
  destination) is not read.
- A folder without a collision is handed over whole. One with a collision is taken apart: its
  destination is created with the attributes of the source, and the children are queued one by one.
  `copy_acl` / `move_acl` and folder times reach it through `NativeCopyOutcome::merged_folders`. In a
  move within a local volume the folder also takes over the access rights of its source, as a renamed
  one keeps them; if that fails, it is not carried.
- A successful transfer that left an item behind or took a folder apart cannot be undone, like a merge
  into an existing folder.
- It sees the items of one call only. A job that makes several calls (exclude patterns, several source
  file systems) settles the names before the first one (`job_manager::same_name`, #3404).
- Whether a folder distinguishes case is decided per destination folder
  (`query::directory_name_equivalence`); a folder that does not exist yet takes over the rule of its
  parent. A share that cannot tell counts as ignoring case, so an item it could have held may be left
  at the source and listed.

`expand_colliding_folders` descends only where both sides are plain folders and never into a reparse point. In a move, a
source folder that was opened this way is not itself moved; the folders that end up empty are
removed afterwards, deepest first, with `crud::remove_empty_dir`.

### 2.4 Moves across volumes

Within one volume the shell renames. Across volumes it copies and deletes, which rewrites the data
and takes as long as a copy. `native_move_rewrites_data` answers this per item through
`acl::volume_identity_of` (a junction or mounted folder can put siblings on different volumes) and
falls to `true` when the volume cannot be resolved (#2621).

### 2.5 Results and partial failure

`PerformOperations` succeeds as soon as one item could be queued, and returns `Ok` even when single
items failed or the user pressed [Skip]. The result is therefore read from the progress sink, not
from the return value:

- The sink captures the actual destination of each top-level item; matched against the
  pre-transfer snapshot it gives `TransferDest` (destination, whether it overwrote), the material
  for Undo (#560).
- Items that could not be handed over (unaddressable name, gone before the transfer, queue failure)
  and items that failed inside the shell are returned by name as
  `AppError::ItemsNotTransferred` (#1720 / #1904). In the completion list, a row that failed with a
  sharing violation names the holding processes through the Restart Manager (a bounded number of
  queries, `MAX_LOCK_QUERIES`).
- `GetAnyOperationsAborted` is also true when the user skipped or an item was locked;
  `transfer::abort_verdict` turns an abort into `OperationCancelled` only when an item reports a
  cancel or no item outcome explains the abort (#578 / #1904).
- The `*_partial` methods return what was transferred **together with** the error, so a transfer
  that failed half-way still enters the history (#1720).
- An abnormal destination is refused up front, before any folder is created: an abnormal name of
  the destination folder itself fails the name validation (`AppError::InvalidFileName`), and an
  ancestor the shell cannot address gives `AppError::UnaddressableDestination`.

### 2.6 ACL after a transfer

The shell leaves the security descriptor as Windows does: a copy inherits from the destination, and
a move within one volume keeps its explicit ACEs (the case `acl_tests.rs` pins). A move across
volumes is a copy plus a delete in the shell, so it behaves like a copy (explicit ACEs and the
inheritance block are lost; the cross-volume tests in `acl_tests.rs` pin it when a second volume is
available). When
`[file_operations] copy_acl` / `move_acl` asks for something else, the job calls
`adjust_transfer_acl` after the transfer; it rewrites only the explicit ACEs and the inheritance
block of the transferred top-level items with `SetNamedSecurityInfoW`, and lets inheritance
propagate below them (`acl.rs`, #1583).

The adjustment is skipped silently, leaving what Windows did, for:

- an item that **overwrote** an existing one at the destination (its rights are not this transfer's
  to change);
- a pair that is not **local on both sides, on volumes that persist ACLs**
  (`acl::is_adjustable_pair`): a network location, or a FAT / exFAT volume (on either side).

So `copy_acl` / `move_acl` take effect between local ACL-persisting volumes (the same one or two
different ones). A move to another volume ends with only the destination's inheritance unless
`move_acl = "preserve"`: that choice makes the job call `capture_transfer_acl` **before** the
transfer (the source is gone afterwards) and write the captured DACL to the destination
afterwards (#2970).

---

## 3. Duplicate

`transfer::duplicate_item` copies one item into its own folder under a new name (#2066):

1. If the new name already exists, it returns `AlreadyExists` without calling the shell.
2. The shell copies to a **temporary name unique to the call** (`name.nfdup-…`, truncated to fit 255
   UTF-16 units).
3. `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` renames it to the real name. On access denial
   it retries with the shell's `RenameItem`, which can elevate — a second UAC prompt, since
   elevation does not carry over between shell operations ([UAC Elevation](../operations/elevation.md) §3).

Everything under the temporary name was created by this call, so a duplicate that was canceled or
failed half-way (the shell keeps the children it already copied) can be returned as the result
without ever claiming someone else's item. The cancel flag of the job reaches the shell through
the progress sink, so "Cancel Job" stops a large duplicate mid-item.

Unlike copy and move, a duplicate with an owner window keeps the shell's progress window
(`FOF_SILENT` is set only without an owner, #1922): the app's own progress dialog does not open for
a single item.

---

## 4. Rename

A single rename is a batch of one: `crud::rename` calls `crud::rename_batch` (#2346).

- Items are queued into **one `IFileOperation`** with `FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION |
  FOF_SILENT`, so a batch in a protected folder shows one elevation prompt, not one per item.
  `FOF_NOERRORUI` is not set, because the shell offers elevation only through its error UI.
- Whether an item was renamed is decided by the **last sink event** of that item, not by the return
  value: an item the user skipped returns a success code without a new item. The actual new name
  is taken from the sink, since `FOF_RENAMEONCOLLISION` may number it (#2353).
- The batch does not stop at the first failure; `renamed` lists what was renamed, and `error` is a
  cancel if there was one, otherwise the first failure in input order.
- A target, or an Undo restore name, that the shell cannot address goes through
  `crud::rename_without_shell` one item at a time (#1706 / #2366).

`rename_without_shell` (`MoveFileExW`, flags 0) is also the body of `rename_without_elevation`
(#2347), used by steps that must not raise UAC midway. It never overwrites (a collision is
`AlreadyExists`) and sends no `SHChangeNotify`; the app's own list follows through directory
watching.

The validation of the new name is not relaxed for either route: a forward rename cannot create an
abnormal name, and only Undo restoring a name that existed before may pass one
(`RenameIntent::RestoreName`).

---

## 5. Delete

### 5.1 Two passes

`crud::run_delete` queues the top-level items into one `IFileOperation` with
`FOF_NOCONFIRMATION | FOF_SILENT`, plus `FOF_ALLOWUNDO` for the Recycle Bin (`DeleteMode::Trash`)
and without it for permanent deletion (`DeleteMode::Permanent`):

1. **First pass**, with `FOF_NOERRORUI`. Items in a folder only administrators can write to are left
   behind silently with `COPYENGINE_E_ACCESS_DENIED_SRC`.
2. **Second pass**, the same flags without `FOF_NOERRORUI`, for just those items. The shell shows
   its "You'll need to provide administrator permission" prompt and UAC (#1450). Items held by
   another process are not retried; they are named instead (§5.3).

`delete_permanently_without_elevation` runs only the first pass (#2368). Its only caller is the
"replace an existing item with a link" job (`replace_existing_with_link`), which deletes the item it
set aside, or removes the new link when it rolls back, and must not raise UAC midway.

The confirmation is the app's own (the shell's is suppressed by `FOF_NOCONFIRMATION`), with one
exception: `DeleteMode::Trash` adds `FOF_WANTNUKEWARNING` when `crud::asks_before_permanent` is true
(the request has at least one item on a location with a Recycle Bin), so the shell asks before it
permanently deletes a folder that contains items too long for the Recycle Bin (#3048; §5.2). The
flag is not specific to length — by its documentation the shell asks about any item it would
destroy instead of recycling (only the length case is measured) — and it is set once per
operation, so a request that mixes a local item with items on a network drive asks about those too;
a request made only of items on locations without a Recycle Bin keeps the old silent permanent
deletion. The elevation retry carries the same decision. See
[Command Specification](../operations/commands.md#delete).

### 5.2 Names the shell cannot address

An item whose name the shell cannot address cannot be sent to the Recycle Bin at all. In
`DeleteMode::Trash`, if even one such item is in the request, the **whole request** returns
`AppError::UntrashableName` before anything is handed to the shell — the normal items of the same
request are not deleted either (the caller asks whether to delete them permanently); in `DeleteMode::Permanent` it is deleted by `crud::delete_without_shell`
after the shell part, which removes only the link itself for a junction or symbolic link.

The order is fixed — shell first, then the direct deletion — so a direct deletion is never followed
by a shell part that has not run yet. It does **not** make the request all-or-nothing: the direct
deletion runs even when the shell part failed or left items behind (a lock, a denial), and the
result then carries both the items deleted on either route and the error. A cancel is checked by
the direct part itself, between items.

Paths too long for the Recycle Bin (#3048). Measured on Windows 11 26300 / local NTFS /
`LongPathsEnabled=1` (2026-11-15): with `FOF_ALLOWUNDO` the shell deletes a file whose full path is
260 UTF-16 units or more **permanently and silently** (259 goes to the Recycle Bin), and does the
same to a short folder that has a descendant of 260 or more (259 is recycled). `FOF_WANTNUKEWARNING` makes the shell
ask only in the folder case (declining keeps the folder: alone, No cancels the operation; with other items queued, Skip deletes the rest and the shell returns `Ok` with an aborted operation, which the app reads from `GetAnyOperationsAborted` and reports as `ItemsNotDeleted`; Cancel cancels); a file of 260 or
more is deleted without a question either way. So:

- `can_move_to_trash` is false for a path where `win32_path::exceeds_recycle_bin_path_limit` holds,
  on a location with a Recycle Bin (UNC / network / removable stay true: the Virtual Trash takes
  them, §5.4). The UI removes such an item before the confirmation and reports it with
  `AppError::UntrashableName` (the same `Shift+Delete` guidance as above).
- For a folder with long descendants the shell's question is the guard (§5.1).
- Not covered: an item whose own path is 260 or more deleted by a route that skips the UI decision
  (the source deletion after a cross-file-system move, Undo removing copies, `UndoLinksJob`) is
  still deleted permanently and silently.
- Folder sync (#3072) asks `can_move_to_trash` during the scan and keeps (never deletes) a
  right-only item the Recycle Bin cannot take; the preview shows it as kept. The same check
  covers the existing right-side file a left-to-right mirror copy would overwrite (#3088): if it
  cannot go to the Recycle Bin the row is kept, not overwritten (one preview rule). The overwrite
  itself does not take the deletion route: the old version is copied into the Virtual Trash and
  the file is overwritten in place (§5.4).

### 5.3 Results and partial failure

- The sink captures `(original path, path in the Recycle Bin)` for each top-level item; that pair is
  the `TrashedItem` that Undo restores with the `undelete` verb (#563). Permanent deletion has no
  path in the Recycle Bin.
- `*_partial` returns `DeleteOutcome` together with the error, including `deleted_any`, which is set
  when something was deleted even though no item could be named (#1764).
- What counts as a miss is narrowed to items that **still exist**: an item that vanished before the
  delete already is in the state the user wanted. If not even one item could be queued, the whole
  request is reported.
- The miss is reported as `ItemsNotDeletedInUse` when the Restart Manager can name the holders
  (#1348), `ItemsNotDeletedAccessDenied` when access was denied, `ItemsNotDeleted` otherwise.
- A shell deletion of a junction or symbolic link removes the link, not its target.

### 5.4 Where the Recycle Bin is not available

On a UNC path, a network drive or a removable drive (`GetDriveTypeW` is `DRIVE_REMOTE` or
`DRIVE_REMOVABLE`) the shell would delete permanently. `supports_virtual_trash` answers `true`
there, and the delete job sets the items aside into NextFiler's Virtual Trash instead of calling
`delete_items` (#1434; [File Operation Jobs](../../architecture/file_operation_jobs.md#delete-jobs-and-the-virtual-trash-1434)).
The mirror's deletions of folder sync take the same route (#3072). The right-side versions its
left-to-right copies overwrite do not: on every drive, local fixed drives included, they are
**copied** into the Virtual Trash before the in-place overwrite (#3088).

---

## 6. Inside the Recycle Bin

The Recycle Bin is browsed through `ShellFileSystem`, but the operations on its items are
`ShellActionFileSystem` methods implemented in `shell_action.rs` and shared by both file systems.
The rows are identified by the **real path** of the `$R…` file (`C:\$Recycle.Bin\<SID>\$R…`); the
verbs exist only on items of the Recycle Bin namespace, so the bin is enumerated and its items
matched to those paths as raw UTF-16 (#1785 / #1789).
How the Recycle Bin is browsed, how its rows are built and how operations in it are dispatched is in [Shell Namespace](shell.md) §3 and §8.1.

| Operation | Method | Route | Notes |
| --- | --- | --- | --- |
| Restore | `restore_items` | `undelete` verb per matched item | A single failure does not stop the rest; failures and items not found are counted together (#1935) |
| Restore all | `restore_all_items` | `undelete` verb on every item | Items whose original location is gone fail, as in Explorer (#1326) |
| Delete inside the Recycle Bin | `delete_recycle_bin_items` | One `delete` verb for all matched items | One shell confirmation with the count; deleting the `$R` file directly would leave its `$I` pair (#1600) |
| Empty the Recycle Bin | `empty_recycle_bin` | `SHEmptyRecycleBinW` with no root and flags 0 | All drives, as in Explorer; the shell's confirmation, progress and sound (#1326) |

None of these return values can tell a cancel from a success — the shell returns `S_OK` for both —
so the results are measured on the real items afterwards: whether the `$R` paths vanished, or for
emptying, whether a sample item taken before the call vanished (#1765 / #1784).

---

## 7. New folder and new file

Creation uses `std::fs`, not the shell (#1705): `IFileOperation::NewItem` breaks on long paths on a
machine that is not long-path aware (it reports success while creating nothing, or stops the thread
on a modal), and it numbers a colliding name (`dup (2)`) while returning success.

- `crud::create_dir` creates the intermediate folders with `create_dir_all` and returns the path it
  actually created (#958). An existing name is `AppError::AlreadyExists`.
- `crud::create_file` opens with `create_new`, so an existing file is never truncated (#1391).
  Choosing a unique name is the job's work (`CreateFileJob`), not this method's.
- **Only on access denial**, and only when `crud::should_elevate_create` holds — there is an owner
  window (a creation the user started), the path is shorter than `MAX_PATH`, no name is
  unaddressable by the shell, and the location is not on the network — the item is created again
  with the shell's `NewItem` (`FOF_ALLOWUNDO | FOF_SILENT`), which can elevate (#2344). The
  intermediate folders are never elevated. The prompt is described in
  [UAC Elevation](../operations/elevation.md) §7.

---

## 8. Attributes, timestamps and the Mark of the Web

These write to an existing item with the direct API, so they never elevate.

- **Attributes** (`crud::set_attributes_masked`): reads the current attributes and writes
  `(current & !mask) | (attributes & mask)`, so bits the operation did not touch keep their real
  value (#1464). `SetFileAttributesW` accepts the compressed and encrypted bits and ignores them,
  so `ntfs_attributes::apply` changes them with `FSCTL_SET_COMPRESSION` and `EncryptFileW` /
  `DecryptFileW`, removing read-only first and restoring it last. Both at once is refused; a volume
  or edition without support, and a junction or symbolic link (those APIs would open the link
  target), give `AppError::Unsupported`.
- **Timestamps** (`crud::update_timestamps`): `CreateFileW` with
  `FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT` and `SetFileTime`, so a junction or
  symbolic link gets its own times changed, never its target's (#1402). `read_timestamps` reads the
  link itself too, so the old values Undo writes back come from the same item.
- **Unblock** (`remove_zone_identifier`): deletes the `Zone.Identifier` alternate data stream
  (#1373).
- **Marking a received file** (`write_zone_identifier`): writes the `Zone.Identifier` stream on a
  file the streaming copy just landed here, with the zone its source answers (#3213). The caller
  treats a failure (a FAT destination) as a logged warning. Extraction writes the archive's own
  mark on the files it creates through the same `zone_identifier::write`.

All of them resolve the path with `crud::resolved_target` before converting it, so an abnormal name
changes that item and not its neighbor (#1727).

---

## 9. Links

`link::create_link` (#1342):

| Kind | API | Notes |
| --- | --- | --- |
| Hard link | `std::fs::hard_link` | Files only; another volume gives `ERROR_NOT_SAME_DEVICE` |
| Symbolic link | `symlink_dir` / `symlink_file` | Chosen by whether the target is a folder; a dangling target becomes a file link. The target can be written relative to the link. Without the privilege (Developer Mode or elevation) it fails with `ERROR_PRIVILEGE_NOT_HELD` |
| Junction | `FSCTL_SET_REPARSE_POINT` with a `MountPoint` reparse buffer built by hand | Folders only, not to a UNC target. An empty folder is created first and removed again if writing the reparse point fails |

Elsewhere, links are treated as the link itself, not their target:

- Delete removes the link (§5.2, §5.3); timestamps change on the link, and compression or
  encryption is refused for it (§8).
- The descent of an unattended merge (§2.3) and `remove_empty_dir` do not enter a reparse point.
- `copy_items` / `move_items` carry a link as the shell does.

---

## 10. Reading and writing streams

These serve the streaming route between file systems (§2.1), file verification and the editors.

| Method | Opens with | Notes |
| --- | --- | --- |
| `open_read` | `File::open` | |
| `open_read_for_verify` | `FILE_FLAG_NO_BUFFERING` (`unbuffered_read.rs`) | Reads what reached the device, not the cache; falls back to a normal open where the bypass is refused (#1387) |
| `open_write` | `File::create` (`CREATE_ALWAYS`) | Creates or truncates |
| `open_overwrite_existing` | `TRUNCATE_EXISTING` | Keeps attributes, ACL, creation time and alternate data streams; a hidden file does not fail as with `CREATE_ALWAYS`; a missing file is not created (#1369) |

All four resolve the path with `crud::resolved_item_path`, so `dot.` never reads or truncates the
neighbor `dot` (#1727 / #1728). A sharing violation on a write is reported as
`AppError::FileInUse` with the holders when the Restart Manager can name them
(`crud::in_use_error`, #1348).
