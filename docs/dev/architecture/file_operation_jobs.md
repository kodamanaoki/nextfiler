# File operation jobs and JobManager

File operations (create, rename, delete, copy, move, duplicate, compress, extract, split, join,
timestamp update, and so on) are each materialized as an independent **job object**, and the
backend **`JobManager`** issues a `JobId` for it, runs it and tracks its state. The design takes
after Dolphin's KIO (the structure in which `KIO::copy(...)` creates a `CopyJob` and hands it to
the backend).

Related Issues: #444 / #445 / #446 / #455 / #456 / #457 (parent Epic #443)

## Layer structure

```text
Application  JobManager (job_manager.rs)
               ├── JobId numbering / submit() (dispatches by lane)
               ├── Exclusive lane: Dispatcher (the only way in is the channel's Sender<Submission>. The queue is the Dispatcher's own
               │     single queue: VecDeque<Pending>, and reservations of resource keys decide what runs side by side. Serial by default)
               ├── Concurrent lane: one spawn per job (unlimited, parallel execution)
               ├── cancellation_tokens: CancellationTokenStore (JobId → Arc<AtomicBool>. Shared with the Dispatcher)
               └── registry: JobRegistry (JobId → JobEntry: state / lane / op_type / submission time. Shared with the Dispatcher)
                        └── list_jobs() -> Vec<JobDescriptor> (lists unfinished jobs in submission order)
                        │ holds / executes
             FileJob (trait, job_manager/jobs.rs)
               ├── lane() -> JobLane { Exclusive | Concurrent }
               ├── resource_keys() -> Vec<ResourceKey> (default All. Copy/Move/Duplicate/Compress/Extract declare them)
               │   (the list below counts the `impl FileJob for` implementations. The authority for completeness is each `impl` and the `file_op::*` declarations)
               ├── [Exclusive] CreateDirJob / CreateDirsJob / CreateFileJob / CreateFromTemplateJob / CreateFilesFromTemplateJob
               ├── [Exclusive] CreateShortcutsJob / CreateLinksJob / UndoLinksJob
               ├── [Exclusive] RenameJob / BatchRenameJob / ChangeAttributesJob / UnblockJob
               ├── [Exclusive] DeleteJob / RestoreItemsJob / RestoreAllItemsJob
               ├── [Exclusive] CopyJob / MoveJob / DuplicateJob
               ├── [Exclusive] CompressJob / ExtractJob / SplitFileJob / JoinFilesJob
               ├── [Exclusive] UpdateTimestampsJob / CreateChecksumJob / ConvertTextJob
               ├── [Exclusive] SyncApplyJob
               ├── [Concurrent] ListDirectoryJob / TreeExpansionJob
               ├── [Concurrent] RoleResolveJob / MetadataScanJob / SortJob / PreviewJob / InfoMetadataJob / InfoLinksJob
               ├── [Concurrent] ShortcutResolveJob / DuplicateNameResolveJob
               ├── [Concurrent] ApplyViewPropsJob / SyncScanJob / FileHashJob / FolderSizeJob
               ├── [Concurrent] DuplicateScanJob / VerifyChecksumJob / ContentCompareJob / AnalyzeTextJob
               └── [Concurrent] FilteredDeleteScanJob / ExportListJob / CopyDirTreeJob / DiffFetchJob / EditWriteBackJob
```

## Execution lanes (#445)

A job goes to one of two lanes according to the `JobLane` that `FileJob::lane()` returns.

| Lane | How it runs | Used for |
| --- | --- | --- |
| `Exclusive` (default) | The `Dispatcher` works through a queue in submission order. **By default one job at a time, serially.** When parallelism is chosen (`[file_operations] parallel_transfers`, #1475), only jobs whose `resource_keys` do not intersect run side by side, and jobs that do intersect stay in submission order | File operations in general (copy / move / delete / create / rename / batch rename / attributes / compress / extract / split / join / sync apply, and so on). Because they can take long on cloud storage, all of them run serially by default. |
| `Concurrent` | `thread::spawn` per job (**unlimited, parallel**) | Read-only work (directory listing, tree expansion, role resolution, sort computation, preview generation, shortcut resolution), and scans that mainly read and should not block other file operations (applying view properties to a subtree, the folder-sync scan). As exceptions, some jobs write yet still run Concurrent (the remote-edit write-back `EditWriteBackJob`, the list export `ExportListJob`). |

The jobs that return `Concurrent` are as follows (23 kinds as of 2026-12. Update this table too when the count changes).

| Job | `op_type` | Introduced |
| --- | --- | --- |
| `ListDirectoryJob` | `LIST_DIR` | #451 |
| `TreeExpansionJob` | `TREE_EXPAND` | #452 (the target is an `ExpansionTarget` (6 kinds). Shared by tree expansion, the breadcrumb chevron flyout #825, finding the neighboring folder for the preview #1408, path completion #1377 / #2317, and the cascading destination menu #1359) |
| `RoleResolveJob` | `ROLE_RESOLVE` | #477 |
| `ApplyViewPropsJob` | `APPLY_VIEW_PROPS` | #485 |
| `SortJob` | `SORT` | #540 |
| `PreviewJob` | `PREVIEW` | #795 |
| `SyncScanJob` | `SYNC_SCAN` | #940 |
| `ShortcutResolveJob` | `RESOLVE_SHORTCUT` | #1054 |
| `DuplicateNameResolveJob` | `RESOLVE_DUPLICATE_NAME` | #1087 |
| `FileHashJob` | `HASH_FILES` | #643 / #1240 |
| `FolderSizeJob` | `FOLDER_SIZE` | #39 |
| `DuplicateScanJob` | `FIND_DUPLICATES` | #879 |
| `VerifyChecksumJob` | `VERIFY_CHECKSUMS` | #1391 |
| `MetadataScanJob` | `METADATA_SCAN` | #1385 (a full scan for metadata columns and conditions) |
| `InfoMetadataJob` | `INFO_METADATA` | #1507 (the details tab) |
| `InfoLinksJob` | `INFO_LINKS` | #3373 / #3374 (the link target, the other names of a hard link and the named streams for the details tab; separate from `InfoMetadataJob` because reading the metadata follows the link) |
| `FilteredDeleteScanJob` | `COLLECT_FILTERED_DELETE` | #2240 (the scan before the confirmation of a conditional delete) |
| `ExportListJob` | `EXPORT_LIST` | #1366 (CSV/TSV export of the list) |
| `CopyDirTreeJob` | `COPY_DIR_TREE` | #1365 (copying the folder structure) |
| `ContentCompareJob` | `COMPARE_CONTENT` | #1349 (content comparison for the folder-comparison marks) |
| `DiffFetchJob` | `FETCH_FOR_DIFF` / `FETCH_FOR_EDIT` | #1382 / #1458 (fetches a remote file into a temporary file. The `op_type` changes with the purpose of the fetch) |
| `EditWriteBackJob` | `EDIT_WRITE_BACK` | #1458 (the write-back of a remote edit) |
| `AnalyzeTextJob` | `ANALYZE_TEXT` | #1369 (detecting the character encoding and line ending) |

**Whether the progress dialog appears is decided by `op_type`, not by the lane.** The authority for
which way a job is handled is `file_op::CompletionRoute`, which `define_file_ops!` declares from the
same input as the `op_type` constants, and `FileOperationController::handle_file_op_complete` looks
only at `completion_route(op_type)` (the receiving side holds no list, so a new job cannot be left
off it by mistake).

| `CompletionRoute` | Handling | Applicable `op_type` |
| --- | --- | --- |
| `Dedicated` | Excluded from the generic completion route (progress dialog, processing count, re-listing of all panes); the result data is carried by a dedicated `AppMessage` variant | `LIST_DIR` / `TREE_EXPAND` / `ROLE_RESOLVE` / `METADATA_SCAN` / `SORT` / `PREVIEW` / `INFO_METADATA` / `INFO_LINKS` / `RESOLVE_SHORTCUT` / `RESOLVE_DUPLICATE_NAME` / `FOLDER_SIZE` |
| `Generic` | Put on the generic completion route | Everything else (write operations in general + `APPLY_VIEW_PROPS` / `SYNC_SCAN` / `EDIT_WRITE_BACK`) |
| `GenericNoRefresh` | Put on the generic completion route, but **skips only the re-listing (`refresh_ui_after_op`)**. The progress dialog, the processing count and the error notification are the same as for `Generic` | `HASH_FILES` / `FIND_DUPLICATES` / `VERIFY_CHECKSUMS` / `COLLECT_FILTERED_DELETE` / `EXPORT_LIST` / `COPY_DIR_TREE` / `COMPARE_CONTENT` / `FETCH_FOR_DIFF` / `FETCH_FOR_EDIT` / `ANALYZE_TEXT` |

There are two reasons for `Dedicated`. Re-listing on completion would resubmit the read jobs and loop
forever (#477: a missing `ROLE_RESOLVE` caused flicker), and even without a loop, a background sort
would trigger a re-listing of all panes on every completion, and that re-listing would cancel out
the point of #540, which took the heavy sort off the UI thread (#1098). The `Generic` side assumes
the processing count was incremented by 1 at submission; if a job completes without that increment,
only the decrement runs and "N items processing" is undercounted (that is exactly what `SORT` did
in #1098).

Even in the Concurrent lane, `APPLY_VIEW_PROPS` / `SYNC_SCAN` / `HASH_FILES` / `FIND_DUPLICATES` are
put on the generic side on purpose, so that they appear in the progress dialog and can be interrupted
with its cancel button. `APPLY_VIEW_PROPS` / `SYNC_SCAN` do not know the total until the scan
finishes, so they use `total_items = 1` with a display that has no count bar, and show the number of
items scanned in the item-name field. `HASH_FILES` (#643) can also use the count bar because its
targets are fixed at submission, and since it can sum the sizes of all targets first, it announces
itself as `ByteProgressScope::Job` and can even show the transfer rate and the remaining time (#904).

In addition to computing hashes, `HASH_FILES` verifies digital signatures (Authenticode) (#1240).
**`WinVerifyTrust` goes out to the network for revocation checking (CRL / OCSP), so it must not be
called from the UI thread** (#1198 / #1206 / #1214). That is why it sits on this job, and only when
the target is local does the caller (`FileVerifyController`) pass a `SignatureVerifier`. The job
must not decide from the look of a path whether it is local (an item inside an archive also looks
like an absolute path). `WinVerifyTrust` itself cannot be interrupted, so cancellation is judged
per file.

The hash (`open_read`) and the signature (`WinVerifyTrust` reopens from the path) **open the file
separately**, so if it is swapped in between, results for different entities line up in one row. The
job compares `SignatureVerifier::identity` (volume serial number, 128-bit file ID, size, modification
time, change time) before and after the read, and when it differs returns that entry as a failure
(keeping only one side would make the kept side look verified). **Size and modification time alone
are not enough** (swap in a file of the same length and write the time back, and they match). When
the marker could not be obtained, one cannot say "unchanged" either, so it is returned as a failure
in the same way, with the reasons kept apart.

`FOLDER_SIZE` (#39) is `Dedicated` even though it is the same kind of read-only scan. The reason is
that it **does not show the progress dialog**, which avoids a dialog opening and closing every time
the operation is pressed casually on demand (even with `GenericNoRefresh`, the dialog opens once
progress arrives). The total is unknown until the scan finishes, so the count bar cannot be used
either, and there is nothing to gain from putting it on the generic side. Instead, intermediate
progress and the result flow to the status bar through `AppMessage::FolderSizeUpdate`, and
interruption is triggered by the UI side's `request_cancel` (navigating away, requesting again). The
notification carries a `FolderSizePhase` and **tells an interruption apart from a completion**—
treating them alike would leave the partial total on the display looking like the final value.

`FIND_DUPLICATES` (#879) **uses both within the same job**. While enumerating there is no
denominator, so it says "calculating" with `ByteProgressScope::Calculating` (#1234), and once the scan
finishes and the candidates are fixed it switches to `Job` and shows the count bar and the remaining
time. The speed estimate accumulates no samples during `Calculating`, so the jump in the initial
speed that would come from adding "everything that progressed so far" at once when the denominator
becomes known does not occur.

`HASH_FILES` / `FIND_DUPLICATES` (and the other `GenericNoRefresh` jobs in the table, for the same
reason) are `GenericNoRefresh` because they **only read and change nothing** (they only create
temporary files or new output files; the displayed entities do not change). When the user goes on
to delete from the result dialog of `FIND_DUPLICATES`, a separate `DELETE_ITEMS` is submitted (that
one is of course `Generic` and re-lists). Re-listing on completion would yield not a single piece of
new information, yet it would shake the selection state of both panes and hit unnecessary list APIs
on cloud file systems. `APPLY_VIEW_PROPS` actually rewrites the view properties, so it needs the
re-listing. `SYNC_SCAN` also changes nothing by scanning itself, but it concerns the freshness of the
listing that the following `SYNC_APPLY` presupposes, so it stays `Generic` for now (switching it is
to be considered separately).

The UI that shows waiting jobs as a list (#1354) and the proposal to split this lane per destination
device so that unrelated operations run in parallel (#1475) were examined, and the conclusions are in
[job_queue_visibility.md](job_queue_visibility.md).

### Resource keys and parallelization (#1475)

The `Exclusive` lane consists of one queue in submission order held by the `Dispatcher`
(`job_manager.rs`) and the set of keys held by the running jobs. While the setting
`[file_operations] parallel_transfers` (default `false`) is off, submitted jobs are not resolved and
are uniformly given `ResourceKey::All`, which is no different from the FIFO serial execution in place
since #445. When it is on, only jobs whose `FileJob::resource_keys()`, declared by each job, do not
intersect run side by side (the rules are in `job_manager::scheduler`).

**Kinds of keys and the order of resolution** (`ResourceKey`; `domain::file_system`):

| Kind | Target | Resolution |
| --- | --- | --- |
| `Volume` | Local volumes, inside archives | The network check comes first (`is_network_path`). If not a network path, the volume GUID (`GetVolumeNameForVolumeMountPointW`). A drive letter is not used as a substitute. A `subst` drive, however, is not a volume mount point and has no GUID, so it is rewritten to the real path with `QueryDosDeviceW` and then resolved again (`subst_target` in `resource_key.rs`; nesting is followed up to `MAX_SUBST_HOPS`). A path inside an archive becomes the key of **the volume the archive file sits on** (`ArchiveFileSystem::resource_key`; the path argument is not looked at) |
| `Share` | Network shares | If it is a network path, normalize to a UNC path (network drives assigned to a drive letter via `WNetGetUniversalNameW` / `WNetGetConnectionW`) and then take `\\server\share` |
| `Instance` | Cloud / connection file systems (the default of `FileSystem::resource_key` is `None`) | The address of the base file system instance (= the account) with the delegating wrappers stripped (`resource_key_of`; taken the same way as `is_same_filesystem`) |
| `All` | The default for a file system whose resolution failed or that declares nothing | Conflicts with every other key (including `All` itself). Errs on the safe side (= always serialized) |

**Comparison rules**: `Volume` / `Share` are compared case-insensitively
(`infrastructure::path_identity::same_wide`; `\\SERVER\Share` and `\\server\share` are the same
share). `ResourceKey` has no comparator (`PartialEq` / `Hash`) and is not used as a `HashMap` key—
the keys held at any moment number only as many as the concurrently running jobs, so they are kept in
a `Vec` and compared linearly.

**Reservation rule (no overtaking)**: a job may start only when it intersects neither the held keys
nor the keys of the jobs waiting ahead of it (`scheduler::runnable`). The keys of a job that cannot
start yet are also shown to later jobs as reserved—otherwise an unrelated small job could keep
overtaking at the side of a large transfer that waits for a congested key. Example: while A
(`C:`→`D:`) is running, if B (`D:`→`E:`), C (`E:`→`F:`) and X (`X:`→`Y:`) are submitted, B waits until
`D:` is free, and C cannot overtake the `E:` that B reserved and waits (A and C do not intersect, so
they could run at the same time, but C is forbidden to overtake B). X intersects with nobody, so it
runs at once.

**What declares keys is the five transfer types** (`CopyJob` / `MoveJob` / `DuplicateJob` /
`CompressJob` / `ExtractJob`; the `transfer_keys` helper builds them from the `(FS, path)` of each
item and the `(FS, path)` of the destination), and everything else (rename, delete, create, applying
a sync, restoring from the Recycle Bin, and so on) keeps the default of `FileJob::resource_keys`
(`vec![ResourceKey::All]`)—only operations whose touched places are all known at submission are
covered.

**The keys are resolved on the dispatcher thread** (not on the UI thread that calls `submit()`),
because turning a network drive assigned to a drive letter into a UNC path with `WNetGetUniversalNameW` can involve real
I/O. For users who leave parallelism off, neither this Win32 call nor the running of threads side by
side is added at all—on receiving a `Submit` it only pushes `ResourceKey::All` immediately. **Items
are resolved one at a time** (`transfer_keys`)—even siblings with the same parent can resolve to
different volumes if they are mounted folders / junctions, so nothing is inferred from the parent.
Reuse happens only when a share (`Share`) was looked up with the same drive letter (one letter = one
share, so it is not an inference). A job that fell to `All` in even one place holds only `All` (the
safe default is not erased by the folding).

The exclusion of job-originated modals (overwrite confirmation, archive password) was based, before
the change of #1475, on there being a single lane; now that lanes can run side by side, it has moved to the gate
(`modal_gate`) of `Win32JobUiDelegate` (see "UI delegation interface" below).

## The FileJob trait

Each operation is represented as a struct that implements `FileJob`.

```rust
pub trait FileJob: Send {
    fn op_type(&self) -> usize;                              // file_op::* (the kind carried in the completion notification)
    fn execute(&self, ctx: &JobContext) -> Result<(), AppError>;
    fn lane(&self) -> JobLane { JobLane::Exclusive }         // execution lane (default Exclusive)
    fn resource_keys(&self) -> Vec<ResourceKey> { vec![ResourceKey::All] } // parallelization keys (default All. #1475)
}

pub struct JobContext<'a> {
    pub job_id: JobId,                                       // to carry the job's own JobId in the result notification
    pub progress: &'a (dyn Fn(ProgressInfo) + Send + Sync),  // progress callback
    pub cancellation_token: &'a AtomicBool,                  // cancellation token
    pub ui: &'a dyn JobUiDelegate,                           // UI delegate for overwrite conflicts and the like (#446)
    pub archive_password: Option<&'a ArchivePassword>,       // custody of the key of an encrypted archive (#1397 / #2187. None is a route that does not ask for a key)
    pub transfer_undo: RefCell<Option<TransferUndoInfo>>,    // slot where copy/move write back the actual destination (#560)
    pub transfer_report: RefCell<Option<TransferReport>>,    // slot recording the items that were not carried (#1904)
}
```

`execute()` calls the corresponding `FileSystem` capability traits (`WritableFileSystem` /
`CompressibleFileSystem`). `CopyJob` / `MoveJob` **hold the native-transfer / streaming branching
inside themselves** and handle it transparently.

### Per-item FS and grouping (#457 / #1644 / #1757)

`CopyJob` / `MoveJob` / `DeleteJob` take an input `items: Vec<TransferSource>`, **each item carrying
its own source FS** (`{ path (FS-boundary form), name (display name), fs (source FS) }`). Keeping one
user operation = one job, this handles a single item, several items, and even **a selection that
spans several FSs** in a uniform way.

A multi-FS selection is produced by the cross-cutting aggregated lists (`pinned://` / `tag://{id}`),
and the UI-side resolution is confined to `FileOperationController::selection_transfer_sources`
(#1644; for details see the [Drag & drop section of listview.md](../specs/ui/listview.md#drag--drop)).
Callers where all items are on the same FS (a normal list, the tree, `CF_HDROP`) build it with
`TransferSource::all_from`—**there is one entry point**, and no separate API for a single FS is kept.

`execute()` groups the items by the **instance identity** of the source FS (`is_same_filesystem` =
`Arc::ptr_eq`). A transfer is split by `(source FS, relative hierarchy of the destination)`
(`group_transfer_items`; the relative hierarchy is the hierarchy-reproducing copy, #1645), and **a
delete is split by the source FS alone** (`group_by_src_fs`)—a delete has no destination and
therefore no "subfolder to cut under the destination", so dividing by `rel_dir` would split items of
the same FS into several groups for no meaningful reason.

Centralized copy / centralized move (#1479) **do not split the groups**—they fold the location into
the head of the name rather than into a subfolder, so the destination stays one. The folded name is
carried per item by `TransferSource::dest_name`, and the group splits into three lines
`(paths, display names, destination names)` and passes them as `dest_names` of `copy_items` /
`move_items`. **The place where it is split is the single `TransferGroup::split`** (building the
three lines separately would silently shift the alignment when only one of them is narrowed). If an
element of `dest_names` is `None`, the item is placed under the source's name = the same as the
conventional transfer, and passing `None` for the whole column means the same.

When what is marked in a centralized copy / centralized move is a **folder**, `execute()` descends
through all levels beneath it **before the grouping** and expands it into one item per file (#1984;
`job_manager::flatten_descend`). The instruction is carried per item by `TransferSource::descend`
(`Descend::Flatten { separator }` / `Descend::Lift`), and the only place that sets it is
`apply_placement`—it goes only on directory items.

"Lift the contents of the folder" (#1439) is expanded through the same entry point
(`expand_descended` → `expand_lifted` for `Descend::Lift`). It differs from `Descend::Flatten` in
three ways—it **descends one level only** (not all levels beneath), it **does not fold the name**
(no `dest_name` is set), and a **subfolder goes as one item with its whole hierarchy** (`Flatten`
expands into files but does not make the subfolder itself an item). The container is carried back
only as an `OpenedSource` of depth 0—direct children are not expanded, so no `OpenedSource` deeper
than this is pushed. A child with the same name as the container (names are compared with the source
FS's `name_equivalence`), and an item whose entity is no longer a folder, are both not carried and
land in `unfinished`.

**The descent cannot be written inside `copy_one_item`**, and that is the reason for its position. A
native transfer between local locations (`copy_items_partial` = `IFileOperation`) goes to the shell
with the items still top-level, so the decision to scatter the contents without making a container
does not reach inside it. Conversely, if it is expanded at the entrance, all items after that are
**files**, and the folded name rides as it is on the `dest_name` that #1479 passed through both
routes—without changing a single line in either native or streaming.

Five things are settled about the descent.

- **The origin is the parent of the marked folder** (= the origin of the list). The folder's own
  name remains at the head of the folded name, so marking `img/a/x.png` and `doc/a/x.png` at the
  same time does not collide at the destination.
- **The subfolder itself does not become an item.** What is collected is files, so an empty folder
  does not appear at the destination. Reparse points below the origin are not descended into (#1516).
- **A source folder that has become empty is removed by a move** (#2029). `delete_items` is not
  usable because it removes even a non-empty folder. The primitive is
  `WritableFileSystem::remove_empty_dir`—a deletion that **always fails if the folder is not
  empty**, and the form that first enumerates to check "is it empty?" and then calls a recursive
  delete is forbidden (a race enters between the check and the delete, and the folder is removed
  even if a child the enumeration did not return, a child skipped by policy, or a child that could
  not be carried remains). It lifts, into the FS-independent layer, the same convention by which the
  local shell route relied on `std::fs::remove_dir` in `remove_emptied_sources` (PR#1909). **An FS
  that does not have it does nothing in the default implementation** (being unable to remove is not
  a loss. Which FSs have it: `filesystem_requirements.md` §3.4). The expansion (`expand_descended`)
  carries back the folders it opened as `OpenedSource` (origin = depth 0), and `MoveJob` tries them
  in **deepest-first order** after it finishes carrying—trying the parent first would always fail
  because child folders still remain. The depth is not counted with `path.components()` because an
  FS with flat ids has only one segment. A non-empty folder fails the primitive and so remains, and
  that is not made a warning. **What is not a target**: a folder whose enumeration failed (there may
  be a child that was not returned) and an origin that is a reparse point (`remove_dir` removes a
  junction even when its link target is not empty). A copy does not call it because it is right for
  the source to remain, and an interrupted move does not call it either (the user stopped it, so a
  round trip to the cloud is not added). A failed transfer does call it (so that it does not leave a
  shell emptied only by the children that could be carried).
- **A move that descended is also reversible** (#2030 / #2033). `OperationRecord::Move` holds
  `undo_placements` (destination path → the relative hierarchy of the restore destination and the
  original name), and the restoring transfer of an Undo puts it on `TransferSource::rel_dir` /
  `dest_name`. `ensure_dest_subdir` creates the intermediate folders, so not a single line of the
  transfer mechanism was changed. The decision moved from the submitting side to the recording
  side—the submitting side passes `selection_src_parent` as it is whether or not a descent took
  place, and the recording side (`build_transfer_record` / `build_partial_transfer_record`) builds it
  by looking at `PendingTransfer::descended`.
- **The material is the real name, not the spelling** (#2033). The expansion (`expand_descended`)
  holds, in the course of descending, "the sequence of real-name segments of that branch" and "the
  real name of the file", so it pushes them as a `DescendedPlacement` into
  `TransferUndoInfo::descended_placements` (keyed by source path), and the recording side never
  reads the spelling of the boundary path. #2030 split the result path with `strip_prefix`, but that
  holds only for an FS whose boundary-form segments are decoded real names; flat-id clouds
  (`gdrive://{id}` / `box://{id}`, where parent and child have no containment relation and cannot be
  split) and https:// URL clouds (SharePoint / OneDrive / Dropbox, which can be split but are
  percent-encoded and are not real names) remained irreversible. The latter was especially
  dangerous: a `create_dir` that received `Photo%20Album` as a real name **creates a folder with
  that spelling and returns success**—worse than "cannot be undone". Carrying the real name puts
  both on the same route. **If it still cannot be derived, it is irreversible** (`Opaque`), and the
  decision is in the single place `origin_of`—when items whose location the list carries (there is
  no material to build the relative path from the restore destination) are mixed with spellings that
  cannot be interpreted as a one-level child.
- **A copy pushes the same placement** (#2033). The Undo of a copy merely sends the created
  destination to the Recycle Bin, so it needs no restore destination, but **a Redo needs the forward
  placement**—the key of the placement at submission is the folder before expansion and cannot be
  looked up with the files after expansion, so without it only the Redo would drop the items
  directly under the destination under their original names.

The denominator of the progress is fixed after the expansion, so `total_items` of
`cross_fs_copy_items` becomes the **true number of files** (#904 / #1234). During enumeration,
notifications whose `processed_items` is still 0 are thinned out when emitted—the progress dialog
does not appear until `processed_items > 0`, so only the denominator arrives first. The enumeration
runs on the job thread and checks for interruption on every item (on the cloud the enumeration itself
is slow. #445).

**The denominator while it is on the screen is not necessarily this value.** According to
measurement (the in-app verification of #1984; 100 files, local → local), the upper limit of the
count bar moved as `0 → 64 → 100 → 66 → 6600`.

- `64` is the intermediate notification during enumeration (`PROGRESS_EVERY`), and `100` is the fixed
  value after expansion. Both are values during the time the dialog is **still invisible**.
- `66` / `6600` are values after the transfer has started, because the `progress_sink` of the native
  route (`IFileOperation`) puts the **unit of work** in `total_items` (2 MiB / 32 KiB = 64, and 6600
  for 100 items). This is the existing specification of #904 / #1234 and was not introduced by the
  descent aggregation.
- Furthermore, the per-job 100 ms throttle of `FileOperationWindowsNotifier::notify_progress` can
  discard the `collecting(100)` immediately after `collecting(64)` (this happens in a tree whose
  enumeration finishes in under 100 ms and that has more than 64 items). Being discarded does no harm—
  that value is used only when the dialog is created, and the notification from the transfer side
  overwrites it before the dialog becomes visible.

In other words, **the user sees the fixed denominator only in a transfer that does not pass through
the native route (across FSs)**.

`DeleteJob` calls `delete_items_partial` / `delete_items_permanently_partial` for each group.
**Even on a failure midway, it writes the results up to that point into `transfer_undo` before the
`?`** (the pattern of #1720). Without this, the entities are gone but nothing goes into the history,
and the immediately following `Z` undoes the unrelated previous operation.

**`Result` puts "success" and "results" in the same slot.** `delete_items` has the contract "if `Ok`,
all of the items", so it **cannot express a partial failure within a group**—if one of two items
remains because of a lock, it becomes `Err` and the one item that went into the Recycle Bin
disappears from the return value. That is why it calls the `*_partial` variants, which return the
results in a separate slot (`DeleteOutcome`) (#1764; the same type as `copy_items_partial` / #1720).
The default implementation delegates to `delete_items`, so only an FS that can return a partial
success needs to override it.

The main slots of `TransferUndoInfo` have different roles (the actual struct has about 14 fields,
and the ones listed here are those that bear on the delete decision. The authority for completeness
is the definition of `TransferUndoInfo`).

| Slot | Meaning |
| --- | --- |
| `items` | **The material for restoring** (captured `(original path, path in the Recycle Bin)`) |
| `deleted_paths` | **The identity of what disappeared** (filled even on an FS that holds no material) |
| `deleted_src_fs` | The **source FS** of each item in `deleted_paths` (same order and count. #2073) |
| `changed_any` | **Whether one or more entities moved** (true even for a real change whose identity cannot be named. Restore uses it too) |
| `clean` | **Whether the source FS is one** (a delete does not express missed items with it) |

**Do not measure "did it disappear?" by the count of `items`.** There are two kinds of deletion that
hold no material—a permanent deletion never produces a path in the Recycle Bin in the first place,
and on an FS that does not support capture (the cloud and the like), `delete_items` returns
`Ok(Vec::new())` even when the deletion succeeded. Judged by count, both read as "nothing happened".

**`deleted_src_fs` is the column that tells the entries of `deleted_paths` apart across FSs** (#2073).
A boundary path has no FS, so when the same path (`/home/a.txt`) on different connection targets is
deleted at once from a cross-cutting aggregated list, the path alone cannot say which one
disappeared. The job bundles and deletes per source FS, so it extends the FS of that group by the
same count at the same place as `deleted_paths.extend`. Only the tag follow-up
(`TagFollowPlan::Forget`) reads it, and the history falls a multi-FS delete back to `Opaque`.

**`deleted_paths` and `changed_any` must not be merged either.** `deleted_paths` is the slot that
consumers (narrowing of the history, tag follow-up) read as "this item may be touched", so it must be
**conservative**—listing an item that actually remains would silently erase the tags of a file that
exists. `changed_any` is the slot that exists "so that the history is not jumped over", so it must
be **assertive**—an entity can have been lost merely without being nameable (on S3 only the keys
under a folder were removed / `Advise` did not go through and not a single capture was raised).
`changed_any == true && deleted_paths.is_empty()` is a normal state.

`changed_any` is not given a name specific to deletion because **two operations need the mark**
(#1784). Restoring from the Recycle Bin (`RestoreAllItemsJob`) also puts its results in the same
slot—for it, conversely, the success of `Result` is no proxy for an actual change (it can run on an
empty Recycle Bin, and `undelete` returns `Ok` even on a cancel), so the mark is the only material
for the decision. The decision rule is `UndoController::has_mutation_evidence`.

Missed items are not folded into `clean` because the history is a form that records **only what
actually disappeared** (`build_delete_record`; [undo_redo.md](undo_redo.md), "What is recorded is
only 'what actually disappeared'"). What remains in `clean` is only the number of source FSs, and
with more than one, even if all items were captured they cannot be put in a reversible record—both
the reverse operation and the re-delete are thrown at a single FS (it is doubly guarded together
with `PendingDelete::from_sources` on the submitting side).

### Delete jobs and the Virtual Trash (#1434)

When `virtual_trash: Option<VirtualTrashPolicy>` is `Some`, a `DeleteJob` for a normal delete
(`permanent == false`) splits the items of each group into the following two with `split_virtual`.

1. **The part set aside into the Virtual Trash** — items for which
   `WritableFileSystem::supports_virtual_trash(path)` is true and that are not under the set-aside
   folder (setting aside what is under it would nest it into itself).
2. **The part deleted as before** — everything else. Sending to the shell's Recycle Bin, or the FS's
   permanent deletion.

`trash_into_virtual` (`virtual_trash_jobs.rs`) proceeds with the part to be set aside in this order.

1. **Size measurement** — it measures the total before moving anything, and if it exceeds
   `max_bytes` it returns `AppError::VirtualTrashTooLarge` **without doing anything**. The same when
   it could not measure.
2. **Sweeping the expired** — it permanently deletes only those whose name has the form of a
   container. A failure does not stop the delete (log only).
3. **The container and the manifest** — it creates `<root>\<YYYYMMDD-HHMMSS-xxxxxxxx>\` and writes
   `manifest.toml`.
4. **Reusing the move job** — it passes the per-original-parent number to `MoveJob` as `rel_dir`. The
   handling of partial failure, reconciliation and items whose source remained follows the same
   convention as a move.
5. **Rereading the results** — of the move's results, only "those whose source disappeared" are
   treated as set aside (`TransferUndoInfo::virtual_trashed` / `virtual_trash_fs`), and they are also
   put in `deleted_paths` and `changed_any`. For a **file** whose source could not be removed, the
   duplicate at the set-aside destination is removed (the success or failure of a single deletion;
   the source is intact). A **folder** is not removed—a recursive delete on a connection file system
   removes the children in order, and if it stops midway the top level remains (`retained`), but no
   change beneath it is guaranteed. The duplicate is the only copy of the children that were removed,
   so it is kept together with its container, not put in the record, and only `outcome.partial` (the
   mark of an actual change) is raised. If not a single item could be set aside and there was no
   partial deletion either, the container is removed with it.

The set-aside is handled at the head of the group, and on failure it exits with `?`—as in the
convention of writing the results before exiting. It has no effect on permanent deletion
(`permanent`).

Folder sync (`SyncApplyJob`) also uses the container: `copy_into_virtual` makes the same set-aside
unit by **copying** (`CopyJob`) the right-side versions a mirror is about to overwrite, before any
change, and discards the whole unit on failure (#3088); the overwrite itself stays in place.

#### The manifest, the list, permanent deletion, and restoring from the restore screen (#2714)

- **The original location in the manifest** — each item gets a `location` (the canonical URL that
  `FileSystem::item_location` returns; it can be resolved to the same FS even after a restart;
  implemented by Local / SFTP·FTP / WebDAV / S3) and a `partial` (a folder whose source deletion
  stopped midway; the manifest is rewritten after the set-aside). For an old format without these,
  `restore_target` supplements only a local absolute path, and otherwise there is no restore
  destination (it cannot be restored).
- **The list** — `application::virtual_trash_catalog::list_entries` reads **only the names shaped
  like a set-aside unit** directly under the set-aside root, newest first (things the user placed
  there are not shown). It returns only items whose entity remains, and marks a unit whose manifest
  cannot be read as `unreadable`.
- **Permanent deletion** — `DiscardVirtualTrashJob` (`file_op::DISCARD_VIRTUAL_TRASH`). It **first
  checks all targets for being outside the root or the root itself, and if even one violates it
  deletes nothing**. A set-aside unit that became empty as a result is cleaned up.
- **Restoring from the restore screen** — it submits the existing `RestoreVirtualTrashJob`, **one per
  set-aside unit**. The original FS is looked up from the manifest's location with the navigator of
  the active pane, and a unit that cannot be looked up is not submitted.

**What is set aside is only the operation the user chose as a delete.** The `virtual_trash` of
`DeleteJob` is `None` by default, and the only thing that sets the policy is
`JobManager::request_delete_items_to_virtual_trash`—the callers are the delete from the list and the
tree (the route that passes `virtual_trash = true` to `FileOperationController::submit_delete`,
including the conditional delete) and the redo of a set-aside delete (`Y`).
`request_delete_items` does not set a policy. The following routes that use it do not set aside.

- **Deleting what an Undo generated** (undoing a copy, create, duplicate, bulk create, or
  shortcut)—setting aside would stop the undo itself at the limit (copy 3 GiB to a NAS and press
  `Z`), and even below the limit a duplicate of the generated product would pile up in the
  set-aside folder every time something is undone.
- **Deleting the source of a move to the outside** (`submit_virtual_move_delete`, #597)—the content
  has already been carried to the destination, so setting aside would double the transfer volume and
  the move would end as "copy only" at the limit.

The following routes, which do not pass through `DeleteJob` and call the FS's delete
(`delete_items` / `delete_items_partial`) directly, do not set aside either.

- **Deleting the source of a move** — the content is at the place carried to, so there is no point in
  setting aside a duplicate of the source (the Undo of a move is also done on the destination side).
- **The Undo of a link** — it only removes the link that was made; the content is in another place.
- **Applying a folder sync and splitting a file** — internal cleanup of a job (applying the delete plan
  of a sync, and clearing the products left by a failure midway in a split or join; `file_split.rs`),
  not something the user chose as a delete.

The limit (`max_bytes`) is measured **per group of the source FS**. When several FSs are deleted at
once from a cross-cutting aggregated list, after the earlier group has been set aside only the later
group can stop at the limit (as in the convention of the delete job that writes results per group,
what was set aside before the stop goes into the record).

A transfer (`CopyJob` / `MoveJob`) is dispatched, per group, to one of the following.

- Native transfer: when the group's source FS is the **same instance** as the destination and
  `WritableFileSystem::supports_native_transfer()` (default `true`) holds, the native `copy_items` /
  `move_items` are used in one batch. The native group of `MoveJob` is an atomic move (no copy + delete
  needed). This route does not pass through `cross_fs_copy_items`, so **conflict resolution is the
  FS's responsibility** (see below).
- Streaming: a different FS / a cloud of the same kind under another account / the same FS that does
  not support native transfer falls back to `cross_fs_copy_items` (stream copy + conflict
  resolution). The streaming group of `MoveJob` is realized as "copy → delete only the items whose
  copy succeeded".
  - Because the decision is made by instance identity, a cloud of the same kind under another account
    (for example a personal OneDrive + a work OneDrive) is not mistaken for "the same FS" and no
    server-side copy is attempted between different accounts (#456).
  - **Delegating wrappers are stripped before answering the identity question** (#1763). An FS that
    declares `FileSystem::delegation_base`—`SearchFileSystem` of the search results—passes
    `as_writable` / `as_shell_actionable` / `as_web_openable` straight through to the base FS, so the
    one that actually runs `copy_items` is the base. Answering with the wrapper's own address makes it
    "a different FS" even when the base is exactly the same, and even a local → local transfer went
    through the streaming route. Only the delegation layer is stripped, and the convention above
    applies as it is between bases after stripping (a search based on the Recycle Bin stays
    `ShellFileSystem`, and a search based on a cloud stays that cloud FS).
  - **The entity is created at the destination only after `open_read` has succeeded** (#1878). An FS
    with flat ids (`requires_create_before_write()` true = Box / Google Drive) needs a real id for
    `open_write`, so it creates the write target first with `create_file`; but placing that before
    `open_read` means that **when the source could not be read, only a 0-byte container with the
    right name remains at the destination**—to the user it looks like "copied, but empty", and not
    even the failure is conveyed. Reachability covers every combination in which `open_read` can fail
    (a native format of Google Drive that **does not support export** #1868 / the `web_link` of Box
    #1864 / a lost connection or exceeded quota. The kinds that became exportable in #1874 do not pass
    here but go through `open_export`). `copy_one_item` separates the **decision** of the write target
    (conflict resolution, numbering of an alternative name) from its **materialization** with
    `PlannedWriteTarget`, and places only the materialization after `open_read`. **The form of
    deleting after a failure is not adopted**—the policy is that a transfer does not roll back
    automatically and leaves the partial result (#544 / PR#575), so the approach leans to not creating
    it in the first place.
    - Ending the FS-side delay (#1864) alone does not close it. That surfaced the failure in the
      **return value** of `open_read`, and as long as `create_file` sits in front of it the container
      is made. **The FS contract and the job's order hold only as a pair.**
  - **Some FSs open the destination only after reading the source to the end, when carrying within
    the same instance** (#2796). When `WritableFileSystem::needs_source_closed_before_write()`
    (default `false`) is true and the source and the destination are the same instance
    (`is_same_filesystem`), `copy_one_item` reads the source to the end into a temporary file
    (`spool_source` in `application/source_spool.rs`) right after `open_read`, closes the read, and
    only then proceeds to `create_file` / `open_write`. The size hint is the actual length read. This
    is because WPD accepts only one request at a time to a device and rejects, with `ERROR_BUSY`,
    starting a write or a rename (setting aside for an overwrite) while a download is left open ([the
    WPD specification](../specs/filesystem/wpd.md) §10). Progress is one bar, with the denominator at
    twice the actual length, the first half spent on reading to the end and the second half on
    writing. A transfer to a different instance writes while reading, as before. Split and join
    (`file_split.rs`) use the same decision: a split reads the source, and a join reads all parts, to
    the end into one temporary file before opening the write, and declares the length actually
    written (#2800).
  - **Within the same store, when the conflicting counterpart is the source itself, it becomes Skip
    without asking** (#2796 / #2801). When the source and the destination are the same store
    (`is_same_store`) and the existing `canonicalize_path` of an existing item matches the source,
    `copy_one_item` turns it into Skip before asking about the conflict (ahead of the answers
    [Overwrite] / [Keep both] and the policy of the unattended mode) (it goes on the skip list).
    [Keep both] is stopped as well in order to line the result up with the UI, which discards the whole
    transfer when every item is already in place (a duplicate in place is not the transfer that was
    asked for). An overwrite truncates the source at the moment the destination is opened (CREATE|TRUNCATE
    on SFTP, `STOR` on FTP), and even on an FS that reads to the end (WPD) it merely writes back to
    itself, and the move afterward deletes the same path as the source—the only entity is lost. The
    UI's `is_redundant_transfer` rejects only when all items are in place, so a selection that mixes
    in items of which only some are at the destination, and a transfer that folds what is beneath
    (#1984), slip through. What arrives here is only pairs in the same store that do not use native
    transfer (SFTP / FTP / WPD / a writable archive), and REST-based clouds do the same with their own
    `is_same_item`. Names that differ only in case (an SFTP server that does not distinguish case) are
    not seen as the same by comparing paths and are out of scope.
  - **An alias through a symbolic link is compared after being resolved by the server's `realpath` on
    SFTP** (#2805. It is the server whose realpath resolves links (OpenSSH and the like) that resolves
    the link; what the SFTP v3 specification guarantees is only the normalization of `.`/`..`). With
    `/link` → `/upload`, carrying `/upload/a.txt` to `/link` makes the existing `/link/a.txt` the
    source itself, but the path strings differ. `ConnectionFileSystem::canonicalize_path` resolves both
    sides with the provider's `canonicalize` (`SSH_FXP_REALPATH` for SFTP), so the comparison above
    sees them as the same as it is. When the search results are the source (the source FS is
    `SearchFileSystem`), the normalization is also delegated to the base FS. The round trips are paid
    only for the conflicting items whose raw paths differ, at 2 round trips per item (if the raw paths
    match, it is settled as the same without a round trip. `canonicalize_path` is called after a
    conflict has been found). When it cannot be resolved (the server does not respond / cannot connect),
    the input paths are compared as they are = as before. FTP has no means of resolving, so an alias
    through a link on FTP is missed. The UI's `is_redundant_transfer` cannot make a round trip on the
    UI thread, so it stays a comparison of paths.

### The shared ConflictResolver and per-item result recording (#457)

- The job **creates one `ConflictResolver`** and injects it by `&mut` into each of the native
  `copy_items` / `move_items` and `cross_fs_copy_items` routes. This keeps the "overwrite all / skip
  all" state consistent across all groups and all FSs in the job.
- `cross_fs_copy_items` records and returns a **per-item result** (`ItemOutcome`: `Copied { dest }` /
  `Converted { dest }` / `Landed { dest }` / `CopiedPartial { dest, merged }` / `Skipped` /
  `Failed { wrote, arrived }`).
  This is the basis of history registration and Undo. `wrote` says whether what was created or
  written at the destination before the failure (including an interruption) remains (#2633). If it
  remains, it is copied to `TransferUndoInfo::changed_any` and serves as the material for discarding
  the Redo (it is not put on the items that can be undone). `MoveJob` uses this record to delete from
  the source FS **only the items that were carried without remainder (`Copied` / `Landed`)**, so
  uncopied items are not deleted on a partial failure. `Landed` (merged into an existing folder at the
  destination / a top-level file was overwritten with [Overwrite], #2532) leaves nothing uncarried, so its source is
  deleted, but in the Undo record it is treated as a landing on an existing thing
  (`TransferUndoInfo::overwritten`) and is not made an item that can be undone. `CopiedPartial` (a
  directory under which items skipped by a conflict remain) and `Converted` (an item converted and
  written out, #1874) are excluded from deletion. A `CopiedPartial` is also kept out of the record; it
  goes to `TransferUndoInfo::partly_arrived`, from which the tags of what arrived follow (`merged` says
  whether the folder was there before, #3444). What a `Failed` folder had received before it stopped goes
  there too (`arrived`, #3449). The decision is the single
  `sources_safe_to_delete`. An item whose enumeration of the folder beneath it failed becomes `Failed`
  (fail-fast) and goes on the list, just like a failure to read or write a child file—skipping it
  silently would make it `Copied` with the uncarried children left behind, and the Move would delete
  the source along with them (#2625). An FS-crossing folder sync that passes through the same merge
  point also stops here (it does not skip an unreadable subfolder and run to the end).
  - **Do not fold `Converted` into `CopiedPartial`** (PR#1884 review P2). Folding makes two
    consequences take effect at once, and **in exchange for suppressing the source deletion of a Move,
    the destination drops out of the Undo record**. A converted copy leaves nothing uncarried, and
    undoing it (deleting the `.docx` that was made) loses nothing, so it is recorded in `items` and
    `clean` is not dropped either. The intermediate state of a Move, "the destination was made but the
    source also remains", is expressed **per item by `TransferUndoInfo::retained_sources`** (the
    source of a `Converted`, and a source that was not removed by the source deletion. #2543. The key
    is the pair of source FS and boundary path—for the same reason as `item_src_fs`, to tell apart the
    same path on different connection targets in a cross-cutting aggregated list). The job-wide
    `move_source_retained` is derived from it. It is the same state as when the source deletion fails,
    so it raises the same mark, and the record of a reversible Move is suppressed on both the success
    and failure routes (`build_transfer_record` / `build_partial_transfer_record`).
  - **The source deletion of a Move is done with `delete_items_partial`.** Even when it falls midway,
    the items that disappeared (`DeleteOutcome::deleted`) are not counted as remaining (the rule of
    #1764 of bundling results is applied to the source deletion of a Move as well). Counting all of
    them as remaining would leave the tags beneath an item that disappeared as debris. The tag
    follow-up looks at this set and copies, without moving, the apexes and what is beneath them of the
    items that remained.
  - **There is one more place that guards the same invariant.** The MOVE completion of an external D&D
    does not pass through `ItemOutcome`, and `deletable_move_sources` of `presentation` decides by
    `Collected::retained_tops` (it puts the link omission of #1535 and the conversion of #1874 into
    **the same single list**). Fixing only one would delete the source Google document only when
    dragging out (PR#1884 review P1).
  - Constraint: the count of progress (`total_items`) is per streaming group (the overall total is out
    of scope). The native `copy_items` does not return a real ID, so `Copied.dest` of a native group
    stops at a synthetic path.

### Wiring Undo for copy/move (#560)

For the design of the Undo/Redo subsystem as a whole, see [the Undo / Redo subsystem](undo_redo.md).
This section is limited to its job side (the generation route of `TransferUndoInfo`).

- The reverse operation (Undo) of copy/move needs to know "the top-level destinations that were
  actually created". During execution `CopyJob` / `MoveJob` aggregate the destinations and whether an
  overwrite occurred with `TransferUndoAccumulator`, and carry them to the UI as `JobContext.transfer_undo`
  → `notify_complete` → `CompletePayload.transfer_undo` (`TransferUndoInfo { items, clean }`). The UI
  (`UndoController`) pushes `OperationRecord::Copy/Move` to the history if it is the same FS with
  Recycle Bin capability, and `Opaque` otherwise.
- **The source FS of each item of `items` is attached as `item_src_fs`, in the same order and count**
  (#2073). The source side of `items` is a boundary path that has no FS, so when the same path on
  different connection targets is carried at once from a cross-cutting aggregated list, the
  destination pair cannot tell which item is which. `TransferUndoAccumulator::add_native` /
  `add_streaming` receive the group's source FS and extend `item_src_fs` at the same place as
  `items.push` (the duplicate job fills the same column too). Only the tag follow-up
  (`TagFollowPlan::Transfer`) reads it—the Undo foundation falls a multi-FS transfer back to `Opaque`,
  so the matching of `items` runs only for a single FS = when the boundary path is unique.
- The streaming route obtains the destination from the `ItemOutcome` of `cross_fs_copy_items`, and the
  native route from the `Vec<TransferDest>` that `WritableFileSystem::copy_items` / `move_items`
  return. For the local FS, `ProgressSink` captures the `psinewlycreated` (the actual destination) of
  `PostCopyItem` / `PostMoveItem`, checks it against the pre-existence snapshot to decide on an
  overwrite, and returns it. An FS that cannot capture the actual destination (the cloud and the like)
  returns an empty `Vec`, and `add_native` judges it irreversible from the count mismatch.
- The occurrence of an overwrite is detected by `ConflictResolver::overwrote()` (streaming) and
  `TransferDest.overwrote` (native), and when either is raised it becomes `clean=false` (out of scope
  for Undo). Crossing FSs, the cloud, and a partial copy are also `clean=false`.

> **Sharing the cloud FS instances**: `is_same_filesystem` can decide by instance identity alone
> because cloud FSs (SharePoint / OneDrive / Google Drive / Dropbox) are created only once per
> account and shared across the whole application. `CloudFileSystems`
> (`application/navigator/cloud_file_systems.rs`) holds an `Arc<dyn FileSystem>` per account, and
> `WindowServices` and the `FileSystemRouter` of every pane/tab refer to the same `Arc<CloudFileSystems>`.
> This resolves the same account to the same `Arc` from any pane, so even for a move/copy that opened
> the same cloud folder in another pane, the UI's same-folder decision (the no-op early exit in
> `operations.rs`) works correctly (in response to the review comment of #456's PR).
> Signing in / signing out puts into or discards the slot of `CloudFileSystems`, and the router creates
> lazily from the authentication only when nothing has been put there.

## Items of one job with the same name (#3404)

Two items of one copy / move can land on the same name: two `a.txt` from different folders, or `a.txt`
and `A.txt` of a file system that tells them apart. Each route looks only at what is at the destination
when an item's turn comes, so the later one took the earlier one for the user's item and replaced it,
and a move then deleted both sources. One is carried now, and the others stay at the source and are
listed as `UnfinishedKind::SameNameInTransfer`.

| Where | What it decides |
| --- | --- |
| `same_name::settle`, after the expansion and before the grouping | Unattended Overwrite / Skip / Keep newer: one item per name. The first one, or the newest; an item that already is in its place comes before both. Folders of the same name are taken apart into their children, which are settled the same way |
| `transfer/collisions.rs` of the local FS | The items of one call to the shell (#3388). `settle` leaves them to it (`WritableFileSystem::settles_same_names`) unless another call places something in the same folder |
| `copy_one_item` with `OwnItems` | What meets only while a folder is streamed, and the confirmation after "Overwrite all" |
| `same_name::separate_repeats` | Server-side transfers: an item that may meet an earlier one, an item placed in a folder that a converted item (a Google Drive document, whose name changes on the way) reached first, or a folder that the job creates by itself, gets a call of its own, and `ConflictResolver::set_against_own` tells the resolver whether it does. No FS has to know about it |

`OwnItems` is what the job has placed, by folder and name. Three things make it more than a set of
paths: a folder is always entered by the spelling used first (`enter_dir` / `enter_child`); a folder
that a native transfer carried counts with everything in it (`note_whole`); and where the declared name
rule tells two spellings apart, the server is asked (`aliases_same_entry`), because SFTP, FTP and WebDAV
servers on Windows ignore case without saying so. On such a server "Keep newer" carries the first of two
items that differ only in case, because they meet only when the second one's turn comes.

- A transfer in which no two names meet costs no round trip. Otherwise `get_item` is called for the
  items that meet, and the folders that are merged are listed.
- Folders are merged only where carrying one folder would add to an existing one, or where there is none
  yet. A server-side transfer refuses an existing folder, and an ID-based destination would create a
  second one, so there the first is handed over as before and the others are listed.
- In a move, folders are merged only where the source declares `WritableFileSystem::removes_empty_dirs`
  (the owner's decision on PR#3414). Elsewhere the emptied sources would stay behind unlisted, so the
  first folder is moved whole and the others are listed.
- A folder taken apart uses the same parts as the exclusion (`OpenedSource`, `DescendedPlacement`,
  `ensure_dirs`). Unlike there, the record is `Opaque`: the transfer counts as a merge into an existing
  folder.
- A link to a folder is never taken apart, because a move would empty what it points at.
- "Keep both" replaces nothing, and a folder sync carries out an approved list. Both are left alone.
- With the confirmation, folders of the same name are not merged beforehand. A server-side transfer
  refuses the second one, Google Drive gets two folders, and Box refuses, as before.

## Items skipped against an existing item (#3420)

A server-side (native) transfer resolves conflicts through `ConflictResolver::resolve`, only for the
top-level items of each call and with the name it gives them at the destination. The resolver records
the names it left as they are (`left_names`), and after each native call `same_name::list_skipped`
turns the skipped ones into `UnfinishedKind::Skipped` rows, so that they appear in the "not carried"
list. An item is not listed here when the FS already reported it in `unfinished`, when the same-name
handling listed it (`list_kept_repeat`), or when the destination settles conflicts itself (the local
FS, which reports its own skips). "Keep both" and overwrites are not skips and list nothing.

## UI delegation interface (#446)

Only the overwrite confirmation, when a file of the same name exists at the copy/move destination,
involves the UI. This is delegated through `JobUiDelegate` (domain layer `domain/job_ui.rs`), which
isolates UI dependencies such as an HWND from the job on the worker thread. It corresponds to KIO's
`AskUserActionInterface` / `JobUiDelegate`.

```rust
pub trait JobUiDelegate: Send + Sync {
    fn ask_overwrite(&self, conflict: &ConflictInfo, multiple: bool) -> OverwriteChoice;
    /// The password of an encrypted archive (#1397). None is the user's interruption. The default interrupts without asking
    fn ask_archive_password(&self, archive_name: &str, retry: bool) -> Option<String> { None }
}
```

- **Comparison material** (#801): in addition to the file name, `ConflictInfo` carries a `ConflictSide`
  (size, modification time, whether it is a directory) for each of the copy source and the copy
  destination. The dialog lines them up and indicates the newer / larger one. Some values cannot be
  obtained on some FSs, so every field is an `Option`, and a row that could not be obtained is shown
  empty. The destination side has already been obtained in the round trip of conflict detection, and
  only the copy source side adds one round trip, but it runs **only when the material is needed**
  (when `ConflictResolver::needs_conflict_info()` (`domain/job_ui.rs`) is false, that is, after "all"
  has been settled, or under an unattended-mode policy whose answer is decided without looking at the
  name, the collection itself is omitted and `ConflictInfo::named()` is passed). **The criterion is
  not "whether it asks"** (#1448): the unattended mode's "keep the newer one" (`KeepNewer`) does not
  ask the delegate, but it compares the modification times of both sides, so the material is needed.
  Without leaving this out, a bulk copy of a large selection would pay a pointless number of round
  trips.
- **The tolerance of the modification time is stamped by `ConflictResolver`** (#1485):
  `ConflictInfo::timestamp_tolerance` is the width within which the "newer" mark is applied, and it
  comes from the settings. The ones that create conflicts are the FS implementations (cloud / WebDAV /
  S3 / FS-crossing), and the settings do not reach them—it is added at **the single point `resolve()`,
  which every route necessarily passes**, immediately before asking the delegate. The unattended
  mode's "keep the newer one" does not look at it (local-to-local is entrusted to `FOFX_KEEPNEWERFILE`,
  and there is no means of passing the tolerance; `domain::job_ui::keep_newer`).
- **One side's name is not enough** (#1186): an FS whose `NameEquivalence` is not `Exact` (local /
  OneDrive / SharePoint / Dropbox are `IgnoreCase`, Box is `IgnoreCaseAndAccents`) detects conflicts by
  **folding** names, so `ConflictInfo::name` (the name about to be written) and the name of the
  destination entity can differ. Trying to write `Test.txt` can hit `tèst.txt`, or `Report.txt` can
  hit `report.txt`. What disappears in an overwrite is the destination side, so its real name is
  attached with `with_dest_name()` (every detecting route already holds the existing `FileItem`, so no
  additional round trip is needed). The dialog puts `dest_name()` in the heading and attaches the real
  names to both sections only when `names_differ()` is true. Passing through here with a single name
  would have **the user approve an overwrite while being shown a file name that does not exist**.
- **State management**: `ConflictResolver` (domain layer) holds the state of "overwrite all / skip all
  / keep both for all" and asks the delegate only when needed. The job creates one, and by injecting
  it with `&mut` into `cross_fs_copy_items` and each route of `copy_items` / `move_items` of the FSs
  that do native transfer (Graph = OneDrive / SharePoint, WebDAV, the three simple REST ones =
  Dropbox / Box / Google Drive), the state is shared across the job (#457. Previously
  `overwrite_all` / `skip_all` were written directly in several places, or a resolver was created
  separately per route; this consolidates that duplicated logic). **Neglecting the resolution on the
  native-transfer side destroys existing things without confirmation**—the three simple REST ones did
  not implement it, and a copy/move within the same account was not showing the overwrite confirmation
  (#1153).
- **"Keep both"** (#801): `ConflictResolution::KeepBoth` carries only the instruction "leave the
  existing one and write under another name", and **the caller decides the name**. The generation
  rule uses the single source `application::unique_name::resolve_duplicate_name` (`foo.txt` →
  `foo~1.txt`) on every route, and only the means of testing whether a name is free changes per FS
  (cross-FS uses `name_exists`; Graph and the three simple REST ones enumerate the destination folder;
  WebDAV gets a 412 when it throws the candidate name with `Overwrite: F`). It is not left to Graph's
  `@microsoft.graph.conflictBehavior=rename`—the name given changes by route, and
  `conflictBehavior` itself is unsupported on OneDrive Consumer (#1102). Nothing existing is deleted,
  so `ConflictResolver::overwrote()` is not raised and the item is not removed from Undo's scope.
- **Injection**: `JobManager::new_with_ui_delegate(notifier, ui_delegate, ...)` receives the delegate
  and passes it to each job as `JobContext.ui` (the remaining arguments are the result notification
  targets of each read job). In production the presentation's `Win32JobUiDelegate` (shows dialogs via
  an HWND held in an `AtomicIsize` and `DialogService`) is injected. `JobManager::new()` has
  `NoopJobUiDelegate` (always overwrite) and the `Noop*Notifier` defaults, for tests and headless use
  where there is no HWND.
- **`WritableFileSystem`**: `copy_items` / `move_items` receive `conflict: &mut ConflictResolver` in
  addition to `owner: Option<isize>` (the parent window for the native `IFileOperation`) (#457. It
  replaced the former `ui: Option<&dyn JobUiDelegate>`). The local FS has its own conflict UI, so it
  ignores `conflict`, and the cloud FSs resolve conflicts with the injected `conflict`.
- **Out of scope**: error notification (`FileOperationNotifier` → `AppMessage::FileOpComplete` →
  `ErrorPresenter`) and confirmation before an operation (delete confirmation and the like, on the UI
  thread via `DialogService`) are already loosely coupled, so they are not included in the delegate.

That two modals never come up at once from worker threads is kept by the gate (`modal_gate`) of
`Win32JobUiDelegate`. Before #1475 the basis was that there was a single lane (the module doc of
`job_ui_delegate.rs`).

## JobManager

```rust
let items = TransferSource::all_from(srcs, names, &src_fs); // for a mixed selection, build it yourself (#1644)
let id: Option<JobId> = job_manager.request_copy_items(items, dst, dest_fs, hwnd);
let status: Option<JobStatus> = job_manager.job_status(id);
let jobs: Vec<JobDescriptor> = job_manager.list_jobs(); // unfinished jobs in submission order (#2018)
```

- A `request_*` method creates the corresponding job, `submit()`s it, and returns an `Option<JobId>`
  (`None` when nothing was submitted, such as for an empty list).
- `submit()` issues a `JobId`, registers a `JobEntry` in `registry` (`Queued` + lane, `op_type` and
  submission time) and a token in `cancellation_tokens`, and then, according to the job's `lane()`,
  either sends it to the dispatcher (a `Submission`; the dispatcher resolves the resource keys and
  pushes it as a `Pending` onto the end of the queue `queue`) or spawns a Concurrent thread. **This is
  the only place where the material for a descriptor can be taken**; after this the job body is passed
  to the channel or to the spawned thread.
- Each lane `execute()`s the jobs it receives, moving their state `Queued` → `Running`, and on
  completion notifies the UI thread through `FileOperationNotifier`. For Exclusive, the dispatcher
  starts a thread for each job that can start running.
- `registry` is **dedicated to tracking running jobs**, and the entry of a job that has finished
  (success / failure / cancel) is deleted just before the completion notification (#450). This
  prevents a slow growth of memory in a long session. A finished state does not remain in the
  registry, so `job_status()` returns `None` after completion (success or failure is conveyed by the
  notification side). Undo/Redo does not refer to the registry either, and updates its own history
  stack from the success or failure of `FileOperationNotifier::notify_complete` and the
  `TransferUndoInfo` (#541).
- **A panic in the job body is caught by `run_job`** (#2626). It wraps `execute()` in `catch_unwind`,
  turns the panic into `AppError::InternalError` (`error-detail-job-panicked`, with the panic text),
  and sends it through registry deletion → completion notification just like a normal failure. The UI
  side clears the progress dialog, the processing count and `pending_*` as a completion with `Err`.
  The execution thread of Exclusive sends its completion to the dispatcher by Drop (`DoneOnDrop`), so
  even if something outside `run_job` (the completion notification and the like) panics, the lane is
  not blocked. The premise is that the build uses `panic = "unwind"` (the default, as Cargo.toml has no
  `panic` setting in `[profile]`). **What can be caught is limited to a panic that returns from
  `execute()` through Rust calls alone.** A panic that occurs inside a COM / Win32 callback (such as
  the implementation of `IFileOperationProgressSink`, inside an `extern "system"` vtable) cannot cross
  the boundary and aborts the whole process. In tests, `CapturingFileOperationNotifier` fails `wait_*`
  when it finds a completion caused by a panic—so that an `assert!` inside a job or a guard `panic!`
  of a mock does not turn into an "expected failure" in a test that looks only at `is_err()`. A test
  that expects a panic is built with `accept_job_panics()`. A job of `CompletionRoute::Dedicated`,
  which carries its result in a dedicated message, does not produce the dedicated message when it
  panics. So `handle_file_op_complete`, inside the early return for Dedicated, routes only an `Err`
  caused by a panic (`is_job_panic`) to `release_dedicated_wait`
  (`file_operation_controller/dedicated_panic.rs`) and releases the wait per kind (#2646). **It is not
  put on the generic route (re-listing, processing count)** (#477).
  - For the kinds that can be rebuilt (LIST_DIR / TREE_EXPAND / PREVIEW / INFO_METADATA /
    INFO_LINKS / FOLDER_SIZE), it builds the failure version of the dedicated message and posts it, passing it
    through the same receiver and borrowing convention as a normal completion. TREE_EXPAND finds the
    owner of the `job_id` among the 6 waits and decides the target.
  - For the kinds whose material does not remain on the UI side (SORT / RESOLVE_SHORTCUT /
    RESOLVE_DUPLICATE_NAME / METADATA_SCAN), the wait field is removed directly. METADATA_SCAN neither
    resubmits nor applies the pattern mark (an input that panics will panic every time, which would
    make a panic → resubmit loop). If the instant filter on a metadata condition is in effect, it
    switches the placeholder of the list to a failure and notifies—the "loading" display is decided
    not by the presence of the job but by whether `Unscanned` remains in the key, so merely removing
    the wait does not clear it.
  - ROLE_RESOLVE does nothing. It matches the existing treatment in which in_flight remains even on an
    `Err` of `resolve`, so as not to resubmit at every sync of the visible range and repeat the panic
    (it is resolved by scrolling out of range or by a re-listing).
  - For the kinds where the user's operation would end without any response (folder size, opening a
    shortcut, duplicate, a pattern mark that had a wait), an error is notified. The exception is SORT,
    which does not notify (the display of the header returns to the original order, and it can be seen
    that the operation did not take effect).
- `list_jobs()` returns the **unfinished jobs (both waiting and running)** as `JobDescriptor`
  (`JobId` / `JobStatus` / `JobLane` / `op_type` / submission time) in ascending `JobId` order
  (#2018). The numbering is monotonic, so ascending = submission order, and **even two jobs
  submitted at the same time have a deterministic order**. A finished job disappears from the registry
  and so does not appear. **No display text is carried**—so as not to bring i18n (`fl!`) into the
  application layer, the UI side looks it up from the `op_type`. The summary of the target ("`report.txt`
  and 3 more → `D:\backup`") is also the UI side's own, and lives in the `OpLabel` of
  `WindowState.ui.pending_op_labels`.
- `request_cancel(JobId)` raises the target job's token. A job waiting in the queue is also a target,
  and if the token is raised just before execution it does not run and completes as `Cancelled`.

## Coordination with the UI thread (Win32 compatibility)

- Completion / progress / cancel are conveyed to the UI thread by `AppMessage::FileOpComplete` /
  `FileOpProgress` / `FileOpCancel`. The transport is a single `WM_APP_DISPATCH`, where `LPARAM` is
  always the raw pointer of `Box::into_raw(Box<AppMessage>)` and `WPARAM` is unused (`0`). It was
  consolidated in #685 from the former individual messages such as `WM_APP_FILE_OP_*`.
- Progress and completion embed their payloads (`ProgressPayload` / `CompletePayload`) in the
  variants, and the UI side tells jobs apart by the `JobId` they contain and routes them to the
  dialogs. The sending is done by `FileOperationWindowsNotifier` (presentation), the production
  implementation of `FileOperationNotifier`, with `post_app_message`.
- For cancel, the cancel button of the progress dialog posts `AppMessage::FileOpCancel { job_id }`,
  and the UI side calls `request_cancel(JobId)`. The `job_id` is embedded in the variant (the former
  transport by `WPARAM` has been abolished).
- The throttling of progress (100 ms) is done per `JobId`. The final progress (`total_items > 0` and
  `processed_items >= total_items`) bypasses the throttle and at the same time releases that job's
  throttle state.
- Read jobs cannot put result data (a `Vec<FileItem>` or a resolved value) in a `Result<(), AppError>`,
  so they have dedicated variants — `ListDirComplete` / `ListDirPartial` / `TreeExpandComplete` /
  `RoleResolved` / `SortDone` / `PreviewReady` / `ShortcutResolved` / `DuplicateNameResolved` /
  `FolderSizeUpdate` — and the corresponding dedicated Notifier traits. Only `FolderSizeUpdate` (#39)
  arrives **during the scan** and not just once on completion (thinned out at 100 ms; without thinning,
  the message queue would be filled in a tree with a large number of small folders). Only
  `DuplicateNameResolved` (#1087) is not used to display its result: the UI that received it **opens
  the input dialog only then** (the resolved unique name becomes the initial value of the dialog).
- For the detailed message flow, see [`async_message_flow.md`](async_message_flow.md).
- The list of unfinished jobs is returned by `JobManager::list_jobs()` (#2018) and shown by the **job
  list** (#2019, `presentation/dialogs/job_list_dialog.rs`). Only the `JobManager` knows whether a job
  is waiting or running, and the only holder of the summary of the target is the UI side's
  `pending_op_labels` noted at submission, so a row is built by matching those two
  (`presentation/components/job_list.rs`). Canceling from the list falls into the same
  `AppMessage::FileOpCancel` as the cancel button of the progress dialog, and the merge point remains
  the single `handle_file_op_cancel`. The specification of the screen is
  [Job Management §3](../specs/operations/jobs.md#3-job-list).
  - Whether the flag reaches **the inside of an item** is decided by the FS-side wiring. Duplicate
    (`DuplicateJob` → `WritableFileSystem::duplicate_item`) had no flag argument until #2066 and could
    stop only between items—since the user usually selects one item, a form in which "cancel the job"
    never worked. Now the local one `Advise`s a cancel-only `ProgressSink` (with no progress callback)
    and stops inside the shell transfer, and an FS that carries children one at a time (REST clouds /
    S3) looks between the children. No progress notification was added, so the creation condition of
    the app's own progress dialog is untouched and it does not double up with the shell's progress
    window (#1021). **Graph, which carries on the server side, does not look at the flag even when it
    receives it**—after the 202, only the monitoring of the monitor URL can be cut off, and the copy
    completes over there and the destination appears with a delay. A product recorded as "canceled"
    would not go in the results and could not be undone, so what cannot be stopped is not called a
    cancel (it waits for completion and goes into the results).
- A finished job does not remain in the registry (#450 above), so the merge point of the completion
  notification `handle_file_op_complete` pushes the kind, target, outcome and error text into
  `UIState::job_history` (#2020, `presentation/components/job_history.rs`; the latest 100 entries,
  within the session only), and the "Completed jobs" section in the lower part of the job list shows them
  newest first. The record of the decision is in "History of completed jobs" of
  [`job_queue_visibility.md`](job_queue_visibility.md), and the specification of the screen is
  [Job Management §4](../specs/operations/jobs.md#4-completed-jobs).

### The ledger of completion actions (#1460)

A power operation reserved with the "When done" combo of the progress dialog is executed when
**no window in the process has a job left**. The `JobManager` and `processing_tasks_count` exist per
window (#798), so looking only at the count of one window would execute it while another window is
copying. So each window writes its own "processing" state
(`processing_tasks_count > 0 || command_sequence.is_some()`) into a thread-local ledger in
`presentation/windows/finish_action.rs`, and the decision is made on the ledger as a whole (the
`WindowState`s of the windows do not peek at each other).

- The places that write are the merge point of submission `record_job_submission`, the merge point of
  completion `handle_file_op_complete`, the start and end of a built-in command sequence (#1536), and
  the window's `WM_DESTROY` (`forget_window`). **A window destroyed while processing continues to be
  counted as an orphan** (`JobManager` does not stop jobs on `Drop`, and the completion notification
  does not reach a destroyed window. Removing it and treating things as settled would cut the power
  while the remaining jobs are writing). The `Dedicated` route is not counted, drawing the line in the
  same place as `processing_tasks_count`.
- On the transition where all windows have settled, if there is a reservation, it **posts**
  `AppMessage::CheckFinishAction`. The countdown is not shown on the spot because the settled point is
  in the middle of completion handling or the decision of a sequence, and the decision must not be
  finalized ahead of the next submission. After rechecking at the delivery destination, it opens
  `NextFilerFinishActionWindow`.
- The decision to interrupt, stop or execute during the countdown is the pure function `tick_decision`.
  Execution is in `infrastructure/power.rs`, and failure and cancellation of the reservation are in
  `AppMessage::FinishActionNotice`.
- There is only one reservation in the ledger and it is not written to the config; execution or
  cancellation returns it to "do nothing".
- UI specification: [Job Management §6](../specs/operations/jobs.md#6-finish-action)
- On the **per-window** "processing → settled" transition of the same ledger, it also posts the
  `AppMessage::RequestAttention` of the attention call (#2669, flashing the taskbar and restoring from
  minimized). This one does not wait for all windows, and rechecks at the delivery destination "whether
  that window is still settled". When a job waits for input (the overwrite confirmation and the archive
  password of `Win32JobUiDelegate`), the same message is posted from the worker thread. The decision is
  in `presentation/windows/attention.rs`, and the UI specification is
  [Job Management §5](../specs/operations/jobs.md#5-attention-request)

## Out of scope for the follow-up child Issues

- **Undo/Redo** (the equivalent of `FileUndoManager`)—out of scope for Epic #443. It was implemented
  later in #541 (the command stack foundation) onward, and the job-side wiring of copy/move came in
  with #560 ([the Undo / Redo subsystem](undo_redo.md)).

Note that the migration of read jobs to the Concurrent lane prepared in #445 (listing #451 / tree
expansion #452) is already complete, and new read jobs have been added to that lane since then (see
the table in "Execution lanes" above).
