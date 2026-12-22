# Undo / Redo Subsystem

Undo and Redo of file operations are implemented on the policy that **every operation is recorded in chronological order in a single unified history
(`undo_stack`), and only those entries whose reverse operation is already defined are actually
made undoable**. As a result, the range that can be undone is widened simply by adding more reverse implementations,
and the stack structure itself does not need to be rebuilt.

> Note: In the development docs (under `docs/dev/`) including this file, `Z` / `Y` is shorthand for the undo / redo commands (they are not the default keys. #2586 removed the binding of the bare `Z` / `Y`, and #2587 made `Ctrl+Z` / `Ctrl+Y` the default).

The core is `src/presentation/windows/window_state/undo_controller.rs`. For operations such as copy/move/delete
that need to know "the destination that was actually created" or "the path inside the Recycle Bin" after completion, the `TransferUndoInfo` on the `JobManager` side
is carried to the UI by the completion notification, and the history is finalized there.

Related Issues: #541 (foundation) / #542 (cross-FS move) / #543→#576 (overwrite reverted to irreversible, following Explorer)
/ #544 (manual Undo of a partial failure) / #560 (copy/move) / #561 (multiple levels and hardening) / #563 (restoring delete from the Recycle Bin)

Related document: [File operation jobs and JobManager](file_operation_jobs.md) (the section "Wiring Undo for copy/move")

## Layer Structure

```text
Presentation  UndoController (undo_controller.rs)
                ├── perform_undo / perform_redo … started from the keys Z / Y and the Edit menu
                ├── register_forward / _forward_transfer / _forward_delete … register forward operations as pending
                ├── handle_completion … receives the completion notification and moves records between the stacks
                ├── submit_reverse / submit_forward … submit reverse operations and re-applications to the JobManager
                └── UndoState (held by UIState, one instance)
                      ├── undo_stack: Vec<HistoryEntry> (record + tag_changes / tag_spans + meta (id and recording time, #1463))
                      ├── redo_stack: Vec<HistoryEntry>
                      ├── pending: HashMap<JobId, JobHistoryContext>
                      ├── tag_follow: HashMap<JobId, TagFollowPlan> (the plan for tag following that is matched against the actual results on the completion notification, #1319)
                      ├── selective: Option<SelectiveUndo> (an arbitrary-selection Undo in progress, #1463)
                      └── last_id (the last EntryMeta::id handed out)
                              │ resolved by the completion notification (CompletePayload.transfer_undo)
Application   JobManager (job_manager.rs)
                ├── TransferUndoInfo { items, clean, overwrote, move_source_retained, retained_sources, … } (the main fields; the definition is authoritative for the full set)
                ├── JobContext.transfer_undo: RefCell<Option<TransferUndoInfo>>
                └── CopyJob / MoveJob / DeleteJob (jobs.rs)
                      └── TransferUndoAccumulator … aggregates the actual destinations and whether anything was overwritten, and writes them out to transfer_undo
```

A forward operation gets into the history in two stages: "register the context in `pending` at submission → promote to `undo_stack` on the completion notification".
At submission time the actual destination and the path inside the Recycle Bin are not yet determined, so finalization is always done on the completion notification side.

## Kinds of OperationRecord and Their Reverse Operations

One element of the unified history is a `HistoryEntry`, which is an `OperationRecord` accompanied by tag following (`tag_changes` / `tag_spans`) and
its identity within the history and recording time (`meta`, #1463). There are 14 kinds of `OperationRecord` (as of 2026-10), and
for each kind an Undo (reverse operation) and a Redo (re-application) are defined.

| Kind | What is recorded | Undo (reverse operation) | Redo (re-application) |
| --- | --- | --- | --- |
| `Rename` | `fs` / `old_path` / `old_name` / `new_path` / `new_name` | Rename `new_path` back to `old_name` | Rename `old_path` to `new_name` |
| `Create` | `fs` / `created` / `name` / `kind` (`CreateKind`) | Delete `created` (send it to the Recycle Bin) | Re-run the original creating operation according to `kind` |
| `Duplicate` | `fs` / `items: Vec<DuplicateRecordItem>` (`item` = the duplication source, display name, generated name and destination folder `dest_dir`; `created` = the product). The destination is held per item (#2261), so there is no record-wide `dest_dir` | Send all the products to the Recycle Bin | Recreate `items` with the same names |
| `CreateDirs` | `fs` / `parent` / `entries` (segment sequences from the parent) / `created_roots` (the roots that were newly created) / `entry_roots` (the root each entry belongs to, in the same order as `entries`. #2492) (#1365) | Send only `created_roots` (the level that first became new for each item) to the Recycle Bin. Intermediate levels and leaves that already existed are not deleted | Throw `entries` again to the same `parent` with `request_create_dirs` (levels that exist are skipped) |
| `CreateFiles` | `fs` / `parent` / `template` / `created` (the files actually created) | Send all the products to the Recycle Bin | Recreate from the same `template` under the names in `created` (not renumbered. #2678) |
| `Delete` | `fs` / `paths` / `names` / `trash_paths` / `virtual_trash` | Restore to `trash_paths` (the paths inside the Recycle Bin) with `restore_items` (undelete). For FSs that have no shell and declare `supports_trash_restore` (Google Drive, OneDrive personal, OneDrive business / SharePoint, Box, Dropbox, MEGA), `RestoreItemsJob` branches to `restore_trashed`. `trash_paths` is the **key** of restoration (for Google Drive / Box the same ID as the original `paths`, for OneDrive personal the item id, for Dropbox the file id for a file and, for a folder, the contents `dbxtree:...` noted before deletion, for MEGA the canonical chain at deletion time `/<chain>/<handle>`, for OneDrive business / SharePoint `{id}|{parent id}|{item_path}|{site}|{recycleBin id}`), and the original path is carried by `RestoreItemsJob.origins` (in the same order as `paths`) (#2712 / #2713 / #2750 / #2751 / #2756). If there is `virtual_trash`, copy back from the set-aside destination ([Virtual Trash](#virtual-trash-1434)) | Send the original `paths` to the Recycle Bin again (items covered by the Virtual Trash are set aside again) |
| `Shortcut` | `fs` / `items` (pairs of `(link target, generated .lnk)`, #590) | Send the generated `.lnk` files to the Recycle Bin | Regenerate from `items` (local destinations only) |
| `Link` | `fs` / `dest_dir` / `mode` / `items: Vec<LinkRecordItem>` (`target` / `link` / the identity `identity` noted right after creation) / `overwritten` (the names of links created by overwriting) (#1342 / #2369 / #2380) | Send the generated links to the Recycle Bin after checking them against the note. Items that could not be checked are not deleted and stay in the record. Links created by overwriting (`overwritten`) cannot be restored, so they are not deleted, and the count is announced by a toast at Undo time | Recreate in the same `dest_dir` under the names in `items` (carrying the recorded name in `dest_name`). `overwritten` is carried over to the new record (local destinations only) |
| `Copy` | `src_fs` / `dest_fs` / `dest_dir` / `items` (`(src, dest)` pairs) / `placements` (the forward placement of each item, #1645 / #1479) | Send the generated `dest` files to the destination FS's Recycle Bin (for cloud services, the server-side trash, #2781) | Re-copy the `src` files to `dest_dir` with the same placement |
| `Move` | In addition to the above, `src_parent` (where to move back to), `undo_placements` (the hierarchy to move back to for descent aggregation, #2030 / #2033), `acl_snapshots` (the access rights before adjustment for items adjusted at transfer time, #1476 / #1583) and `verify` (whether the original move checked before deleting the source, #2621) | Move the `dest` files to `src_parent`, or, if descent happened, to the relative hierarchy of `undo_placements`. If there are `acl_snapshots`, write them back to the items that landed through the move-back transfer (a move is a re-attachment of the same object, so the move-back transfer alone does not restore the permissions) | Re-move the `src` files to `dest_dir` with the same placement (verification follows the `verify` of the original move. See below) |
| `BatchRename` | `fs` / `undo` (`BatchRenameUndo` = the sequence of all renames that were executed) | Return each item from `new_path → old_name` in **reverse** order | Re-apply `old_path → new_name` in forward order |
| `SetAttributes` | `fs` / `items` (a sequence of `(path, old attributes, new attributes)`) | Return each item to its old attributes (mask = old ^ new, #1464) | Reapply the new attributes to each item (the same mask) |
| `UpdateTimestamps` | `fs` / `items` (a sequence of `(path, old timestamps, new timestamps)`) | Return each item to its old timestamps (only the kinds that were changed) | Return each item to its new timestamps |
| `Opaque` | `op_type` only | None (recorded only, cannot be undone) | None |

- **`CreateKind`** keeps by which forward operation a `Create` record was generated, and is used to regenerate it on Redo.
  Undo is common to all of them (delete `created`), but Redo branches.
  - `Dir { parent }` → `create_dir(parent, name)`
  - `File { parent }` → `create_file(parent, name)`
  - `FromTemplate { parent, template }` → regenerate from the template (feeding it to `create_file` would lose the contents)

  All three **note the parent** (#1855). Only `Dir` used to compute it back with `created.parent()`, but
  on an FS where names can contain separators (Google Drive allows `/` and `\`) that points to a different place
  —the `parent()` of the product `C:\dir\a/b`, made by creating `a/b` in `C:\dir`, is `C:\dir\a`.
- **`Duplicate`** (#1087 / #1427) records a duplication as **one operation = one record**. The reason it is
  separate from `Create` is that there can be multiple products; while duplication was single, `CreateKind::Duplicate` of `Create`
  was enough. It does not take the form of stacking as many `Create`s as the item count—having one operation demand `Z` N times
  would be dishonest, for the same reason that `BatchRename` and bulk attribute changes chose "1 batch = 1 operation".
  With a multiple selection, success or failure is decided independently per item, so finalization is done on completion with the `ForwardDuplicate` context,
  narrowing to only the "`(duplication source, product)` pairs that were actually created" reported by the job (the same treatment as batch rename).
  **A destination that was partly created before an abort or failure inside one item is also included in "created"** (#2066). Attribution is
  **decided by the FS through the return value `(Option<PathBuf>, Result)` of `WritableFileSystem::duplicate_item`**
  —for reproducing a folder hierarchy, the actual id of the container the FS created; for S3, the destination key of any object that was carried; for local, the
  destination left after the shell transfer. The responsibility of "do not return an item that existed before the call" lies with the FS, and `DuplicateJob`
  accumulates the return value into the results as it is (PR#2067 review P1). It does not adopt a synthesized path (`join_child(dest_dir, new_name)`)
  plus a comparison of `exists` before and after the call—on an FS with flat IDs such as Google Drive / Box, a synthesized
  path is not a valid id and `exists` is always false, so it cannot be resolved, and even for path-based FSs a before/after comparison was a TOCTOU that
  pulled in same-name creations by other processes.
  The exception is a **partial failure of a redo**, which splits into two records: the part that could be recreated and the rest (#2487. The same as #2358 of batch
  rename. See "Moving between the stacks" below).
- **`Opaque`** is the place for operations that "are recorded but cannot currently be undone" (compression and extraction, splitting and joining files #868,
  creating checksum files #1391, converting the character encoding of text #1369, copy/move that did not satisfy the reversibility condition,
  permanent deletion, and "Restore All" of the Recycle Bin #1784). Because it exists, all operations get into the history, and when an `Opaque` is at the top,
  Undo "does nothing" = strict reverse order is kept, and an older reversible operation is not jumped over.
  **The irreversible operations are exactly the ones that must not be jumped over** (#1758).
- **`SetAttributes` / `UpdateTimestamps`** (#939) record a bulk change of attributes/timestamps as **one dialog application =
  one operation**. The old values can be determined before submission (on the UI thread; for attributes the cached `FileItem.attributes`, for timestamps
  `read_timestamps` / `last_modified`), so the record is assembled at submission, but **finalization is on completion** with the
  `ForwardBulkChange` context, narrowed to only the subset of "paths that were actually applied" reported by the job
  (the same treatment as batch rename). If everything were recorded as it is, Redo would also change items that were not applied because of a cancel midway,
  and conversely, if it were recorded only on success, the state in which only a few items changed through a partial failure would not get into the history, and the next Undo would undo
  "the operation one before". The reverse application sets absolute values with no deletion involved, so it is idempotent and
  safe to apply to a subset. The partial failure of Undo / Redo is likewise split into the part that was done and the rest, using the same results (#2675. See "Moving between the stacks" below).
- **An `UpdateTimestamps` that contains an item with a missing old value is not made reversible** (#1621). Undo writes `old` back as an absolute value,
  so if there is no `old` for a kind whose `new` is `Some`, that kind is left as it is, and if all three kinds are missing,
  it becomes `update_timestamps(None, None, None)` = **a no-op treated as success** (local passes three NULLs to `SetFileTime`;
  Google Drive does not enter `if let Some(mtime)` and returns `Ok(())`). With neither an error nor a failure, only the history advances one step,
  and to the user it looks like "it was undone" while the values do not come back. Paths on which the old value is missing really exist—only the local FS
  implements `read_timestamps`, so for Google Drive with `ModifiedOnly`, `item.last_modified` is the
  only supplier, and for an item that does not return `modifiedTime` it is recorded as empty. Even locally, `read_timestamps` has the contract of
  returning "`None` only for kinds that could not be obtained", so the same shape can arise for the creation/access times. If even one is missing,
  **the whole operation** is made irreversible (dropping only the missing items and reverting partially is as dishonest as a no-op in that it silently leaves some of them).
  The tree entry has only one target, so if the old value cannot be obtained in the first place, **the operation is not started** (#1527).
- **The attribute side does not get the same check** (#1621, decided by measurement). The only way to reach the attribute dialog is
  when `supports_attribute_change()` is true = the local FS (and the search FS with a local base), and the supplier of `old_attributes` is
  the `dwFileAttributes` of the enumeration. Even if all attributes are cleared, `FILE_ATTRIBUTE_NORMAL` (0x80) is set, so
  an "empty old attribute" cannot be produced (pinned by `local_filesystem::tests::enumerated_attributes_are_never_zero`), and
  even if it were 0, `SetFileAttributes(0)` is a real change, "clear all attributes", and does not become a silent no-op.
  That a bit set has no value for "empty" means that there is also no form in which a missing measurement could be written back.
- `Move` expresses both the same FS (local, #560) and cross-FS (local ⇔ cloud in both directions, between different accounts, #542)
  with one kind. The reverse operation `request_move_items` automatically selects between a native move and a move-back
  transfer by `is_same_filesystem`.
- **`BatchRename`** (#935) records a batch rename as **one batch = one operation**. The reverse operation and re-application are
  converted into a `RenamePlan` by `BatchRenameUndo::to_undo_plan()` / `to_redo_plan()` and submitted to the same
  `request_batch_rename` as the forward direction (no dedicated job is added). In the forward direction, at submission the
  list of "what it becomes if everything succeeds" is held from `plan.applicable()` as a `PendingBatchRename`, and
  on completion it is matched against the **pairs that were actually renamed** (`TransferUndoInfo`) and only the successful part is finalized.
  The batch can be canceled from the progress dialog (#935), so partial completion can occur normally, but even then
  a half-renamed state can be returned as it is with `Z` (Undo).

## Judging Reversibility (`is_undoable`)

Whether a record can currently be undone is decided by `OperationRecord::is_undoable()`. Erring on the safe side,
**a kind whose reverse operation is a "delete" is reversible only when the target FS has Recycle Bin capability (`fs.as_shell_actionable()`)
= the local FS**. This makes the deletion that comes from an Undo always a send to the Recycle Bin,
and Undo never causes a permanent deletion on a cloud FS. However, **only `Delete`, whose reverse operation is a "restore"**, is also reversible,
in addition to the shell Recycle Bin, on an FS that declares `WritableFileSystem::supports_trash_restore`
(Google Drive, OneDrive personal, OneDrive business / SharePoint, Box, Dropbox, MEGA. #2712 / #2713 / #2750 / #2751 / #2756) (the judgment is `restores_deleted_items` of `undo_controller`).

| Kind | Reversibility condition |
| --- | --- |
| `Rename` | `fs` has Recycle Bin capability (local) **and the tail of `old_path` can be expressed as a `String`** (#2376, below) |
| `Create` | `fs` has Recycle Bin capability (local) |
| `BatchRename` | `undo` is non-empty (at least one item renamed) and `fs` has Recycle Bin capability **and the tail of every item's `old_path` can be expressed as a `String`** (#2376) |
| `Duplicate` | `items` is non-empty (at least one created) and `fs` has Recycle Bin capability (#1427) |
| `CreateDirs` | `created_roots` is non-empty (there are newly created roots) and `fs` has Recycle Bin capability (#1365) |
| `Shortcut` / `Link` | `fs` has Recycle Bin capability (local. The same condition as `Create`. #590 / #1342) |
| `CreateFiles` | `created` is non-empty and `fs` has Recycle Bin capability (#2678) |
| `Delete` | `trash_paths` is non-empty (what disappeared could be captured) and `fs` has Recycle Bin capability (the shell Recycle Bin, or `supports_trash_restore` = Google Drive, OneDrive personal, OneDrive business / SharePoint, Box, Dropbox, MEGA. #2712 / #2713 / #2750 / #2751 / #2756). **Or there is `virtual_trash`** (it is restored from the set-aside destination, so no shell capability is needed. #1434) |
| `Copy` / `Move` | Always `true` (because they are constructed only when the reversibility condition is satisfied. The condition for `Copy` is that deletion at the destination goes into a Recycle Bin that can be restored = `restores_deleted_items`, #2781) |
| `SetAttributes` | `items` is non-empty. The reverse application writes back the bits that were changed and involves no deletion, so Recycle Bin capability is not needed (#939) |
| `UpdateTimestamps` | `items` is non-empty **and every item has "the old value of the kind that was changed"** (#1621) |
| `Opaque` | Always `false` |

**A rename whose original name cannot be expressed as a `String` is not made reversible** (#2376). The rename API takes a name as a `String`, so
it cannot go back to a name that contains unpaired surrogates (#1563). The `old_name` in the record is the display name of the listing and has been degraded to U+FFFD, and
if it were restored with `RestoreName` (which only validates syntax, #2366), it would silently create a name that is not the original. The judgment is
made not on `old_name` but on `old_path`, which has not lost the real name. A batch is one batch = one operation, so if even one item
applies, the whole is made not undoable (the same treatment as `UpdateTimestamps`). The record stays in the history, so, as with other irreversible
operations, `Z` stops there (`NotReversible`, older operations are not jumped over), and operations before it cannot be undone.
We chose stopping over going back by approximation to a name that cannot be restored exactly.

`Copy`/`Move`/`Delete` judge the reversibility condition "at the point of creating the record", and if it is not satisfied, they are downgraded to something else
(`Opaque`, or a `Delete` with empty `trash_paths`). The `is_undoable` side only reads that result.

## The Meaning of the `clean` Flag

`TransferUndoInfo.clean` indicates whether a copy/move job "copied every item completely and no overwrite occurred even once". **`clean == true` is a necessary condition for recording a reversible `Copy`/`Move`**,
and for a job where it is `false`, `build_transfer_record` unconditionally downgrades to `Opaque`. `clean` is aggregated by
`TransferUndoAccumulator` (on the worker side) and becomes `false` on any of the following.

- **An overwrite occurred** (`overwrote`). An overwrite is handled by the OS, as in Explorer, and the old contents are lost, so
  they cannot be restored by Undo (#576 withdrew "set aside beforehand and restore in the app" and went back to leaving it to the OS).
- **Partial failure, skip, partial copy, or landing on an existing item** (an `ItemOutcome` of `cross_fs_copy_items` other than
  `Copied` / `Converted`).
- Capture inconsistencies, such as spanning multiple src_fs groups or the number of destinations not matching.

For a transfer whose source spans multiple FSs (a bulk operation from the cross-cutting aggregated list `pinned://`, #1644), in addition to dropping `clean`,
**the submitting side puts `None` in `PendingTransfer::src_fs`**. The source FS of the reverse operation cannot be fixed to one, so
picking one representative would make the reverse move throw a path of another FS at that FS (the accident shape of #1545). The judgment is doubled, but
whereas `clean` expresses "whether it finished cleanly as a result", `src_fs: None` has a separate role of **not giving it the material for the reverse operation
at all**. For the same reason, a move from a synthetic list (`pinned://` / `search://`) also has `None` for the directory to move back to
(`selection_src_parent`)—the parent differs per item, so it cannot be fixed to one.

Even with `clean == true`, it is not necessarily reversible. The judgment of `clean` does not look at Recycle Bin capability, so a copy whose deletion at the destination
is permanent (to SFTP / FTP / WebDAV / S3 / WPD) also returns from the worker with `clean` still true, and the following
`build_transfer_record` downgrades it to `Opaque`. The reversibility condition of a copy is only that **deletion at the destination goes into a Recycle Bin that can be restored**
(`restores_deleted_items`: the shell Recycle Bin or `supports_trash_restore`), regardless of the source FS
(#2781. Undo only deletes the destination and does not need the source). It is not judged by `supports_permanent_delete`—its default
`false` means "cannot be guaranteed", and WPD, which deletes permanently, also returns `false`. It is not sent to the Virtual Trash (#1434) either
(the same reason as "Deleting the products of an Undo" in [Virtual Trash](#virtual-trash-1434)). A server-side
copy within the same account (`copy_items_partial` of REST / Graph / MEGA) does not return the actual destination and `items` is empty, so this too is `Opaque`.

Also returning with `clean == true` is a move where **the source remained** (`move_source_retained`. It includes an item that was converted and
written out #1874, or one that did not disappear on deletion of the source). A conversion is not something left uncarried, so
`clean` does not drop (undoing a Copy = deleting the `.docx` that was made is safe, and dropping `clean` would put it
out of Undo's reach until now). `build_transfer_record` also looks at this on the success path and downgrades to `Opaque` (#2543)—
if it did not, a reversible `Move` would be stacked, and Undo would try to move `dest` back next to the source that still exists. `build_partial_transfer_record`
on the failure path follows the same rule. The breakdown of the items that remained is held per item in `TransferUndoInfo::retained_sources`,
and its reader is tag following.

The `clean` of Delete has a different meaning and expresses only **whether the source FS is a single one** (#1757 / #1764). The reason that dropped items are not folded
in here is that deletion takes the form of recording **only what actually disappeared**—if full capture were the condition, then
when 1 of 2 items remained because of a lock, even the side that disappeared could not be restored. The matching against the captured items is done by
`build_delete_record` against `items` (below).

## Wiring of Forward Operations (Recording in the History)

The context is registered in `pending` at submission and finalized by the completion notification. There are the following routes.

| Route | Submitting side | pending context | Finalization on completion |
| --- | --- | --- | --- |
| Simple reversible operation | `with_job_manager_recorded(record)` | `Forward(record)` | On success, push `record` as it is |
| Bulk attribute/timestamp change | `with_job_manager_history` → `register_pending` | `ForwardBulkChange(record)` | Finalized by `build_bulk_change_record`, narrowed to **only what was actually applied** (regardless of success or failure, #939) |
| copy / move | `submit_transfer` → `register_forward_transfer` | `ForwardTransfer(PendingTransfer)` | `Copy`/`Move`/`Opaque` is finalized by `build_transfer_record` |
| delete | `submit_delete` → `register_forward_delete` | `ForwardDelete(PendingDelete)` | A reversible/irreversible `Delete` for **only what actually disappeared** is finalized by `build_delete_record` (regardless of success or failure. `Opaque` if there are multiple source FSs. See below) |
| Permanent deletion (#862) | `submit_delete(permanent = true)` | Not registered | It completes without a context, so an `Opaque` is stacked (see below) |
| Batch rename | `submit_batch_rename` → `register_forward_batch_rename` | `ForwardBatchRename(PendingBatchRename)` | **Only what could actually be renamed** is finalized by `build_batch_rename_record` (regardless of success or failure) |
| Duplicate (#1427) | `submit_duplicate` → `with_job_manager_history` | `ForwardDuplicate(PendingDuplicate)` | **Only what could actually be created** is finalized by `build_duplicate_record` (regardless of success or failure. If there is none, nothing is stacked) |
| Create new file (#1079) | `handle_create_file` (`operations.rs`) | `ForwardCreateFile(PendingCreateFile)` | On success, `Create` is finalized by matching against the generated path of the completion notification (`build_create_file_record`) |
| Bulk folder creation (#1365) | `submit_create_dirs` (`operations.rs`) | `ForwardCreateDirs(PendingCreateDirs)` | If there are **roots that were actually newly created**, `CreateDirs` is finalized by `build_create_dirs_record` (regardless of success or failure. Even on partial failure or cancel, the part that could be created can be undone as one batch) |
| Link creation (#1342) | `handle_create_links` (`operations.rs`) | `ForwardLink(PendingLink)` | A `Link` for **only what could be created** is finalized by `build_link_record` (regardless of success or failure). Those created by overwriting are removed from the `Link` and kept as names only (`overwritten`), and if nothing remains, an `Opaque` is stacked (#2380) |
| Bulk file creation (#2678) | `BulkCreateController::submit` → `with_job_manager_history` | `ForwardCreateFiles(PendingCreateFiles)` | **Only what could actually be created** is finalized by `build_create_files_record` (regardless of success or failure. If there is none, nothing is stacked) |
| Folder sync (#940) | `with_job_manager_history(None)` | Not registered | Not stacked in the history (see below) |
| Permanent deletion from the Recycle Bin / emptying the Recycle Bin (#1600 / #1326) | No job is started (synchronous execution) | None | It does not pass through the completion notification, so **the caller looks at the results** and stacks an `Opaque` (see below) |
| Restore from the Recycle Bin (#563 / #1326) | No job is started (synchronous execution) | None | As with permanent deletion, **the caller looks at the results** and stacks an `Opaque` (#1784. See below) |
| "Restore All" of the Recycle Bin (#1326) | `request_restore_all_items` | Not registered | It completes without a context, so an `Opaque` is stacked. **But the condition is the results, not `success`** (#1784. See below) |

Permanent deletion (`Shift+Delete` / `Ctrl+D`, #862. `Ctrl+D` was moved from `Shift+D` in #2585) is executed by `WritableFileSystem::delete_items_permanently`
(the local FS drops `FOF_ALLOWUNDO`), and no path inside the Recycle Bin is produced. All that `DeleteJob` puts in
`TransferUndoInfo` is the mark that "the real item disappeared" (`changed_any`); it holds no material for restoration. `submit_delete` also does not register `ForwardDelete`, so the completion notification
matches no pending entry and is stacked in the history as `Opaque` (recorded only, cannot be undone) (#1758).

**It is not handled by stacking not even an `Opaque`.** If nothing is left in the history, the `Z` right after would jump over the permanent deletion and
undo **an unrelated operation one before**—which goes against the pillar of #541: put all operations in the unified history and make only those
whose reverse operation is defined undoable. That it cannot be undone is conveyed by the
"The last operation cannot be undone" (`toast-undo-not-reversible`) shown when `Z` is pressed.

Including `DELETE_ITEMS` in `is_recordable_mutation` **does not cause double recording**. The only deletion job that registers no context
is permanent deletion; normal deletion, deletion that comes from Undo/Redo, and the original deletion of a virtual move (#597)
all have a pending context, which `apply_completion` consumes. This premise (only permanent deletion
has no context) is pinned by a test that goes through `submit_delete` on the submitting side.

### The Undo history and the persistent operation log (#1449)

The Undo history is a **within-session** ledger for "putting back what can be undone", and it also contains things that are only stacked and cannot be restored,
such as `Opaque`. The **record for looking back later at what was done** is a separate thing: the persistent operation log (`operation_log.jsonl`)
simply records everything regardless of reversibility—Undo / Redo also go into that log with a "provenance".
The recording points, how targets are taken and the limits are in the section
"Persistent operation log (#1449)" of [`job_queue_visibility.md`](job_queue_visibility.md).

### Permanent deletion that starts no job (#1765)

Permanent deletion of Recycle Bin items (#1600) and "Empty the Recycle Bin" (#1326) run the shell API **synchronously**
on the UI thread, so they are not put on a job (putting them on one would make only the confirmation dialog float up from another thread). Since #3047
they are **posted** (`ModalDialogKind::RecycleBinShellOp`) and the delivery target calls the shell holding no borrow of `WindowState`—the
window can be closed inside the shell's dialog, and the follow-up then has nothing to write to. As a result, these two
have no completion notification and do not pass through `handle_completion`, which holds the recording rules—the fix of #1758 that added
`DELETE_ITEMS` to `is_recordable_mutation` does not take effect here.

The shell's dialog does **not** disable our windows (the restore conflict dialog is an unowned `OperationStatusWindow` on the shell's own thread):
key bindings are resolved in the filter of `run_message_loop` and so do not arrive inside the nested loop, but clicks on the menu bar,
a context menu or the toolbar do, in every window of the thread. Since #3092 `run_recycle_bin_shell_op` therefore keeps a per-thread
"running" mark and refuses a second Recycle Bin operation with a warning toast without calling the shell (a built-in command sequence
stops there, as on a cancel). "Restore All" and the Undo of a deletion run as jobs and are outside this mark.

So the caller (`FileOperationController`) stacks it directly with `UndoController::record_forward_opaque`.
**Whether to stack is decided not by the return value but by the results (`DeleteOutcome::deleted_any`).**

- **Neither can distinguish a cancel from the `Result`.** Even if the shell confirmation is closed with "No",
  `InvokeCommand` returns `Ok` and `SHEmptyRecycleBin` returns `S_OK` (both by measurement).
  For the latter, #1326 records that `HRESULT_FROM_WIN32(ERROR_CANCELLED)` is returned, but
  **the current shell of Windows 11 does not return it** (the version that judged by the return value had `Z` blocked just by canceling on a real machine).
  The branch itself is left in for environments that do return it.
- If it is stacked unconditionally, **`Z` gets blocked by an operation in which nothing happened** (it says "The last operation cannot be undone" although
  nothing was done in the first place). If it is not stacked, the same defect as #1758 remains. That is why the results are measured.
- The results are measured **by the real item**. For permanent deletion, it checks, for as many items as were selected, whether the real item (`$R…`) of the matched
  item has disappeared (`InvokeCommand` is synchronous, and by the time it returns the items that were deleted are already gone. Measured). "Empty the Recycle Bin" cannot
  name its targets, so **before execution it notes the first item of the Recycle Bin as a sample**, and decides by whether it has disappeared
  after execution (if it was empty to begin with, nothing is stacked).
- It does not take the form of counting items. `SHQueryRecycleBin` takes around 400 ms for a measured 8170 items, and enumerating the whole namespace is
  heavier still, and this is the UI thread (#1571). **Enumerating one sample item is constant cost regardless of the count**
  (measured at 8367 items: 32.9 ms the first time, under 0.2 ms afterwards).
- `DeleteOutcome` is returned separately from the `Result` in order to deliver the results of what disappeared even when
  some items are not found in the Recycle Bin and it ends in `Err` (the same reason as #1764).

A change that returns the condition for stacking `Opaque` to "whether the shell returned success" fails the cancel tests
(`a_cancelled_recycle_bin_delete_leaves_the_history_alone` / `emptying_is_measured_by_the_sample_not_by_the_return_value`).
Conversely, a change that stops stacking fails the tests on the recording side. **A gate is also placed on the submitting side**
(the real command route).

### Restoring from the Recycle Bin (#1784)

Restoring also has two entry points, and **the same hole as permanent deletion was open under a different verb**.

- Restoring selected items (`handle_restore_items`) runs the `undelete` verb synchronously on the UI thread (posted first since
  #3047, like permanent deletion) = starts no job, so it does not pass through the completion notification.
- "Restore All" (`RestoreAllItemsJob`) passes through a job, but `is_recordable_mutation` did not have
  `RESTORE_ITEMS`.

Neither leaves anything in the history, so a `Z` right after a restore undoes **an unrelated operation one before**.

**It is stacked as `Opaque`, with no reverse operation.** A restore can be taken back (just delete again),
but building a reverse operation requires where it was restored to = the original location. There is no mechanism for extracting it, and the target of
"Restore All" is **the shell's enumeration result**, so the target set of the reverse operation itself cannot be held. That it cannot be undone
is conveyed by the "The last operation cannot be undone" of `Z`.

**Only the condition for stacking differs from other operations.** For most operations `success` can stand in for an actual change (the job
moves the real items itself, so success means "it moved them"). A restore cannot be represented by a proxy:

- "Restore All" **can be executed even on an empty Recycle Bin** (`needs_recycle_bin` looks at neither the selection nor the count.
  #1326 intended it so). If there is not even one, it succeeds with `failed == 0`.
- `undelete` returns `Ok` even if the conflict dialog is canceled (the same shape as what was measured in #1765 for `SHEmptyRecycleBin` /
  the `delete` verb).

Either way an `Opaque` is stacked for an "operation that did nothing". An `Opaque` cannot be undone, so
`perform_undo` does not consume it, and **the Undo before it can never be reached again**. So the judgment is gathered into
`UndoController::has_mutation_evidence`, and only `RESTORE_ITEMS` looks at nothing but `changed_any`
(= the results). The reverse direction (actually restored but not stacked) is picked up by the results side—a run that only partly
restored and ended in `Err` is also recorded (the same rule as #1764).

The results are measured **by the real item**. Restored items disappear from the Recycle Bin, so the absence of the `$R` path is the results as it is
(for selected restore, the matched items; for restore all, the real paths of the enumerated items are noted **before** `undelete`).
**It stops at the moment even one has been confirmed**—the record needs only "whether even one came back", and this
could otherwise run as many times as there are items.

**It does not double up with the Undo of a deletion.** A restore by `Z` also passes through the same `RESTORE_ITEMS`, but because it has an
`Undo` context at submission, `apply_completion` consumes it (the same arrangement as when `DELETE_ITEMS` was added in #1758). The only thing that
reaches here in the forward direction is "Restore All".

### Virtual Trash (#1434)

A normal deletion at a storage location without a Recycle Bin becomes a move to a local set-aside folder
([file_operation_jobs.md](file_operation_jobs.md#delete-jobs-and-the-virtual-trash-1434)). The material for Undo is
`virtual_trash: Option<VirtualTrashRecord>` of the `Delete` record—the FS of the set-aside destination (`local_fs`) and
a sequence of `(original path, local path of the set-aside destination)`. The job results are carried by `TransferUndoInfo::virtual_trashed` /
`virtual_trash_fs`, and `build_delete_record` puts them in the record only when `clean` (a single source FS). `paths` / `names` are
"what actually disappeared", the part that went into the shell Recycle Bin and the part that was set aside combined.

- **Undo "copies" back from the set-aside destination to the original parent folder, and permanently deletes the set-aside destination of what could be restored**
  (`RestoreVirtualTrashJob`). It is not a move because a move across FSs deletes the source with `delete_items_partial` = a send to the shell Recycle Bin.
  A duplicate of what was restored would pile up in the OS Recycle Bin and look like something the user does not remember deleting.
  Conflicts go through the confirmation dialog, and unattended mode is not applied (so that an undo does not become a second destruction).
- **If the same deletion has a part that was sent to the shell Recycle Bin mixed in** (when a fixed drive and a share were deleted together),
  the same job also performs `restore_items`. Both come back with a single `Z`.
- **The record is split even on success** (`split_virtual_delete_undo`). An item that was [Skip]ped at a conflict in the move-back transfer
  returns as success and remains at the set-aside destination. If the whole were moved to the Redo side, the remainder could not be undone from any record,
  so the part that is done and the remainder are separated, and the remainder is returned to the Undo side. The shell side's `undelete` does not return per-item outcomes, so
  it is decided by **the success of `restore_items` itself** (the job puts the paths inside the Recycle Bin into the results only then. If it were decided by
  the success of the whole job, the shell side that did come back would fall into the "remainder" because of a failure of the move-back transfer alone). If something that cannot be judged were treated
  as done, the next `Y` would go to delete an item that had not come back.
- **The results are `(landed path, set-aside destination)`, and are resolved by the set-aside destination**. If [Keep both] is chosen at a conflict, it lands on another name such as `a~1.txt`.
  If it were looked up by the original path and moved as "`a.txt` was restored", redo (`Y`) would go to delete the existing `a.txt` that the user
  left. The target of the redo for a finished item is re-pointed to the landed path
  (even if all are finished, `Rewritten` if re-pointing is needed).
- **The pre-submission check is done at the set-aside destination**. The original location has been deleted and its absence is normal, so for the Undo of a record with `virtual_trash`, `targets_present` looks at
  the existence of the set-aside destination (`local_fs`). A container that was cleaned up on expiry is absent, and the whole record is discarded.
- **It can be restored even after the setting is turned off**. The record holds the FS of the set-aside destination, and it is not looked up from the setting at the time of undoing
  (`virtual_trash_days = 0`, etc.).
- Redo sets it aside again (`request_delete_items_to_virtual_trash`). The policy is the current setting, and if it is disabled,
  `VirtualTrashPolicy::for_redo` (it sets aside but does not clean up). If it simply followed the setting at the time of redo, the `Y` of a user who
  turned off the Virtual Trash after the `Z` would become a **permanent deletion without confirmation**—the original was a deletion that could be restored,
  but only the redo would turn into an operation that cannot be restored. The upper limit follows the setting, and when it is exceeded it stops without deleting anything.

#### Restoring and permanently deleting from the restore screen (#2714)

- Restoring from the restore screen (the command `open-virtual-trash`) submits a `RestoreVirtualTrashJob` without a history context.
  As an actual change of `RESTORE_ITEMS`, an `Opaque` is stacked (it is not tied to the `Delete` record of the original deletion).
- `DISCARD_VIRTUAL_TRASH` (permanent deletion) is **not recorded**. The set-aside is not the user's real item, and stacking it would block the `Z`
  of the deletion just before.
- Restoring a folder whose deletion at the source stopped partway (`partial`) results in a **merge**, and the set-aside side is left without being deleted.
- The `Delete` record of the same session still points to the set-aside items that were restored or removed on the restore screen. The `Z` after restoring
  stops at the `Opaque` before it, but [Delete] and [Empty all] are not stacked in the record, so
  the `Z` after that (and a selection from the undo history) ends with an error from the restore job because the set-aside destination does not exist. No data
  is lost (it was the user who decided to delete the set-aside side).

### Deletion that spans multiple source FSs (#1757)

In a deletion from the cross-cutting aggregated list (`tag://{id}`, #1318), one selection can span local and cloud.
In that case `PendingDelete::fs` becomes `None` (`from_sources` derives it with `single_source_fs`), and
`build_delete_record` stacks `Opaque { DELETE_ITEMS }`.

It is not made a `Delete` record with `trash_paths` emptied. `Delete` has the form in which both Undo (`restore_items`) and
Redo (re-delete) **throw at a single FS**, so putting one representative on it would make Redo throw a path of another FS at that FS
(the accident shape of #1545). It is the same treatment as making `PendingTransfer::src_fs` an `Option` on the transfer side, and
**not giving it the material for the reverse operation at all** is the job here (#1644).

The record itself is not dropped—`DELETE_ITEMS` is in `is_recordable_mutation`, so if it were downgraded to irreversible by "register no
context", the whole record would vanish from the history (#1758).

### A failed deletion is also recorded if anything disappeared (#1757)

A deletion that spans multiple FSs is executed in order, FS by FS, so **group 1 succeeds and group 2 fails**.
If only `success` were looked at, nothing would go into the history although real items have disappeared, and the `Z` right after would undo an unrelated operation
one before (the same failure condition as #1720).

The judgment rides on the single `TransferUndoInfo::changed_any` (set by the job layer from the results).
There are two consumers: for normal deletion, the `ForwardDelete` arm of `apply_completion`, and for permanent deletion, which has no context
(#1758), the `Opaque` recording side of `handle_completion`.

**"Which ones disappeared" is answered by a separate field (`deleted_paths`)** (#1764). `changed_any` is also set by an actual change that
cannot be named, so it cannot be used as material for narrowing the history or for tag following (`TagFollowPlan::Forget`). Tag following for permanent deletion used to be conditioned on
the success of the whole job—which, on a partial failure, **leaves the tags of the side that disappeared** (and conversely, betting on success and dropping everything makes only the tags vanish although the real items exist).

**One must not measure "whether it disappeared" by the count of `items`.** There are two kinds of deletion that hold no material for restoration
(permanent deletion produces no path inside the Recycle Bin / an FS that does not support capture returns `Ok(Vec::new())` even on success), and
by count both read as "nothing happened". The roles are separated: `items` is the material for restoration, and `changed_any` is the
mark of an actual change.

What separates this from the failure path of a transfer, which does not stack `Opaque` (so as not to block old Undos), is that **deletion is
on the side that cannot be taken back**.

### Record only "what actually disappeared" (#1764)

`build_delete_record` **narrows `paths` / `names` / `trash_paths` in alignment** to the items that could be captured
(the same shape as `build_duplicate_record` / #1427). For a deletion in which 2 items were selected and 1 remained because of a lock,

- putting all of them in makes Redo (re-delete) go to delete **even the side that remained**
- putting none in makes the `Z` right after undo **an unrelated operation one before**
- emptying only `trash_paths` (the old implementation) makes the side that went into the Recycle Bin **impossible to restore** too

and the form that avoids all three at once is "only the results". A failure in which not even one disappeared does not stack a record at all
(`None`)—if an empty record were stacked, `Z` would consume one step with "The last operation cannot be undone" and could no longer
reach the operation before it.

**There are two stages of material for narrowing.** Only the local FS can hold the key to restoration (`items`), but "which ones
disappeared" (`deleted_paths`) is known even for an FS that does not support capture. If, because the key is missing, everything that was submitted were put back,
a partial failure on the cloud would become a record that says "everything was deleted"—when narrowing by key is not possible, narrow by identity,
and only when that cannot name them either, go back to all.

**Having no material is not the same as "did not disappear".** Permanent deletion and an FS that does not support capture have empty `items` even when items disappear,
so if it narrowed to the results by looking only at whether keys exist, a deletion that succeeded would become an empty record (#1757).

A partial failure within a group is carried by the same route. The FS-boundary `delete_items` has the contract "all items if `Ok`", and
a partial failure inside a group cannot be expressed by the `Result`, so the job layer calls `delete_items_partial` /
`delete_items_permanently_partial`, which bundle the results (the same shape as
`copy_items_partial` / #1720).

However, only an FS that declares `supports_permanent_delete` executes it as a permanent deletion, and for an FS that does not declare it
(OneDrive / SharePoint / Box / Dropbox — deletion goes to the server-side Recycle Bin),
`delete_paths_inner` downgrades to a normal deletion, so `ForwardDelete` is registered as before.
The judgment is **one for the whole selection**—if even one FS that does not declare it is mixed in, the whole is made a normal deletion (#1757).
The user answers a single confirmation, so splitting by item would mean that although they answered "cannot be restored", only some items can be restored
(or the reverse).
Note that although it is registered, the `delete_items` of an FS that cannot hold a key to restoration (Seafile / Nextcloud family / pCloud, and deletions including a Dropbox folder for which no note could be taken or an OneDrive business / SharePoint for which a key could not be obtained) cannot capture the key and returns an empty `Vec`, so
the `Delete` record that is finalized has empty `trash_paths` = **cannot be undone** (recorded only). Being able to restore from the server-side
Recycle Bin and being able to put it back with NextFiler's `Z` are different things, so do not confuse them.

**Google Drive (#2712), OneDrive personal, OneDrive business / SharePoint (#2750), Box, Dropbox (files #2713 / folders #2751) and MEGA (#2756) are the exception, and a normal deletion can be
undone with `Z`**. A send to the Recycle Bin yields a **key to restoration** (`TrashedItem::trash`), so `delete_items` can return
`TrashedItem{src: original path, trash: key}`, `trash_paths` is filled, and if it declares `supports_trash_restore`
it becomes reversible. The key is an opaque value per provider, and is used only for matching in the history (equality comparison) and for `untrash_one`.

| Service | Normal deletion | Key | Undo (`restore_trashed`) |
| --- | --- | --- | --- |
| Google Drive | `PATCH /files/{id}` `{trashed: true}` | The input path (the ID does not change) | `{trashed: false}` |
| OneDrive personal | `DELETE` (note the item id with `GET ?$select=id` before deleting) | item id | `POST /me/drive/items/{id}/restore`. Not called if another item is at the original location |
| OneDrive business / SharePoint (#2750) | Before deleting, note `sharepointIds` (site) and `webUrl` with `GET`, list the site's `recycleBin/items` of **Graph beta** for the same name (before) → v1.0 `DELETE` → list again (if there is no new row, 4 times in total at 300 ms intervals). Add the id of the one item that increased to the key (for 2 or more, narrow by the `deletedFromLocation` being that of the original parent's location). When the site cannot be built, the beta listing fails, or it cannot be narrowed to one, **no key = that deletion cannot be undone** (the deletion itself succeeds) | `{driveItem id}\|{original parent id}\|{item_path}\|{site}\|{recycleBin id}` (the recycleBin id is new for every deletion, so the key changes on the re-delete of Redo and `trash_paths` is updated) | `POST beta/sites/{site}/recycleBin/items/restore {"ids":[one item]}` (a per-item error in a 207 is an error). Check before calling—another item at the original location → `AlreadyExists` (calling it would rename the existing one), the same id → already restored, absent from the Recycle Bin (`$filter=id eq` is empty) → cannot be restored (removed from the record), the original parent is not at the original parent's path → error and keep the record (calling it would restore into a different folder of the same name). **Beta may change without notice**—even if it changes, the deletion succeeds and only `Z` becomes unusable. Round trips increase by two listings per item |
| Box | `DELETE` (goes to the Recycle Bin) | The input path (the ID does not change) | `POST /{files\|folders\|web_links}/{id}` |
| Dropbox (file) | `files/delete_v2` (note the file id in the response) | `id:...` | `files/restore` with the latest rev of `list_revisions`. Not called if another item is at the original path |
| Dropbox (folder) | **Before** deleting, note the files under it (relative path, id, rev) and empty folders with `list_folder {recursive}`, and then `files/delete_v2` (contents cannot be listed after deletion). If the number of round trips exceeds 100, no note is taken | `dbxtree:{JSON of the note}` | Not called if the folder contains a file with an id that is not in the note at the original location, or a file with a noted id at a relative path different from the note (PR#2786 P2). Missing files are restored with `files/restore` using the noted rev (a 409 `in_progress` is not re-called but waited out until it comes back), and empty folders are created with `create_folder_v2` |
| MEGA | `m` (to the Recycle Bin node) | The canonical chain at deletion time `/<chain>/<handle>` (the handle does not change. The part before it is the original parent) | `m` to the original parent. Catch up with the server (`sc`; if it fails, refetch with `f`), then confirm the same name under the original parent and whether the parent is in the Recycle Bin |

`CloudProvider::trash_one` returns `Result<Option<PathBuf>>`, and `None` means "it could be deleted but there is no key to put it back"
(a Dropbox folder for which no note could be taken). The material is put in **only when every item that could be deleted has a key**—if only some were put in,
`undo_controller::build_delete_record` would drop the items without keys from the record, and items that cannot be restored would silently vanish from the history.
If even one is `None`, that whole deletion becomes a record that cannot be undone. The results of `restore_trashed(items: &[TrashedItem], ..)`
(`TrashRestoreOutcome`) are returned **by key**.

For Undo, `RestoreItemsJob` restores with `restore_trashed` **in the reverse order of the deletion** (if a parent and a child are put in the same deletion, in the same order
the parent is still in the Recycle Bin and the restore of the child gets a 404 and falls to "can no longer be restored". #2713), and Redo sends them to the Recycle Bin again. Permanent deletion (`Shift+Delete`) remains `DELETE` and
`Opaque` as before. An item that was removed from the service's Recycle Bin before the undo cannot be restored and ends in an error, but
**the history is not blocked**—`restore_trashed` returns per-item results (`TrashRestoreOutcome`), the part that could be restored is moved to
Redo, and the part that is certainly gone (a 404 of untrash, etc. = `PathNotFound`) is removed from the record (`split_trash_restore_undo`,
`HistoryOutcome::Reduced`). Items left unprocessed by a temporary failure or cancel remain on the Undo side and can be retried. An item that stopped because an item of the same name exists at the original location (`AlreadyExists`) likewise remains on the Undo side (it can be `Z`ed again after changing the name).
Redo (sending to the Recycle Bin again) is split the same way—the items that could be sent go to the Undo side, and the items that could not be sent remain on the Redo side
(`split_trash_delete_redo`. If the whole were returned to Redo, the items in the Recycle Bin would be in none of the records, and the `Z` right after would undo
an unrelated operation one before).

Folder sync (#940) mixes copies and deletions within one job (`SyncApplyJob`), so the reverse operation
cannot be expressed by a single Undo entry (there is no means to correctly do "delete the copies and restore the deletions" in one step).
`SyncApplyJob` does not write `TransferUndoInfo`, and the submitting side does not register a `JobHistoryContext` either, so
nothing is stacked in the history. Deletion in a mirror goes to the Recycle Bin, or to the Virtual Trash on locations without one (#1434 / #3072), so it is put back by restoring from there; an item that can go to neither is kept and shown as such in the preview. The right-side versions that left-to-right mirror copies overwrite are **copied** into one Virtual Trash unit before anything changes (#3088; on every location, only when the Virtual Trash is on), and are then overwritten in place, so they are restored from the Virtual Trash restore screen; update mode and right-to-left copies overwrite in place without a copy.

The completion notification is received by `FileOperationController::handle_*` (`file_operation_controller.rs`), and
`UndoController::handle_completion` → `UndoState::apply_completion_with_tag_spans` updates the stacks
(the `apply_completion` below refers to this body. The `apply_completion` with fewer arguments is a
wrapper for tests and does not carry the tag count of a batch rename).

- If it matches no pending entry (`apply_completion` is `false`), succeeded, and is a mutating irreversible operation
  (`is_recordable_mutation`. copy/move/compress/extract, split `SPLIT_FILE` and join `JOIN_FILES` (#868),
  `CREATE_CHECKSUM` (#1391), `CONVERT_TEXT` (#1369), permanent deletion `DELETE_ITEMS` (#1758), and the "Restore All"
  `RESTORE_ITEMS` (#1784. Only the condition for stacking is the results)), an `Opaque` is stacked with `record_opaque`. The reversible kinds
  (create/rename/duplicate, and normal deletion that has a context) and the bulk attribute/timestamp change of #939 record a real record
  via `Forward`, so they are not included here (including them would double-record with `record_opaque`).
- When a new forward operation is stacked on `undo_stack`, `redo_stack` is cleared (standard undo semantics).
- **When real files changed even on failure** (there are completed items / overwrite / a move source remains / what an item that failed partway left at the
  destination = `changed_any`, #2633), it handles things to prevent a branch of the history
  from being destroyed. If there is a completed reversible subset, a `Copy`/`Move` is stacked with `build_partial_transfer_record` to make a manual Undo possible (#544; partial results are kept, following Explorer), and even
  when a reversible record cannot be made, if an actual change remains, only `redo_stack` is cleared. An item that failed partway (the cross-FS
  `Failed { wrote: true }`) is not put in the record that can be undone (`items`), and only discards the Redo via `changed_any`
  —a copy does not have the landing of what it left at the destination in its results (`Failed` does not carry `dest`), and for a move the source remains, so
  putting the destination's item back would conflict.

### Generating TransferUndoInfo (worker side)

A copy/move job aggregates the actual destinations and whether anything was overwritten in `TransferUndoAccumulator` (`jobs.rs`) during execution.

- A native transfer (the OS / server-side `copy_items`/`move_items`) captures the `psinewlycreated` (actual destination) of `PostCopyItem`/`PostMoveItem`,
  judges an overwrite by matching against the pre-existence snapshot, and
  returns a `TransferDest` per top-level item (`add_native`). An FS that cannot capture the actual destination (cloud services, etc.) returns
  an empty `Vec`, and is judged irreversible (`clean = false`) from the count mismatch.
- The streaming route (cloud services, etc.) obtains the destination from the `ItemOutcome` of `cross_fs_copy_items`
  (`add_streaming`). Anything other than `Copied` / `Converted` is `clean = false`.
- **A top-level item that landed on an existing item at the destination is `Landed`** (#2532). A path-type destination continues to the synthesized path even if `create_dir`
  fails because it exists (S3 succeeds idempotently), so a merge of folders does not appear in the return value.
  `copy_one_item` checks with `try_exists` before creating, and treats anything other than `Ok(false)` (exists, or cannot be checked) as a landing.
  The same applies when a top-level file is [Overwrite]n. `add_streaming` puts this in the results, then stacks it in
  `overwritten` and sets `clean = false` / `overwrote = true`—the same treatment as
  `TransferDest.overwrote` of a native transfer, and the split of Move's Undo / Redo (`split_move`) removes that item from the
  record. A destination based on IDs (`requires_create_before_write`) creates a new one of the same name or fails to create, so
  it is not checked. **In a forward cross-FS move, if there is even one landing, the whole job cannot be undone**
  (on success `build_transfer_record` makes it `Opaque`, and on a failure partway `overwrote` makes
  `build_partial_transfer_record` not build a partial record)—the same treatment as a merge in a native transfer,
  and the newly carried items of the same job are also taken out of Undo's scope.
- An overwrite is detected by `TransferDest.overwrote` (native) and `ConflictResolver::overwrote()` (streaming). `finish` writes the aggregated result out to `JobContext.transfer_undo`,
  and it is carried to the UI as `notify_complete` → `CompletePayload.transfer_undo`.

A delete job likewise puts the `(original path, path inside the Recycle Bin)` of the top-level items that could be captured into `transfer_undo`.
**Even on failure, what had disappeared up to then is put in**—the FS-boundary `delete_items_partial` /
`delete_items_permanently_partial` return the results (`DeleteOutcome`) and the outcome separately, so even leaving with `?`
does not lose the results (#1764. The same shape as `copy_items_partial` / #1720).

## Move-back Destination of a Cross-FS Move (#542)

The Undo of `Move` returns the `dest` files to **the original location** (`src_parent`). `src_parent` is captured by `source_parent_dir` at submission
in the FS-boundary form from the state of the active pane.

- **ListView selection**: the selected items are children of the current directory, so the move-back destination is the current directory itself.
- **TreeView selection**: the selected node itself is the target of the move, so the move-back destination is its parent
  (`VirtualPath::parent()`). If the parent cannot be obtained (a root selection, etc.), it falls back to the current directory.

`to_path_buf()` returns the FS-boundary form, so even for ID-based FSs (`gdrive://{folder_id}` of Google Drive)
it correctly points at the parent folder, and an Undo in the cloud→local direction can restore to the original location. With the `src.parent()` derivation,
the parent cannot be derived on GD and it breaks, so **keeping the real directory** is the key.

The reverse operation of a cross-FS move goes through the cross_fs route "move-back transfer → delete only the items that could be moved back", and
can be safely undone in both directions (local⇔cloud) without depending on Recycle Bin capability. Between different accounts it likewise goes through
the same route with `is_same_filesystem == false`. The Undo of a cross-FS **copy** is a send to the destination FS's Recycle Bin, and it is reversible only
when the destination has a Recycle Bin that can be restored (#2781. "The Meaning of the `clean` Flag" above).

**A move that includes descent aggregation (#1984) also became reversible (#2030 / #2033).** With `src_parent` alone, moving back n items that had been
scattered across the hierarchy would be a wrong restoration that spills them into one folder. `OperationRecord::Move` separately has
`undo_placements` (destination path → relative hierarchy of the move-back destination and original name), which the recording side
(`build_transfer_record` / `build_partial_transfer_record`) assembles from `PendingTransfer::descended` and
the results. **The judgment moved from the submitting side to the recording side**—`undo_src_dir_for` on the `FileOperationController` side
was removed, and the submitting side passes `selection_src_parent` as it is regardless of whether there was descent.

**The material is not the spelling of the boundary path but the real names the FS returned at expansion time** (#2033). `expand_descended` holds
"the real-name segment sequence of that branch" and "the real name of the file" in the process of descending below, so it carries them as
`TransferUndoInfo::descended_placements` (source path → `DescendedPlacement`) as they are,
and the recording side never reads the spelling. #2030 derived it by dividing the result path with `strip_prefix`, but that holds only for **FSs whose boundary path segments are decoded real names**,
and the following two remained irreversible—both get on the same route by carrying the real names.

- **Flat-id clouds** (`gdrive://{id}` / `box://{id}`) … the boundary form is just the id at the end, so
  there is no containment between parent and child, and the spelling cannot be divided.
- **Clouds with https:// URLs** (SharePoint / OneDrive / Dropbox) … it can be divided, but the divided segments are
  percent-encoded and **not real names** (`Photo Album` is `Photo%20Album`). If this were passed to
  `ensure_dest_subdir` as the real name, Graph's `create_dir` puts the received name into the JSON body as it is, so
  **a folder with that spelling is created and the API returns success**—which was worse than "cannot be restored": "restoring to a different place and claiming success".

**If it still cannot be derived, it remains `Opaque` as before.** The judgment is in the single place `flatten_descend::origin_of`, and
`DescendedPlacement::origin` becomes `None` in two cases:

- Items for which **the listing carries the location** (those that descended from a search / tag aggregation) … the move-back destination is "where the selected items were
  lined up", so there is no material to build a relative path from there. This is distinguished by `dest_name` being filled.
- When a **spelling that cannot be interpreted as a one-level child** (does not satisfy `is_plain_child_name`) is mixed in.
  The Windows generation rule (`is_generatable_name`) is not imposed—the move-back destination is the source itself, so the results show that a spelling like `a*b.txt`
  can be placed.

If even one cannot be derived, the whole transfer is downgraded to irreversible. Restoring to a place derived halfway is worse than not restoring.

**It can be restored even if the container is gone (#2029).** A descent-aggregated move deletes the source folders that became empty after carrying is finished, but the `rel_dir` of the move-back transfer
is recreated by `ensure_dest_subdir` for the intermediate folders, so there is no need to put the container in the record. However, **a container recreated by Undo remains after Redo**—Redo only re-moves
the expanded sequence of files with the forward placement and does not pass through descent (= the disposal of the container). **Lifting (#1439) has the same constraint**—
Undo recreates the container from `DescendedPlacement.origin` (the container's real name `rel_dir` and the child's real name `name`) and
puts the children back, but Redo only carries the children again and does not delete the container. The real path of the container that Undo recreated
does not exist at recording time and cannot be derived from the name on an FS with flat ids, so the form of putting the container itself in the record and deleting it on Redo as well
is not adopted. A folder that **had no file at all** underneath is also not restored by Undo (there is no item to
put in the move-back transfer).

Derivation is imposed only on descended transfers; imposing it on ordinary moves too would drop the moves of flat-id clouds
wholesale into irreversible. **The forward placement (`placements`) is also copied from the same results**—the value at submission points at the folder
before expansion and cannot be looked up from the expanded files, and left as it is, only Redo would lose the collapsed names and
flatten (a defect of the same type as #1645). **The same applies to copy** (#2033)—its Undo only sends the destination to the Recycle Bin
and does not need a move-back destination, but Redo needs the forward placement. However, for copy, **the record is not dropped even if it cannot be derived**
(it falls back to the value at submission)—downgrading to `Opaque` would make even a copy that could be undone vanish from the history.

### The effective value of "verification" of a move is kept in the record (#2621)

Verification of a move (re-reading the destination and checking it before deleting the source) can be turned on, besides the setting, **for that one time only** in the destination input dialog.
This effective value is kept in `OperationRecord::Move::verify` (copied from `PendingTransfer::verify` into the records of both
the success path and the failure path), and Redo follows the record without re-deriving it from the setting
(`redo_move_behavior`). If it were re-derived from the setting, the verification that was turned on for one time in the dialog would be dropped, and a redo of the same move
would delete the source without checking (PR#2623 review P2). The move-back transfer of Undo never verifies. When the record is
split (`split_move`), both sides inherit `verify`.

## Executing Undo / Redo and Hardening (#561)

`perform_undo` / `perform_redo` work symmetrically.

1. **Serialization guard**: while `has_inflight_history_job()` is `true` (an Undo/Redo job is in flight), it does
   nothing. This prevents the strict reverse order from being disturbed by concurrent submission from consecutive Z/Y, and the stacks from breaking down because
   the push-back on failure races. Forward operations (`Forward*`) are not history navigation, so they are out of scope.
2. **Pre-submission judgment `classify`**: looks at the top of the stack and classifies it into the following 4.

   | Judgment | Condition | Behavior |
   | --- | --- | --- |
   | `Empty` | The stack is empty | Info toast (end of the history) |
   | `NotReversible` | The top has `is_undoable() == false` (`Opaque`, etc.) | Warning toast; older operations are not jumped over |
   | `TargetMissing` | The target of the reverse operation/re-application is **certainly** absent locally (`try_exists` is `Ok(false)`) | Discard the record and show a warning toast (safe failure) |
   | `Ready` | Executable | pop and submit to the JobManager |

3. **Pre-submission existence check `targets_present`**: obtains with `target_paths` whether the targets that the reverse operation/re-application touches
   really exist on the local FS and checks them. If a target has disappeared for an external reason, submitting the job → a hard failure →
   a push-back would retry the same record forever and the stack would jam, so it is detected before submission and discarded.
   For cloud FSs (no Recycle Bin capability), `exists()` is network I/O and would block the UI, so it is skipped and
   left to the job failure route as before. For the existence check, `FileSystem::try_exists` is used, and only `Ok(false)`
   (certainly absent) treats the target as absent and discards the record. For `Err` (cases of "unknown" such as a momentary NAS disconnection), the
   record is kept and left to the job failure route as before (on failure `apply_completion` returns it to the stack) (#2140).

The "targets needed for success" that `target_paths` returns change with the direction.

| Kind | What Undo touches | What Redo touches |
| --- | --- | --- |
| `Rename` | `new_path` | `old_path` |
| `BatchRename` | `new_path` of all items | `old_path` of all items |
| `Create` | `created` | The parent directory (by `CreateKind`) |
| `Duplicate` | The products of all items | The duplication sources of all items |
| `CreateFiles` | The products of all items | The creation destination `parent` |
| `CreateDirs` | The newly created roots (`created_roots`) | The creation destination's parent `parent` |
| `Shortcut` | The generated `.lnk` | The link target (`src`) |
| `Link` | Not checked beforehand (the Undo job checks each item against the note, and treats those that are certainly absent as already cleaned up. If the whole record were discarded because one was absent, even the remaining links could no longer be undone. #2369) | The link target (`target`) |
| `Delete` | `trash_paths` (inside the Recycle Bin) | The restored `paths` |
| `Copy` / `Move` | The generated `dest` files | The `src` files |
| `SetAttributes` / `UpdateTimestamps` | The `path` of all items (the same regardless of direction) | The `path` of all items |

### Moving Between the Stacks (`apply_completion`)

Moves the record according to success or failure for each `JobHistoryContext` of the completion notification.

- `Undo`: success → to `redo_stack`. Failure → returned to `undo_stack` (to keep the state consistent). **The position to return to is
  not the top but the position of that entry's `EntryMeta::id`** (`reinsert_undo`, #1463. See "Arbitrary-selection Undo" below).
- `Redo`: success → to `undo_stack`. Failure → returned to `redo_stack`.
  - **Redo of Delete (re-delete)** creates a new `$R` path inside the Recycle Bin, so `rebuild_redo_record` rebuilds `trash_paths` from the
    `undo_info` captured by the re-delete. If the old paths stayed, the next Undo would try to restore
    a nonexistent path and fail.
- **If the Undo / Redo of a batch rename partly fails, the record is split into "the part that is done" and "the rest"** (#2358).
  Even on failure, the items that were actually restored (redone) are in the results (`TransferUndoInfo.items`). If the record is
  returned to the original stack as it is, then at the next `Z` the `new_path` of the finished items no longer exists, so
  `targets_present` returns `TargetMissing` and **the whole record is discarded**. Then the items that could not be restored
  can never be undone again, and the items that did come back cannot be redone. Before #2366 this happened every time on the Undo of a batch that
  contained a rename that fixed the abnormal name `dot.` (`validate_new_file_name` rejected the destination `dot.`). Now it
  happens when only some came back because of a lock in use or the shell's [Skip].
  - The judgment is gathered into the one function `split_history_outcome`. An item is "done" when, for Undo, its `new_path` and, for Redo, its `old_path`
    appears on the old-path side of the results. With 0 items it returns to the original stack as before, and with all items it is
    treated the same as success (a cancel was raised at the very end, etc.).
  - When split, the done part is stacked on the other stack with the same rebuild as on success (`rebuild_undone_record` / `rebuild_redo_record`),
    and the rest is returned to the original stack. It is symmetrical with the forward batch rename stacking a partial success as one batch of the results
    (`build_batch_rename_record`), and **only what actually moved is transferred**.
  - The tag changes (`tag_changes`) are also split at the same boundary, and only the done part is applied (`follow_tags`).
    With a flat sequence of changes, items cannot be decided by matching key names (an item whose tag is only on its descendants
    has no change at the top. Items of the same name cannot be told apart either when batch-renamed from search results). So, when recording forward, the per-item
    counts `HistoryEntry::tag_spans` are left in the same order as entries. When there is no boundary or it does not match,
    everything is put on the rest side (undoing the rest aligns all tags to the old keys).
  - `apply_completion_with_tag_spans` and `follow_tags` go through the same judgment function. Splitting in only one of them would
    put the stacks and the tags out of step.
  - For a record that was split without a boundary, if the done part is redone first and then the rest is undone, the tags of the redone
    items also go back to the old keys. The boundary is lost only when `align_tag_spans` makes an inconsistent record `None`.
  - The rest after splitting is returned to the original stack regardless of the kind of failure (it is not discarded). A cancel, the shell's
    [Skip], a UAC denial and a lock in use are the user's decision or a temporary state, and discarding would make it impossible to restore later.
    In #2358 there was a mechanism "discard if retrying the rest made no progress at all and the error is a name validation error", but
    the cause that failed every time (the next item) was fixed in #2366, so it was removed.
- **The Redo of a duplicate also rebuilds the record from the results regardless of success or failure, and on a partial failure splits it into "the part that is done" and "the rest"**
  (#2487).
  - The rebuild goes through the same `build_duplicate_record` as forward. A local duplicate returns the finished product under the temporary name
    (`name.nfdup-…`) if the rename from the temporary name fails, so if the record's `created` were left as it is, the next Undo would go to delete **another item**
    that later used that name. If there are no results, the original record is kept.
  - If the user created an item with the same name as one of them after the Undo, the redo recreates only one and the other
    fails with `AlreadyExists`. If the whole record were returned to the Redo side, the recreated item would be in none of the records and could not be undone. If the whole were moved to the Undo side,
    tags would be copied to the destination of the failed item (the user's item of the same name).
    So `split_duplicate` (shared by Undo and Redo) puts the items whose `source` appears in the results on the Undo side and the rest on the Redo side.
  - The copy of tags (`Copied`) does not use the boundary (`tag_spans`) but is sorted by whether it is under the identity key of each item's **planned** product.
    A change that belongs to no item is put on the rest side. After sorting,
    `history_tag_changes` re-points the copies of the items that landed differently to the keys of the actual landing (the same reason as
    rebuilding the record). If the sorting were done with the keys after re-pointing, the copies of items that landed differently would fall to the rest side.
  - A file deleted from the source since the duplicate is not in the item that the redo creates anew, and its tag would go to a key with no file (#3465; the same hole
    as the redo of a copy, #3461). So the redo turns each tagged key below a planned product back into the source by its path below that product
    (`redo_duplicate_probe_sources`) and hands the list to the job (`JobManager::request_duplicate_items_probing`), which asks the file system before duplicating and
    notes those certainly absent in `TransferUndoInfo::gone_sources`. `without_gone_duplicates` takes their changes out of what is applied now, before the re-pointing
    above (the keys still spell the planned product), matching each by the case rule of its folder (`UnarrivedRows::landed_under`) and only against the item whose
    product the key spells at its head (`duplicate_owner`): `A\F~1` and `a\F~1` can be two products of one duplicate. The record put on the Undo keeps
    them for a later redo. A file system whose keys go by identity is not asked, and an unknown answer keeps the tag.
  - A partial failure of the Redo of a copy is split for the same reason (`split_copy`. #2513). The "done" judgment is the left side of the results
    (the source `src` handed to the redo; it comes back as the path that was handed in). However, an item whose landing differs from the destination in the record
    (a collision-avoiding alternative name) is not made done and stays on the Redo side. The Copy record is not yet rebuilt from the results (#2514), so
    if it were made done, the planned destination = the user's file of the same name that collided would be sent to the Recycle Bin by the next `Z`. The placements
    `placements` are sorted together with the items, and the copies of tags by the boundary `tag_spans` (the same as the Undo of a copy, #2495).
  - A partial failure of the redo of a bulk creation (`CreateDirs`. #1365) is not split and the whole is moved to the Undo side. The roots are
    rebuilt from the results so there is no rest to hold, and tags are not moved either.
  - Bulk file creation (`CreateFiles`. #2678) **is also split on a partial failure of the redo** (`split_create_files`).
    Unlike `CreateDirs`, the names that could not be recreated (the user created the same name after the Undo) stay on the Redo side
    —if the whole were moved to the Undo side, the next `Z` would send the user's file to the Recycle Bin. The "done" judgment is, for Undo,
    the `deleted_paths` of the delete job, and for Redo, whether the product is on the right side of the results (the created path).
- **If an Undo that sends products to the Recycle Bin partly fails, it is split into the part that could be sent and the rest** (#2492). The Undo of duplicate, bulk folder
  creation, bulk file creation and shortcut creation is a delete job that sends the products to the Recycle Bin, and a lock in use
  or the like can leave only some of them. If the whole were returned to the Undo side, the pre-submission check of the next `Z` (`targets_present`) would not hold
  for the items already sent and the whole record would be discarded, and the remaining products could never be undone. So, using the fact that the delete job puts the items that disappeared
  even on failure in `deleted_paths` (as the paths that were handed in), the part that could be sent goes to the Redo side and the rest goes to
  the Undo side (`split_duplicate` / `split_create_dirs_undo` / `split_shortcut_undo` /
  `split_create_files`).
  - Bulk folder creation (`CreateDirs`) is split by roots (`created_roots`), and the submitted items (`entries`) are sorted by
    `entry_roots` (in the same order as the items; the root each item belongs to). A root is a real shell path, and because of the recreation on elevation
    (#2344) it can have a different name from the input spelling (`A` → `A (2)`), so it cannot be looked up with a path synthesized from the input.
    When `entry_roots` does not have the same count as `entries` (a contract violation), it is not split.
  - Shortcut and bulk creation do not move tags, so `tag_changes` is put on the side that stays (`rest`). For a duplicate, the copies of tags are sorted by whether they are under the top key of the product.
  - The Undo of link creation (`Link`) is likewise split if there are items that could not be checked against the note (`identity`) and were left undeleted
    (`split_link_undo`. #2369). The part that has been cleaned up (sent to the Recycle Bin, certainly absent, or swapped for a different item) goes to the
    Redo side, and the part that was left goes to the Undo side. This is so that a `Z` again after the connection returns does not re-check even the items already sent,
    and the swapped items are moved to the Redo side because they are no longer links that were created.
- **The Undo of a copy is also split into the destinations that could be sent and the rest** (#2495). The "done" judgment is the `deleted_paths` of the delete job
  (`split_copy`). The forward placements `placements` move together with the items, and the copies of tags are sorted by the per-item counts
  `tag_spans`. How the redo of a copy is split is the same type as the Redo of a duplicate above (#2513 / #2514 / #2521).
- **What a redo of a copy merged into an existing item is in no record, but its tags are applied** (#3429). The files were carried, so
  `landed_copy_tag_changes` copies their tags at this completion only, with the keys pointed at the real landing, even when only the case differs.
  - A tag is applied only for a pair `(source, landing)` in the results (`tag_follow::arrived_copies`), because the place in the record can hold an unrelated file. The
    rows that did not arrive (`TransferUndoInfo::unarrived`) are not enough: a file that was gone from the source leaves none, nor does one kept as `a (2).txt`. The
    pairs are in `TransferUndoInfo::merged_arrivals`, from the events of the shell (`NativeCopyOutcome::merged_arrivals`) or from the streaming copy.
    At a local destination the job reads the names from the disk (`real_landing`): the shell reports the spelling of the source where the user chose to overwrite.
  - A folder that a streaming transfer brought only in part is not in the results, because it cannot be undone and stays in the record for the next try. It is in
    `TransferUndoInfo::partly_arrived` (#3444), and `partly_arrived_tag_changes` copies the tags of what arrived at this completion only: by the pairs where the folder
    was there before, otherwise by leaving out the rows that did not arrive. In a new folder two files of the transfer can still meet (`A.txt` and `a.txt` from SFTP or
    a ZIP), so a child that landed under another name is noted as a pair there too (`is_renamed`; `paired` is false, and the rest goes by name). The Undo / Redo of a move copies them too, because a move that skipped something keeps
    the whole sending side. A first copy or move does the same in `TagFollowPlan::unrecorded_changes`.
  - A folder that failed or was canceled midway is in the same list (#3449; `ItemOutcomeKind::Failed { arrived }`). Every file that was written before the stop counts as
    arrived. The one that stopped it and those not tried do not: after a failure they have rows, after a cancellation `StoppedArrival::missing` names them
    (`TransferUndoInfo::unarrived` holds both). A folder whose creation failed, in which nothing arrived either, is not at the destination, so it gets no tag. A cancelled redo
    of a copy applies no tags of `partly_arrived` at all, as for what merged (#3429).
  - The redo of a copy that brings a folder created anew only in part also leaves out the files gone from the source (#3475), as for a folder that arrived completely (`gone_sources`, below).
    Where the first copy kept a child under another name (`a.txt` as `a~1.txt` beside `A.txt`), the change is turned back into the names at the source (`tag_follow::NamesAtSource`) and
    matched there with the rows and the gone sources, and if the child arrived without a pair this time, it has its own name again and the tag goes there. Only the pair of the child itself
    counts, not that of a folder above it: a destination that ignores case puts `sub` into `Sub`, and what is below can be from either. If `sub` did not arrive, the tag of the
    folder stays at `Sub`.
  - Under a folder that was created, only the rows that did not arrive are taken out (`UnarrivedRows::landed_under` carries them over to the arriving side, which is all
    that a `Copied` change holds). The record keeps these changes for the next redo, which can bring the file.
  - A file deleted from the source since the copy leaves no row, and the created folder holds nothing of its name (#3461). So the redo turns the landing of each
    tagged file below its items back into the source (through `descendant_landings` where it was noted under another name, otherwise by its path below the item;
    `redo_probe_sources`) and hands the list to the job (`JobManager::request_copy_items_probing`). The job asks the source file system before the transfer, on its
    own thread (each probe names its item, `SourceProbe`, because below a flat ID a child does not start with its folder; an archive answers them together, `FileSystem::try_exists_each` / `ArchiveProvider::exists_each`, and a ZIP in one scan by the rule of its lookup), and notes those certainly absent in `TransferUndoInfo::gone_sources`, which are taken out like the rows (one noted under another name is matched at that landing, `gone_at_recorded_landings`). The record put on the Undo keeps the noted pair of such a child (`rebuild_copy_landings`), so that the next redo asks about it again while it is still gone. An unknown answer keeps the tag. A landing
    that cannot be turned back (an ID-based key, or a name below an ID that the record does not note) is not asked about.
    - The kept pair goes along with the item, as the key in the record does (#3468; `pairs_left`, `tag_follow::retarget_redone_copy`): a child that did not arrive has no landing of
      its own, so neither may take the landing of another, nor the name it has at the source. If they came apart, the redo that brings the child back could not tag it.
      Where one end goes by identity and every arrival is noted, that is every child without a pair this time, also one the source gave no answer about.
      A child that is matched by its source goes to its landing also when that is in another folder now (`tag_follow::reparented_keys`): out of Google Drive, a restored file can come back elsewhere.
    - **Where the keys of the destination go by identity (MEGA), nothing is asked** (#3468). Every arrival below an item is noted there (`descendant_items`), so
      `without_unarrived_copies` keeps a change only for a noted arrival, whatever kept the others away, and `rebuild_copy_landings` keeps the pairs of all the others. A copy to
      Google Drive, Box or pCloud records no tag at all, so its redo has none to misplace.
    - A file that was gone can be restored while the job runs. It is carried if its folder had not been yet, and is not if it had, so asking the source again cannot
      tell. After the transfer, in the redo and in a first copy or duplicate, `gone_after_transfer` looks for each gone source in each item of the results and notes
      those that hold it (`GoneSource::arrived_in`); the readers leave out a tag only for an item that does not. The pairs that the job noted decide. Where they do
      not name everything (a folder created anew between path-based file systems), the destination is asked for the name below the item, and where the folder of the
      source tells names apart by case, the listing there must spell the name the same (a server can find `back.txt` for `BACK.txt`), or it is the file of a twin. It is not asked below an item that landed on an existing one,
      where an unrelated file can have the name. An error counts as "not there".
    - A first copy or duplicate asks in the same way (#3466): `TagFollowPlan::source_probes` lists the tagged keys below the items from the keys of the plan, and
      `arrived_item_changes` treats `gone_sources` like the rows. The key is on the sending side there, so nothing has to be turned back. The changes left out are not in
      the record either, as for a skipped file, so a redo after the file was restored brings the file without its tag.
    - A first move does the same (#3471), and its `Moved` changes leave the key of the gone file at the source. MEGA handles are asked about only when the move
      stays within one file system: there the keys below the item go by prefix, everywhere else only by the landings.
  - When a merge is taken apart because a file and a folder collide inside it (#3409), the children that overwrote a file or merged into a folder are handled the same
    way (`landed_children`).
  - After a cancellation nothing is applied for what a redo of a copy merged (`JobEnd` tells a cancellation from a failure).
- **The Undo / Redo of a move, and a first copy or move, go by the same pairs** (#3446; `tag_follow::landed_moves`, `TagFollowPlan::changes`). The rows that did not
  arrive are not enough there either: they hold neither a file that was gone from the source, nor one that a cancellation left behind, nor one kept as `a (2).txt`.
  - On one volume the shell moves a subfolder that the destination does not have in one event, and does not name what is below it. The result code of the event tells:
    `COPYENGINE_S_DONT_PROCESS_CHILDREN` means that the whole subfolder went at once (`win32_error_codes::carried_in_one_piece`), and its pair stands for everything
    below it (`DescendantLanding::whole`; `MergedArrival::whole` for the item itself). Any other code means that the children have events of their own, so an unknown one
    leaves a tag behind rather than put it on an unrelated file.
  - A move removes the folders it sent, so the progress sink asks for their rule about case (`exact_sent_dirs`) as it passes them, not after the job.
  - What arrived before a cancellation keeps its tags, in a first copy or move and in the Undo / Redo of a move.
- **The Undo / Redo of a move leaves the key of a file that is gone from the sending side** (#3467). Where nothing merged there are no pairs, and such a file leaves no row,
  so its tag would leave the key that restoring it from the Recycle Bin brings back. As in the redo of a copy, the job asks before the transfer
  (`move_probe_sources`, `JobManager::request_move_items_probing`) and notes those certainly absent in `TransferUndoInfo::gone_sources`. A `Moved` change holds the key of the
  sending side, so nothing is turned back, and an ID is asked about too, with the item whose span holds it. The case rules of the folders are asked before the transfer, because a move takes the folders away.
  - `without_gone_moves` takes the changes out at the start of `history_applied_tag_changes`, so that it holds for every part (carried whole, merged, opened, arrived in part), and
    counts the spans again.
  - After a cancellation, a place on a local disk is still asked whether a file restored in time arrived (`note_gone_sources`): its folder was moved away with it. A network share
    (UNC, mapped drive, or behind a link, also one below the destination) or a server is not asked any more, so there the tag of such a file stays at the old key.
  - The record put on the other stack is split as always (`split_move`), not narrowed: an item that it holds keeps these changes, so that the next step
    takes the tag along if the file is back.
- **A rename and a batch rename do the same, first and in their Undo / Redo** (#3476). `TagFollowPlan::source_probes` and `move_probe_sources` list the tagged files below the items
  (`JobManager::request_rename_probing`, `request_batch_rename_probing`), `gone_before_rename` asks and `gone_after_rename` notes those certainly absent, and
  `tag_follow::never_carried` takes their changes out, for the first rename and in `without_gone_moves`.
  - Below an item renamed only in case, in a folder that ignores case, a gone file is not noted: its old path leads to the renamed folder, where it is listed with the new spelling.
  - A file system that does not report where a rename landed (all but the local one) has results only if something was gone, and then without a pair in `items`, so that the planned
    destination is still the submitter's.
- **A child that a transfer renamed inside a new folder** (#3451). Between path-based file systems the job notes only the children that landed under another name
  (`TransferUndoInfo::renamed_below`; all the pairs go to `descendant_items` only where one end is ID-based, `job_manager::records_descendants`). A first copy or move
  reads them like the pairs of `partly_arrived` (`has_renamed`), and the record of a copy keeps them in `descendant_landings` (`TransferUndoInfo::landings_below`).
  - The Undo of a move brings such a child back under the name it has, not the one of the source, while the record holds `sftp/F/a.txt` ⇄ `C:\new\F\a~1.txt`.
    `tag_follow::carried_names_below` makes the names below each item on the landing side those of the sending side (or of the pair this transfer reported) before
    the tops are re-pointed, where both keys go by names and the names differ beyond case. The record pushed to the other stack holds the result, so the Redo
    carries it back as it is.
- **The Undo / Redo of a move is split four ways: the items that could be carried, the items that landed on existing items, the items that were descended into and expanded, and the rest**
  (`split_move`. Failure #2496, the case where an item that was [Skip]ped remains even on success #2502, landing on another name #2499 / #2507,
  merge into an existing item and descent #2527 / #2528).
  - The direction is read as "the side that sent" and "the side that arrived". Undo sends the destination `dest` and arrives at `src`, and Redo sends the source `src` and
    arrives at `dest`. An item is done if the sending side appears on the left of the results. **It is split even on success** because an item that was [Skip]ped in the shell's
    confirmation returns as success and does not appear in the results (if the whole were moved, the pre-submission check of the next operation would not hold for the items that remained at the original location
    and the whole record would be discarded).
  - An item that landed on an existing item (`TransferUndoInfo::overwritten`. The shell silently merged a folder, or [Replace]
    was chosen) contains the user's original item on the side that arrived, so it is removed from both records (the same as a forward merge or overwrite
    becoming `Opaque`). However, the contents were actually carried, so only the re-pointing of tags is applied on this completion
    (`landed_move_tag_changes`). The files under an item that were skipped or failed stay on the sending side, and so do their tags: the
    job carries those rows in `TransferUndoInfo::unarrived`, and `history_applied_tag_changes` leaves their changes out of what it
    applies, for merged and carried items alike (#3403). A first copy or move leaves out the same keys when it builds the changes
    (`arrived_item_changes`). The rows are boundary paths and are matched against the keys by `tag_follow::UnarrivedRows`; the job notes, for each component of a row's path, whether the folder holding it tells names apart by case (`UnarrivedItem::exact_components`, #3386), and there that component — the name or a parent folder such as `Box` against `box` — is matched as spelled.
  - **Two items whose names differ only in case keep their own tags** (#3401). A tag key is matched with an item as spelled first, and with case
    folded only when nothing matches as spelled (`tag_follow::partition_under`, `landing_tops`, `descendant_flat_landings`). That alone is not enough
    when the other item is untagged or was not carried, so a landing under another name is looked up only among the item's own changes
    (`MoveLanding::change_range`, from `tag_spans`), and when an expanded folder's changes are sorted by child, or the new IDs of the descendants are looked up, case is
    folded only where the **sending** folder does not tell names apart by case. The job notes the folders that do
    (`TransferUndoInfo::exact_sent_dirs`) before a move removes them, because a child that was not carried leaves no row after a
    cancellation, nor when it was already gone. The rule of the arriving folder does not count: out of a folder that ignores case, `A.txt` is the
    recorded `a.txt` under a new spelling, so it keeps the change, which is pointed at the name that arrived.
    The folders on the way get the names that the existing ones really have, which the job looks up (`TransferUndoInfo::arrived_names`): a tag is
    looked up by the exact key.
  - A redo in unattended mode descends into the colliding folder and carries the children. The left side of the results is under the sending side and the sending side itself does not
    appear, so the record is expanded to the children that were carried (expansion is only for local-to-local). The notes of the access rights of the expanded children are copied from the
    `acl_snapshots` of the results (if they were not copied, the permissions of the children would not come back on the next move back).
  - The per-item accompanying information (the forward placements `placements`, the move-back placements `undo_placements`, `acl_snapshots`, `verify`, and
    tags) also moves together with the items. **When the source remained (`move_source_retained`) it is not split**—whichever side it is put on,
    the next operation collides with the remaining real item.
  - If the user created an item of the same name at the move-back destination or destination, a landing for which [Keep both] was chosen in the OS confirmation becomes `a (2).txt`.
    If the record stayed with the old path, the next operation would move **the user's `a.txt`**, so before restacking,
    `rebuild_move_landings` corrects the arrived side of `items`, the names of the placements and the keys of the access rights notes to the actual landing in the results,
    and also directs the re-pointing of tags to the landing (`tag_follow::retarget_move_landings`. #2496 / #2499). A difference in case only
    (the record has the spelling the user opened, and the shell returns the spelling of the real item) is regarded as the same landing and left alone (#2507). The alternate-name landing of
    the redo of a copy is `rebuild_copy_landings` (#2514).
- **When the move-back transfer of an Undo recreates on another FS, tags are directed to the new landing** (#2508 / #2531). The Undo of an item that was moved from Google Drive to
  local has the move-back transfer recreate it on the cloud, so the ID changes (the landing in the results is a new bare
  ID). Both the re-pointing that is applied (`follow_tags`) and the re-pointing that is restacked (`apply_completion`) are directed to the key with the new ID
  —if it went back to the old ID's key as recorded, the restored real item would get no tag and the old key would be debris (#2508). For a folder,
  the descendants are also recreated and the children's IDs change too, but the re-pointing of the children is not under the top, so the keys with the new IDs are added from the landing of the descendants noted by the job
  (`TransferUndoInfo::descendant_items`) (#2531.
  `tag_follow::descendant_flat_landings`). These two places go through the same `history_tag_changes`.
- **The Undo / Redo of a bulk attribute/timestamp change (`SetAttributes` / `UpdateTimestamps`) is also split into
  "the part that is done" and "the rest" on a partial failure** (`split_bulk_change`. #2675). The job skips the failed items and continues
  (#2668 / #2672), and puts the paths that could be applied into the results' `(p, p)` regardless of success or failure. The "done" judgment is whether the item's `path` is on the left of the results
  (regardless of direction; it comes back as the path that was handed in). 0 items return to the original stack, and all items are treated as
  success. If the whole were returned to the original, for example the items redone by a partial success of Redo would be in none of the records, and the
  next `Z` would undo the operation one before the bulk change.
- **The Undo of a rename is submitted as "return to the name that really existed before the rename"** (#2366). `submit_reverse` uses `RenameIntent::RestoreName` for both single and
  batch, and `submit_forward` (Redo) and the forward rename call `WritableFileSystem::rename_batch` with
  `RenameIntent::NewName`.
  - The local `rename_batch` validates only the syntax of the name for `RestoreName`
    (`validate_existing_path_component`), and if the destination name is one the shell cannot point at (a trailing period / space, or
    a bare reserved name), it restores with `rename_without_shell`. Previously `validate_new_file_name` rejected the destination `dot.` every time, so the Undo of a rename that fixed an abnormal name always failed, and the record sat at the top of the history
    (it was impossible to go back to older operations).
  - Dropping the validation is not enough. The target of the restore (`dot._x`) is an ordinary name so it is routed to the shell path, and
    the shell can drop the trailing period and turn it into the neighboring `dot`. So the route judgment looks at both the target path and the new name.
    `rename_without_shell` does not overwrite, so it becomes `AlreadyExists` if the destination already exists.
  - The validation of a forward rename is not loosened. A rename that **creates** an abnormal name is still rejected.
  - `rename_without_shell` does not elevate. If after the rename the location came to require administrator permission,
    Undo fails with access denied (`WriteAccessDenied`) every time (#2377. Measured:
    `elevation_probe::probe_restore_abnormal_name_after_acl_change`). The forward and the restore are renames to the same parent and the permission conditions are symmetric,
    so in a protected location the forward is rejected first and no record is stacked. It is reached
    only when permissions changed after the forward. In that case **the record is not discarded but returned to the original stack** (the
    general rule for failures). Permissions are the state of the environment, and once they are back the same `Z` can restore it, but discarding it would leave no means of restoring.
    While it stays at the top, operations older than it cannot be reached, but this is the same treatment as an irreversible record not being jumped over by older operations.
    Only `TargetMissing`, where the target is certainly absent, is discarded.

### Parallel Execution and the Definition of "Immediately Before" (#1475)

The history, as before, stacks records in **the order the completion notifications are received**. Even if parallel execution (`[file_operations]
parallel_transfers`) is chosen, this rule does not change.

The reason—two jobs whose completion order is swapped relative to the submission order are limited to combinations that the scheduler (`job_manager::scheduler`) allowed to
run side by side. Running side by side is allowed only when the resource keys do not intersect, so **those two are
independent of each other**. Two jobs whose keys intersect are serialized in submission order (no overtaking), so for them the
completion order = submission order stays unchanged. Therefore the completion order of two non-independent jobs is never swapped, and
for two jobs that can be swapped, whichever is stacked first has no effect on reversibility (that Undoing one does not break the premise of the other).
There is no need to separate the history by key.

**An accompanying note**: `redo_stack.clear()` runs on "the completion of a new forward operation". An Undo job itself is not
a forward operation and is out of scope, but when a forward operation unrelated to the Undo runs side by side, the combination of "redo remains / is cleared" can
differ from the submission order depending on which completes first (they are independent operations for the same reason, so no data is corrupted).

## The Undo History and Arbitrary-selection Undo (#1463)

The Edit menu "Undo History..." (the command `undo-history`, no default key) lines up `undo_stack` from newest to oldest by
"Time / Operation / Target / Location / Status", and undoes **only the selected entries** (multiple selection allowed). Whereas `Z` returns only the immediately preceding
operation, this can return an entry in the middle while leaving the newer entries.

### Identity and Order of Entries (`EntryMeta`)

`HistoryEntry.meta` has `id` (monotonically increasing) and `recorded_at` (the time it was stacked). Values are assigned only by
`UndoState::push_undo`, which stacks **new** entries onto `undo_stack` (completion of a forward operation, completion of a redo),
and `undo_stack` is always in ascending `id` order. An entry whose undo failed and the rest of a partial failure are put back, keeping the original `id`, to the position in `id` order
with `reinsert_undo`.

If they were restacked at the top as before, an entry pulled out of the middle would come on top of newer entries when it fails, the next `Z` would
undo it first, and the dependency judgment would also be read in the opposite direction. An entry pulled from the top with `Z` was at the top to begin with, so it returns to the top as before
—but if another forward operation was stacked during the undo, it returns below that (so that operation order, not completion order, is kept).

### Dependency Judgment (`undo_controller/selective.rs`)

Entry i can be undone alone only when none of the entries newer than i that are **not selected** has a changed path that overlaps with i's
(`undo_blockers` / `plan_selective_undo`).

- **A changed path** is `OperationRecord::mutated_paths`. It covers items that were created, deleted, renamed, or had attributes or timestamps
  changed, and does not include paths that were only read, such as a copy source, a duplication source or a link target (the Undo of a copy only deletes the destination,
  and it does not matter if the source was changed later). The paths inside the Recycle Bin of a deletion are not included either.
- **Overlap** means the same path or an ancestor/descendant. Differences in case and in `/` vs `\` are folded (leaning toward folding and blocking extra
  rather than distinguishing and missing).
- **Entries that changed a non-local FS are regarded as overlapping regardless of path** (PR#2699 review).
  Parent-child can be told by path prefix only for local; with flat-ID paths such as Google Drive / Box, a
  child does not appear under its parent (after moving a local folder to Google Drive and creating a file inside, undoing only
  the move takes the created file back along with it). An FS has no means to answer parent-child, so FSs that express the hierarchy with paths, such as SFTP, are also
  leaned toward blocking together (`OperationRecord::touches_non_local`).
- **An `Opaque` blocks all older entries because what it changed is unknown.** An `Opaque` itself cannot be undone,
  so selecting it together does not resolve it (an extension, to the case that cannot be judged, of #541's "do not jump over a record that cannot be undone").
- If the blocker is also selected, it can be undone. In that case they are returned in order from the newest entry.

The "Location" column shows the FS-boundary form of the path that the record holds as it is. For SFTP / FTP / WebDAV / S3 it is a path on the server
that does not include the host (`/home/...`), so operations to different connection destinations cannot be told apart by this column alone
(an existing constraint that the record has no location for display).

The "Status" column of the list and the summary row judge by the same rule on the row (`selection_verdict` of
`components/undo_history.rs`). It is for display, and whether to undo is decided by the judgment at confirmation time below.

### Execution (`start_selective_undo` / `continue_selective_undo`)

The dialog returns only the `id`s of the selected entries and does not touch the history. After it closes, `start_selective_undo`
re-judges **against the current history**—even if the history moved because of a completion notification that arrived while the modal was up, it does not
undo entries different from what was seen. If an entry has disappeared, an overlap has arisen, or an undo / redo is running, it does nothing and
notifies with `toast-undo-selective-changed`.

Entries are submitted one at a time (the same as the serialization of #561). Each entry is checked with `targets_present` and then fed to the existing
`submit_reverse`, so there is no newly written route for the reverse operation of the undo. The continuation is
submitted by `continue_selective_undo` from the end of completion handling (the end of `handle_file_op_complete`, after closing the progress dialog).

- It proceeds to the next only when the entry being submitted has moved to `redo_stack` as a whole. If it returned to its original position (failure) or the rest came back
  (partial failure), it stops.
- Before submitting the next entry, the remainder is re-judged together, and if another operation that completed meanwhile overlaps, it stops.
- An entry whose target is absent is removed from the history as with `Z`, `toast-undo-target-missing` is shown, and it stops.
- When stopped, "M of N" is announced with `toast-undo-selective-stopped` (if none was returned,
  the count is not shown; the failure itself is conveyed by the job's error notification). When all is done, `toast-undo-selective-done`.

The entries that were undone are stacked on `redo_stack`, so `Y` redoes from the last entry that was undone. A redone entry is stacked at the top of `undo_stack` with
a new `id` (treated as an operation re-applied at that point).

The history is within the session only and is separate from the persistent operation log (#1449) (the UI is also separate).

## Key Bindings and UI Integration

- **Keys**: `Ctrl+Z` (undo) / `Ctrl+Y` (redo) (#2587. The successor to the bare `Z` / `Y` binding that #2586 removed).
  They can also be run from the Edit menu and the command palette (`undo` / `redo`).
- **Menu**: "Undo" / "Redo" of the Edit menu (the mnemonics `Z` / `Y` are menu mnemonics, not keys. `IDM_EDIT_UNDO` /
  `IDM_EDIT_REDO`). `command_handler/file_ops.rs` calls the same `perform_undo`/`perform_redo`.
- **Progress label**: the reverse-operation and re-application jobs show `progress-operation-undo` ("Undoing...") /
  `progress-operation-redo` ("Redoing...").
- **Toast notifications**: tell the user about the end of the history, irreversibility and an absent target.
  - `toast-undo-nothing` / `toast-redo-nothing` (there is no more operation to undo/redo)
  - `toast-undo-not-reversible` / `toast-redo-not-reversible` (the last operation cannot be undone)
  - `toast-undo-target-missing` / `toast-redo-target-missing` (the target was not found and the operation was removed from the history)

Every user-visible string goes through Fluent i18n (`assets/i18n/*/nextfiler.ftl`).
