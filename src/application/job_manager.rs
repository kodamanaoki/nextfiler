use crate::domain::FileSystem;
use crate::domain::archive_format::CompressOptions;
use crate::domain::error::{AppError, ErrorDetail};
use crate::domain::file_system::{FileTimestamps, ProgressInfo, ResourceKey, TransferSource};
use crate::domain::fs_boundary_path::join_child;
use crate::domain::job_ui::{
    ConflictInfo, ConflictResolution, ConflictResolver, ConflictSide, JobUiDelegate,
    NoopJobUiDelegate, OwnFile, OwnItem, UnattendedPolicy,
};
use crossbeam_channel::{Receiver, Sender, select, unbounded};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

use crate::infrastructure::com_scope::ComScope;

mod checksum_jobs;
mod diff_fetch;
mod edit_write_back;
mod flatten_descend;
mod image_rotate_jobs;
mod jobs;
mod probe_progress;
pub(crate) use jobs::create_dirs_entry_key;
mod same_name;
mod scheduler;
mod text_convert_jobs;
mod transfer_timestamps;
mod virtual_trash_jobs;
pub use checksum_jobs::{CreateChecksumJob, VerifyChecksumJob};
pub use diff_fetch::{DiffFetchJob, DiffFetchTarget, FetchPurpose};
pub use edit_write_back::EditWriteBackJob;
pub use image_rotate_jobs::{RotateImagesJob, RotateImagesOutcome, RotateTarget};
pub use jobs::{
    ApplyViewPropsJob, BatchRenameJob, ChangeAttributesJob, CompressJob, ContentCompareJob,
    CopyDirTreeJob, CopyDirTreeOutcome, CopyJob, CreateDirJob, CreateDirsJob, CreateDirsOutcome,
    CreateFileJob, CreateFilesFromTemplateJob, CreateFilesOutcome, CreateFromTemplateJob,
    CreateLinksJob, CreateShortcutsJob, DeleteJob, DirTreeRoot, DuplicateJob,
    DuplicateNameResolveJob, DuplicateNameResolveRequest, DuplicateReference, DuplicateScanJob,
    DuplicateScanRoot, DuplicateSeries, ExportListJob, ExportOutcome, ExportTarget, ExtractJob,
    FileHashJob, FileJob, FilteredDeleteScan, FilteredDeleteScanJob, FolderSizeJob, InfoLinksJob,
    InfoMetadataJob, JobContext, JobLane, JoinFilesJob, LinkSubject, ListDirectoryJob,
    MetadataScanJob, MetadataScanTarget, MoveJob, PreviewJob, RenameJob, RestoreAllItemsJob,
    RestoreItemsJob, RoleResolveJob, ShortcutResolveJob, ShortcutResolveRequest, SortJob,
    SplitFileJob, SyncApplyJob, SyncScanJob, TreeExpansionJob, TreeExpansionProducer, UnblockJob,
    UndoLinksJob, UpdateTimestampsJob,
};
pub use text_convert_jobs::{
    AnalyzeTextJob, AnalyzedText, ConvertItem, ConvertTextJob, ConvertTextOutcome,
};

/// The application-boundary representation of a window handle. Taking the presentation layer's
/// `HWND` (a type from the windows crate) as is would make the application depend on Win32, so the
/// entry point converts it into this newtype before passing it on (the conversion is done by the
/// presentation side's `From<HWND>` implementation). Internally it is carried to each job
/// immediately as an `isize`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct WindowHandle(pub isize);

/// The operation type carried by the job completion notification (`notify_complete`). Each
/// `JobManager` job returns its own type, and the UI (presentation) side branches on this value on
/// receipt. The definition lives on the application side, which is the side that issues the types.
pub mod file_op {
    /// Whether the completion notification (`AppMessage::FileOpComplete`) goes through the UI
    /// side's generic completion route (`FileOperationController::handle_file_op_complete`).
    ///
    /// `run_job` calls `notify_complete` **for every job without exception**, so `FileOpComplete`
    /// also reaches jobs that carry their result in a dedicated `AppMessage` variant. Which of the
    /// two applies is not decided by the execution lane (`FileJob::lane`) — some `Concurrent` jobs
    /// also go through the generic route — so it is declared per operation type inside
    /// `define_file_ops!`.
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub enum CompletionRoute {
        /// Goes through the generic completion route. The progress dialog is opened and closed,
        /// the processing count is decremented, and `refresh_ui_after_op` (re-enumerate all panes
        /// plus a forced tree resync) runs.
        ///
        /// This assumes the submitting side **incremented the processing count by 1** (go through
        /// `with_job_manager_history` or the like). If the job reaches here without the increment,
        /// only the decrement on completion runs, and the "N processing" display of concurrently
        /// running operations undercounts.
        Generic,
        /// Goes through the generic completion route, but **does not re-enumerate** (#643 review
        /// finding P2). Opening and closing the progress dialog, decrementing the processing
        /// count, and error notification are the same as for [`Generic`]; only
        /// `refresh_ui_after_op` (re-enumerate all panes plus a forced tree resync) is skipped.
        ///
        /// It exists for **jobs that change nothing**. There is no reason to re-enumerate, and
        /// running it does harm — the selection state of both panes jitters, and cloud file
        /// systems get an unnecessary listing API call.
        ///
        /// It is different from [`Dedicated`]: that one "carries its result in a dedicated message,
        /// so the completion notification itself is ignored". This one uses progress and
        /// cancellation, and even opens a result dialog on completion.
        ///
        /// [`Generic`]: Self::Generic
        /// [`Dedicated`]: Self::Dedicated
        GenericNoRefresh,
        /// Does not go through the generic completion route (the receiving side returns early).
        /// The result data is carried by a dedicated `AppMessage` variant, and neither the progress
        /// dialog nor the processing count is used.
        ///
        /// Putting it on the generic route would run a re-enumeration of all panes on completion,
        /// and that re-enumeration would submit more read-type jobs, producing an infinite loop of
        /// "completion → re-enumeration → completion" (#477).
        Dedicated,
    }

    /// The starting value for numbering operation types (#1158). After it, values increase by 1
    /// in declaration order. 0 is left free as the value meaning "not an operation type".
    const FILE_OP_BASE: usize = 1;

    /// Numbers the operation types (`file_op::*`) in declaration order and defines them together
    /// with how their completion notification is handled ([`CompletionRoute`]).
    ///
    /// The constants and the classification are derived from the same input, so "added the
    /// constant but forgot to put it in the early-return list" structurally cannot happen (`SORT`
    /// fell into exactly this hole in #1098). It has the same shape as `define_menu_ids!` (#1015,
    /// #1158), and for the same reason no values are written out — with a hand-written
    /// "maximum + 1", concurrent PRs each look at the maximum at their branch point, so they all
    /// pick the same number, stay green on each branch, and collide only after merging (the actual
    /// case in #1156; the history is in #1158). With automatic numbering in declaration order, the
    /// values stay unique even when additions at different positions are merged.
    macro_rules! define_file_ops {
        ($(
            $(#[$attr:meta])*
            $name:ident => $route:ident;
        )*) => {
            /// A helper that turns declaration order into values (#1158). The discriminants of an
            /// enum without fields are assigned 0, 1, 2 … in declaration order, and `as usize` is
            /// a constant expression, so it can be used directly as an offset.
            #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
            enum FileOpIndex {
                $($name),*
            }

            $(
                $(#[$attr])*
                pub const $name: usize = FILE_OP_BASE + FileOpIndex::$name as usize;
            )*

            /// How the UI side handles the completion notification of this operation type.
            ///
            /// An unknown value is treated as `Generic` (the generic route, as before). All values
            /// are defined inside this module, so it is not actually reachable.
            pub fn completion_route(op_type: usize) -> CompletionRoute {
                match op_type {
                    $( $name => CompletionRoute::$route, )*
                    _ => CompletionRoute::Generic,
                }
            }
        };
    }

    // The operation types that each JobManager job sends in its completion notification. To the
    // right of `=>` is how the completion notification is handled.
    define_file_ops! {
        CREATE_DIR => Generic;
        CREATE_DIRS => Generic;
        CREATE_FILE => Generic;
        RENAME => Generic;
        CHANGE_ATTRIBUTES => Generic;
        DELETE_ITEMS => Generic;
        COPY_ITEMS => Generic;
        MOVE_ITEMS => Generic;
        DUPLICATE_ITEM => Generic;
        COMPRESS_ITEMS => Generic;
        EXTRACT_ITEMS => Generic;
        /// A job that splits the selected file into parts of a specified size (#868).
        SPLIT_FILE => Generic;
        /// A job that joins numbered parts into one file (#868).
        JOIN_FILES => Generic;
        UPDATE_TIMESTAMPS => Generic;
        /// A job that deletes the `Zone.Identifier` of the selected items in bulk (#1373). Folders
        /// are processed recursively.
        UNBLOCK_ITEMS => Generic;
        /// The directory enumeration job of the list view (Concurrent lane). The result is
        /// `AppMessage::ListDirComplete`.
        LIST_DIR => Dedicated;
        /// The child-expansion job of the tree view (Concurrent lane). The result is
        /// `AppMessage::TreeExpandComplete`.
        TREE_EXPAND => Dedicated;
        /// The visible-range role resolution job (Concurrent lane). The result is
        /// `AppMessage::RoleResolved`.
        ROLE_RESOLVE => Dedicated;
        /// A metadata scan job that reads all not-yet-scanned files of the displayed folder
        /// (#1385; Concurrent lane). `AppMessage::MetadataScanned` carries the result exactly once,
        /// on completion. If it were put on the generic route like `ROLE_RESOLVE`, every completion
        /// would run a re-enumeration of all panes and the scan would be submitted again.
        METADATA_SCAN => Dedicated;
        /// A job that restores from the Recycle Bin (the reverse operation of delete for Undo;
        /// #541)
        RESTORE_ITEMS => Generic;
        /// A job that creates shortcuts (.lnk) (right-drag / Ctrl+Shift D&D; #590)
        CREATE_SHORTCUTS => Generic;
        /// The background job for re-sorting by a column header (#540 Phase 2b route B; Concurrent
        /// lane). The result is `AppMessage::SortDone`.
        SORT => Dedicated;
        /// A scan job that applies view settings to a subtree in bulk (#485; Concurrent lane). The
        /// scan result is collected in a shared buffer, and the application to the config is done
        /// on the receiving side of the generic route (the UI thread), hence `Generic`. It is also
        /// because of this route that canceling the progress dialog can interrupt it.
        APPLY_VIEW_PROPS => Generic;
        /// A job that generates the preview of the selected file (#795; Concurrent lane). The
        /// result is `AppMessage::PreviewReady`.
        PREVIEW => Dedicated;
        /// A job that reads the metadata of the selected item for the Details tab (#1507;
        /// Concurrent lane). The result is `AppMessage::InfoMetadataReady`. If it were put on the
        /// generic route like `PREVIEW`, every completion would loop through re-fetching the list →
        /// resetting the selection → resubmitting.
        INFO_METADATA => Dedicated;
        /// A job that reads where a link points, the other names of a hard link (#3373) and the
        /// named streams (#3374) for the Details tab (Concurrent lane). The result is
        /// `AppMessage::InfoLinksReady`, up to twice per job. Not on the generic route for the same
        /// reason as `INFO_METADATA`.
        INFO_LINKS => Dedicated;
        /// The batch rename job (#934, parent #43). Renames the plan's targets one after another
        /// in a single job.
        BATCH_RENAME => Generic;
        /// The scan job for folder sync (#940; Concurrent lane). It only collects differences and
        /// changes nothing. The difference preview is shown after the receiving side of the generic
        /// route closes the progress dialog, hence `Generic`.
        SYNC_SCAN => Generic;
        /// The execution job for folder sync (#940). Runs the plan fixed by the scan in the order
        /// delete → copy.
        SYNC_APPLY => Generic;
        /// A job that resolves the target of a shortcut (.lnk) (#1054; Concurrent lane). The result
        /// is `AppMessage::ShortcutResolved`.
        RESOLVE_SHORTCUT => Dedicated;
        /// A job that generates a file from a shell "New" template (#884).
        CREATE_FROM_TEMPLATE => Generic;
        /// A job that creates files in bulk from a shell "New" template (#2678).
        CREATE_FILES_FROM_TEMPLATE => Generic;
        /// A job that resolves a unique name for a duplicate (#1087; Concurrent lane). It only
        /// decides the name and changes nothing. The result is
        /// `AppMessage::DuplicateNameResolved`.
        RESOLVE_DUPLICATE_NAME => Dedicated;
        /// A job that computes the hash of the selected files (#643; Concurrent lane). It uses the
        /// progress dialog and cancellation, and the result dialog is shown after the receiving
        /// side of the generic route closes the progress dialog. However, it **only reads and
        /// changes nothing**, so it does not re-enumerate (`GenericNoRefresh`) — running it would
        /// make the selection state of both panes jitter, and cloud file systems would get an
        /// unnecessary listing API call.
        HASH_FILES => GenericNoRefresh;
        /// A job that creates a checksum file (`.sha256` etc.) for the selected files (#1391). It
        /// creates a new file, so it re-enumerates (`Generic`). As with splitting, it has no
        /// reverse operation that deletes the product; it is only recorded in the history.
        CREATE_CHECKSUM => Generic;
        /// A job that reads a checksum file and verifies the files under the same folder in bulk
        /// (#1391; Concurrent lane). It only reads and changes nothing, so it is
        /// `GenericNoRefresh`, the same as `HASH_FILES`.
        VERIFY_CHECKSUMS => GenericNoRefresh;
        /// A scan job that computes the total size of the selected items (#39; Concurrent lane).
        /// `AppMessage::FolderSizeUpdate` carries the intermediate progress and the result. It is
        /// not put on the generic route so that the progress dialog is not opened for every press
        /// of an on-demand operation that is pressed casually (even `GenericNoRefresh` would open
        /// it).
        FOLDER_SIZE => Dedicated;
        /// The scan job for duplicate file search (#879; Concurrent lane). It only enumerates and
        /// computes hashes and changes nothing, so it is `GenericNoRefresh`, the same as
        /// `HASH_FILES`. The result dialog is shown after the receiving side of the generic route
        /// closes the progress dialog. **Deletion is not done by this job**; a separate `DELETE` is
        /// submitted for the targets chosen in the result dialog (that one naturally
        /// re-enumerates).
        FIND_DUPLICATES => GenericNoRefresh;
        /// A job that creates links (symbolic link / hard link / junction) (#1342). The links
        /// actually created are returned to the UI in `TransferUndoInfo`, where the Undo record is
        /// finalized.
        CREATE_LINKS => Generic;
        /// The pre-confirmation scan job for conditional delete (#2240; Concurrent lane). It only
        /// expands folders with a mask into the files under them and collects the count, and
        /// **deletes nothing** — `GenericNoRefresh` for the same reason as `FIND_DUPLICATES`.
        /// Deletion is not done by this job; a separate `DELETE_ITEMS` is submitted for the
        /// targets approved in the confirmation dialog (that one naturally re-enumerates).
        COLLECT_FILTERED_DELETE => GenericNoRefresh;
        /// CSV/TSV export of the list (#1366; Concurrent lane). It scans and only creates one new
        /// output file, and **does not change any existing entity**, so it is `GenericNoRefresh`
        /// for the same reason as `FIND_DUPLICATES`. The result (such as the number of rows
        /// written) is shown in a completion toast after the receiving side of the generic route
        /// closes the progress dialog.
        EXPORT_LIST => GenericNoRefresh;
        /// Copy of the folder structure (#1365; Concurrent lane). It only collects the folders
        /// underneath as rows of relative paths and **changes nothing**, so it is
        /// `GenericNoRefresh`. Putting the result on the clipboard happens after the receiving side
        /// of the generic route closes the progress dialog.
        COPY_DIR_TREE => GenericNoRefresh;
        /// The content comparison job for folder comparison marks (#1349; Concurrent lane). It
        /// only checks, by staged comparison, whether pairs of files with the same name and size
        /// match down to their content, and **changes nothing** — `GenericNoRefresh` for the same
        /// reason as `FIND_DUPLICATES`. After completion the UI uses the result for the marks.
        COMPARE_CONTENT => GenericNoRefresh;
        /// A job that fetches a remote file to be passed to the diff tool into a temporary file
        /// (#1382; Concurrent lane). It uses the progress dialog and cancellation, and after
        /// completion the UI launches the diff tool. It only writes to the temporary directory and
        /// **changes nothing of the displayed entity**, so it is `GenericNoRefresh`.
        FETCH_FOR_DIFF => GenericNoRefresh;
        /// A job that fetches a remote file to be edited in an external editor into a temporary
        /// file (#1458; Concurrent lane). It is the same fetch as `FETCH_FOR_DIFF`, but the file is
        /// handed over still writable. It only writes to the temporary directory and **changes
        /// nothing of the displayed entity**, so it is `GenericNoRefresh` (the write-back is done
        /// separately when a save during editing is detected).
        FETCH_FOR_EDIT => GenericNoRefresh;
        /// A job that fetches a remote file to be opened with the associated app into a temporary
        /// file (#2880; Concurrent lane). It is handed over read-only. It changes nothing of what is
        /// displayed, hence `GenericNoRefresh`.
        FETCH_FOR_OPEN => GenericNoRefresh;
        /// The write-back of remote editing (#1458; Concurrent lane). Overwrites the edited item
        /// itself (the path / ID used for the fetch) with a copy of the temporary file. The size
        /// and modification time of the displayed entity change, so it is `Generic` (it
        /// re-enumerates).
        EDIT_WRITE_BACK => Generic;
        /// A job that examines the character encoding and line ending of a text file (#1369;
        /// Concurrent lane). It only reads and changes nothing, so it is `GenericNoRefresh`, the
        /// same as `HASH_FILES`. The result is shown in the conversion dialog after the receiving
        /// side of the generic route closes the progress dialog.
        ANALYZE_TEXT => GenericNoRefresh;
        /// A job that converts and rewrites the character encoding and line ending of a text file
        /// (#1369). The size and modification time change and a `.bak` may be added, so it
        /// re-enumerates (`Generic`).
        CONVERT_TEXT => Generic;
        /// A job that rotates an image file and writes it back (#2016). It rewrites the pixels and
        /// the dimensions, size and modification time change, so it re-enumerates (`Generic`).
        ROTATE_IMAGES => Generic;
        /// Permanently deletes what was set aside in the Virtual Trash (#1434) (the restore screen
        /// of #2714). The set-aside folder is not the user's entity, so it is not pushed onto the
        /// undo history. The set-aside folder may also be open in the list, so it re-enumerates
        /// (`Generic`).
        DISCARD_VIRTUAL_TRASH => Generic;
    }
}

// The notification messages to the UI thread were consolidated into the `AppMessage` enum + a
// single `WM_APP_DISPATCH` in #685. They are sent by `FileOperationWindowsNotifier` through
// `post_app_message` (this module only provides the values).
/// The list of "**items that were not transferred**" that is carried to the UI when a copy/move
/// completes (#1904).
///
/// Unattended mode does not stop for confirmation, and it becomes practical only when paired with
/// **a way to check afterwards what was not transferred**. It bundles, as is, the outcomes the job
/// received from the file system, and carries no judgment — whether to retry is decided by the
/// user looking at the list.
///
/// # It is not necessarily empty, but empty does not mean "everything was transferred"
///
/// It is always empty for file systems that do not return per-item outcomes (clouds with
/// server-side transfer). The UI treats it as "show nothing for 0 items", but that means **there is
/// nothing to report**, not a guarantee that "all items were transferred". The guarantee is spoken
/// by the `result` of the completion notification.
#[derive(Debug, Clone, Default)]
pub struct TransferReport {
    /// Items that did not arrive. Not necessarily top-level (leaves underneath are included too).
    pub unfinished: Vec<crate::domain::file_system::UnfinishedItem>,
    /// The source file system of each row of `unfinished` (**same order, same count**; #2648).
    ///
    /// In a cross-aggregation list (`tag://{id}` / `pinned://`), the same in-server path
    /// (`/home/u/a.txt`) of different SFTP connections can be mixed into one transfer, so the
    /// row's `top_src` alone cannot find the owner for the retry. The reader is the owner lookup
    /// for the retry (file system identity is `is_same_filesystem`). Only [`UnfinishedRows`] may
    /// push — a row and its file system can only be pushed as a pair.
    pub unfinished_src_fs: Vec<SourceFs>,
    /// **The item list the job actually treated as top-level** (#1984).
    ///
    /// Normally it is the same as what was submitted, but the descent aggregation
    /// (`flatten_descend`) **expands** a folder into the files under it at the entry point, so the
    /// top-level items from there on do not exist in the submitted item list. The rows of the list
    /// name those expanded items as `top_src`, so **the submitted list alone cannot find the owner
    /// for the retry** — `retry_sources` drops rows whose lookup fails, which turns "Retry" into a
    /// button that does nothing (the same way of breaking as P2 of PR#1915).
    ///
    /// The list side looks at **both** the submitted list and this one. The starting points of the
    /// descent themselves (folders that could not be descended into, reparse points that were not
    /// descended into) are not in the expanded list and exist only in the submitted list, so
    /// neither one alone is enough.
    pub sources: Vec<crate::domain::file_system::TransferSource>,
    /// Whether, in a transfer with an inclusion mask (held filter #2229, conditional copy / move
    /// #1451), the expansion left no file to transfer (#2577). If there is no leftover
    /// (`unfinished`) and yet the count is 0, the UI tells the user with a toast that the transfer
    /// approved in the confirmation ended without doing anything — metadata conditions cannot be
    /// read at the entry point, and the confirmation shows the count that remained by name and the
    /// like, so ending silently would look broken.
    pub nothing_matched: bool,
}

impl TransferReport {
    /// Whether there is anything at all to report. If this is false, the UI shows neither the list
    /// nor a toast.
    pub fn has_anything(&self) -> bool {
        !self.unfinished.is_empty() || self.nothing_matched
    }
}

/// An aggregate that pushes rows that were not transferred **as a pair** with their source file
/// system (#2648).
///
/// If the list of rows and the list of file systems were kept separately, any one of the pushing
/// sites could add to only one of them and break "same order, same count". `push` / `extend`
/// always add both, and it can only be taken out into a [`TransferReport`] through
/// [`into_parts`](Self::into_parts).
#[derive(Debug, Default)]
pub struct UnfinishedRows {
    items: Vec<crate::domain::file_system::UnfinishedItem>,
    fs: Vec<SourceFs>,
}

impl UnfinishedRows {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pushes one row as a pair with its source `fs`.
    pub fn push(
        &mut self,
        fs: &Arc<dyn FileSystem>,
        row: crate::domain::file_system::UnfinishedItem,
    ) {
        self.items.push(row);
        self.fs.push(SourceFs(fs.clone()));
    }

    /// Pushes rows of the same source `fs` together.
    pub fn extend(
        &mut self,
        fs: &Arc<dyn FileSystem>,
        rows: impl IntoIterator<Item = crate::domain::file_system::UnfinishedItem>,
    ) {
        for row in rows {
            self.push(fs, row);
        }
    }

    /// Appends another aggregate at the end, keeping the row-and-file-system pairs.
    pub fn append(&mut self, other: UnfinishedRows) {
        self.items.extend(other.items);
        self.fs.extend(other.fs);
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn items(&self) -> &[crate::domain::file_system::UnfinishedItem] {
        &self.items
    }

    /// The `(source FS, boundary path)` of the rows that did **not arrive** at the destination
    /// (#3403): Skipped / SameNameInTransfer / Failed / NotAttempted / Unknown. The `Verify*` kinds
    /// and `NotVerified` are rows of items that did arrive, so they are left out.
    pub fn unarrived(&self) -> Vec<(SourceFs, PathBuf)> {
        use crate::domain::file_system::UnfinishedKind as K;
        self.items
            .iter()
            .zip(&self.fs)
            .filter(|(row, _)| {
                matches!(
                    row.kind,
                    K::Skipped
                        | K::SameNameInTransfer
                        | K::Failed { .. }
                        | K::NotAttempted
                        | K::Unknown
                )
            })
            .map(|(row, fs)| (fs.clone(), row.src.clone()))
            .collect()
    }

    /// Splits into `(rows, source file systems in the same order and count as the rows)` (for
    /// assembling a [`TransferReport`]).
    pub fn into_parts(
        self,
    ) -> (
        Vec<crate::domain::file_system::UnfinishedItem>,
        Vec<SourceFs>,
    ) {
        (self.items, self.fs)
    }
}

/// A source path that a copy, move or duplicate job is asked to probe before the transfer (#3461,
/// #3465, #3467).
///
/// `item` is, exactly, the `path` of one of a copy or move job's `items` or the `source` of one of a
/// duplicate job's; `path` is a source path below that item. For a flat-ID source (Google Drive)
/// `path` does not start with `item`, so the owner is decided by this field, never by a name
/// prefix.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceProbe {
    pub item: PathBuf,
    pub path: PathBuf,
}

/// The source file system of one result (#2073). `Arc<dyn FileSystem>` has no `Debug`, so, like
/// `TransferSource`, it is represented by its pointer (so that a grouping check can trace which
/// file system it was).
#[derive(Clone)]
pub struct SourceFs(pub Arc<dyn FileSystem>);

impl std::fmt::Debug for SourceFs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SourceFs")
            .field(&Arc::as_ptr(&self.0).cast::<()>())
            .finish()
    }
}

/// Notes about the identity of links (#2369; [`TransferUndoInfo::links`]).
#[derive(Debug, Clone, Default)]
pub struct LinkUndoFacts {
    /// Path of a link created by the link creation job (forward / Redo) → the note taken right
    /// after creation. A link that could not be read has no key.
    pub identities: std::collections::HashMap<PathBuf, crate::domain::link::LinkIdentity>,
    /// Items that the link Undo job (`UndoLinksJob`) treated as settled (sent to the Recycle Bin,
    /// confirmed absent, or replaced by a different item). Items that could not be queried and
    /// were left without being deleted are not included.
    pub settled: Vec<PathBuf>,
    /// Paths of links that the link creation job (forward / Redo) created by replacing an existing
    /// item (only those where the replacement **succeeded**; runs that failed and rolled back are
    /// not included). Undo cannot undo a replacement, so these are dropped from the record and the
    /// count is reported at Undo time (#2380).
    pub overwritten: Vec<PathBuf>,
}

/// A source folder that the cleanup of a move (#2029) actually removed
/// ([`TransferUndoInfo::removed_sources`]).
///
/// `top_src` is the top-level item at submission (the same boundary path as the key of
/// `TagSourceKeys`), and `sub_dirs` is the list of real names from the starting point (empty for
/// the starting point itself). The reader is tag following (#2784).
#[derive(Debug, Clone)]
pub struct RemovedSource {
    pub fs: SourceFs,
    pub path: PathBuf,
    pub top_src: PathBuf,
    /// The real name of the starting point. The folder hierarchy from the restore location
    /// `src_parent` is `[top_name] + sub_dirs`.
    pub top_name: String,
    pub sub_dirs: Vec<String>,
}

/// The information on "the destinations actually created" that is carried to the UI (the Undo
/// foundation, #560) when a copy/move completes.
///
/// `items` is the `(src, dest)` pairs of the top-level items. `clean` is whether all items were
/// copied completely and there was no overwrite at all (i.e. whether it is in a state where the
/// reverse operation can safely Undo without losing existing items). When `clean == false`, it is
/// only recorded (not a target of Undo).
///
/// **For delete, `clean` only expresses "whether there is a single source file system"** (#1757 /
/// #1764). The reason leftovers are not folded in here is that delete came to record **only what
/// actually disappeared** — if capturing all items were the condition, then when 1 of 2 items
/// stayed behind because of a lock, even the one that disappeared could not be restored. The
/// matching is done by `build_delete_record` against `items`.
#[derive(Debug, Clone, Default)]
pub struct TransferUndoInfo {
    pub items: Vec<(PathBuf, PathBuf)>,
    pub clean: bool,
    /// Whether any overwrite happened in this operation (#544). The OS handles an overwrite just
    /// like Explorer and the old content is lost and cannot be restored by Undo (#576), so when
    /// `overwrote == true`, the reversible Copy/Move record and the partial Undo record for a
    /// mid-way failure are suppressed.
    ///
    /// **It also includes merging into an existing folder** (#2528). For a merge with
    /// confirmation, the shell returns it as `TransferDest::overwrote`; for the descent of
    /// unattended mode (carrying the children of a conflicting folder directly), `add_native`
    /// recognizes it by the left side of a result not being the submitted source itself. In both
    /// cases the record's item stops being top-level or has the user's existing item as its
    /// destination, so it is not made an undoable record.
    pub overwrote: bool,
    /// The sources of items that **landed on an existing item** at the destination (#2521). Files
    /// that were overwritten, and folders that were merged by the OS confirmation (also folders
    /// overwritten in unattended mode, and folders merged under keep-newer). The per-item version
    /// of [`overwrote`](Self::overwrote). Native transfers (`add_native`) fill it from
    /// `TransferDest::overwrote`, and the streaming route (across file systems, `add_streaming`)
    /// from [`ItemOutcomeKind::Landed`] (merging into an existing folder, [Overwrite] of a
    /// top-level file, #2532). Items that missed the shell's completion notification and were
    /// presumed "transferred" are also treated as overwritten, on the safe side, and are listed
    /// here (`AssumeTransferred` of `build_outcomes`) — even a newly created item may be excluded
    /// from the undo targets, but it never tips toward deleting the user's things.
    ///
    /// The readers are the split for redoing a copy (`split_copy`) and the split for Undo / Redo of
    /// a move (`split_move`) — the side where an item listed here landed is the user's existing
    /// item, so it is not moved into the undo targets.
    pub overwritten: Vec<PathBuf>,
    /// Whether a move produced the intermediate state "copied but the source also remains" (#544
    /// Phase 2). Sources remain for items that the source deletion did not remove and for items
    /// that were converted and written out (`Converted`, #1874). When true, the completed items
    /// are not a complete move (the source remains), so an Undo that returns dest to the source
    /// would collide with the existing source. It is used to suppress the reversible Move record —
    /// read on both the success and the failure route (#2543).
    ///
    /// The breakdown is held per item by [`retained_sources`](Self::retained_sources), and this
    /// mark is equivalent to that not being empty (the job sets both only through
    /// `mark_sources_retained`).
    pub move_source_retained: bool,
    /// **Whether one or more entities were moved by this operation** (#1757 / #1784). Set by the
    /// delete job and the restore job.
    ///
    /// Its role is separated from [`items`](Self::items) — that one is the **material for
    /// restoring** (the captured path inside the Recycle Bin), and this one is **whether there was
    /// an actual change**. If one slot served both, a delete without material would be read as
    /// "nothing happened" (the same pattern as #1720, which puts success and results in the same
    /// slot). There are two kinds of deletes without material:
    ///
    /// - Permanent deletion (#862) … no path inside the Recycle Bin is ever produced
    /// - Sending to the Recycle Bin on a file system that does not support capture (clouds, etc.)
    ///   … `delete_items` returns `Ok(Vec::new())`
    ///
    /// Even for a failed job, if this is set, an `Opaque` is pushed onto the history to prevent an
    /// immediately following `Z` from undoing the unrelated operation before it. An operation that
    /// cannot be taken back is exactly the one that must not let the history be jumped over (the
    /// pillar of #541 / #1758).
    ///
    /// **The reason it does not get a delete-specific name is that two operations need the mark**
    /// (#1784). Restore from the Recycle Bin (`RESTORE_ITEMS`) uses the same slot — for that one,
    /// conversely, **success is not a proxy for an actual change**, so only the mark serves as
    /// evidence (the `undelete` verb returns `Ok` even when the Recycle Bin is empty or the
    /// conflict dialog is canceled). The decision rule is placed in exactly one place,
    /// `UndoController::has_mutation_evidence`.
    ///
    /// A transfer (copy/move) carries here **only the actual changes that are not in `items`**
    /// (#2633) — what an item that failed or was interrupted midway left at the destination (the
    /// `wrote` of [`ItemOutcomeKind::Failed`]). It does not go into an undoable record, but the
    /// `ForwardTransfer` arm of `apply_completion` reads it as an actual change alongside `items` /
    /// `overwrote` / `move_source_retained` and discards the Redo series. It does not express the
    /// same thing as `items` twice, so even with completed items this may not be set. For the
    /// completion notification of a transfer without a history context, an `Opaque` is pushed via
    /// `UndoController::has_mutation_evidence` (the same treatment as a successful transfer.
    /// Today's submission points all register a context, so this is not taken).
    pub changed_any: bool,
    /// The access rights **before adjustment** of items whose access rights were adjusted (#1583).
    /// Only the move job fills it.
    ///
    /// A move re-attaches the same object, so the adjusted permissions do not come back with the
    /// reverse operation (the restoring transfer) — an operation that was supposed to be undone
    /// leaves "the private folder's block still lifted". `OperationRecord::Move` brings back the
    /// values noted here and passes them to the restoring transfer of Undo as
    /// [`AclAction::Restore`](crate::domain::acl::AclAction::Restore) to write them back.
    ///
    /// A copy does not fill it — Undo sends the destination itself to the Recycle Bin, so the
    /// adjustment disappears with it.
    pub acl_snapshots: Vec<crate::domain::acl::AclSnapshot>,
    /// In a transfer with descent aggregation (#1984), the placement of each item the job handled
    /// (#2033). **The key is the source path** (the same value as `src` of [`items`](Self::items)).
    /// Empty for a transfer that contains no descent instruction.
    ///
    /// The recording side (`build_transfer_record`) copies **both** the restore location of Undo
    /// and the forward placement of Redo from here. It replaces the approach of deriving them by
    /// splitting the spelling of the result path, so that file systems where the split result is
    /// not the real name (percent-encoded URL clouds) and file systems that cannot be split at all
    /// (flat ids) are handled by the same route.
    ///
    /// **Only the transfer job fills it** (both copy and move). Undo of a copy sends the
    /// destination to the Recycle Bin, so it needs no restore location, but **Redo needs the
    /// forward placement** — because the files after expansion cannot be looked up by the placement
    /// at submission (whose key is the folder before expansion).
    pub descended_placements: std::collections::HashMap<
        std::path::PathBuf,
        crate::domain::file_system::DescendedPlacement,
    >,
    /// The landing of each item underneath, noted while a cross-file-system transfer descends
    /// (#2531). **The key is the boundary path of the source of the top-level item** (`src` of
    /// [`items`](Self::items)).
    ///
    /// Only the cross-file-system route of a transfer (`add_streaming`) fills it, for `Copied` /
    /// `Converted` items (`Skipped` / `Failed` are not put in — the destination's tree does not
    /// correspond to the source; that of a `CopiedPartial` is in
    /// [`partly_arrived`](Self::partly_arrived), and that of an item that landed on an existing one in
    /// [`merged_arrivals`](Self::merged_arrivals)). `Converted` is put in so that a copy carries over
    /// the tags underneath. Whether a move left the source is expressed per item by
    /// [`retained_sources`](Self::retained_sources). It has content only when the source or the
    /// destination is an ID-based file system; between path-based file systems the children that
    /// landed under another name are in [`renamed_below`](Self::renamed_below) instead.
    ///
    /// The key is only the boundary path for the same reason as
    /// [`descended_placements`](Self::descended_placements) — a flat-ID source is unique by ID, and
    /// the return (path-based → ID-based) arises from the record of a single file system.
    ///
    /// The readers are tag following (`TagFollowPlan::resolve`) and the re-pointing of landings for
    /// Undo/Redo.
    pub descendant_items: std::collections::HashMap<PathBuf, Vec<DescendantLanding>>,
    /// The sources of top-level items whose source remained in a move (the same value as `src` of
    /// [`items`](Self::items)). `Converted` (does not delete the source) and items that the source
    /// deletion did not remove (#2543). Empty for a copy.
    ///
    /// [`move_source_retained`](Self::move_source_retained) is equivalent to this not being empty,
    /// and the job sets both only through `mark_sources_retained` (no route sets only one of them).
    ///
    /// **The key is the pair `(source file system, boundary path)`** (the same reason as
    /// [`item_src_fs`](Self::item_src_fs) of #2073 — if the same path of different connection
    /// targets is handled at once in a cross-aggregation list, the path alone would make even the
    /// side that disappeared count as retained). Use
    /// [`is_source_retained`](Self::is_source_retained) to look it up.
    ///
    /// The reader is tag following (`TagFollowPlan::resolve`), which copies, without moving, the
    /// top and the items underneath of the item in question.
    pub retained_sources: Vec<(SourceFs, PathBuf)>,
    /// The **source file system** of each item of [`items`](Self::items) (#2073). **Same order and
    /// same count** as `items`.
    ///
    /// The boundary path of a source has no file system, so if **the same path of different
    /// connection targets** (`sftp://host-a/home/a.txt` and `sftp://host-b/home/a.txt` are both
    /// `/home/a.txt`) is handled at once in a cross-aggregation list (`tag://{id}` / `pinned://`),
    /// the items cannot be told apart by the path alone. The job bundles and processes items per
    /// source file system (`group_transfer_items`), so the file system of that group is copied
    /// here.
    ///
    /// **The only reader is tag following (`TagFollowPlan::resolve`).** The Undo foundation tips a
    /// transfer across multiple file systems to `Opaque` (`PendingTransfer::src_fs == None`), so
    /// the matching of `items` runs only for a single file system, i.e. when the boundary path is
    /// unique. Only transfers (copy / move) and duplicate fill it; other operations leave it empty.
    pub item_src_fs: Vec<SourceFs>,
    /// The source file system of each item of [`deleted_paths`](Self::deleted_paths) (#2073).
    /// **Same order and same count** as `deleted_paths`. The reason and the readers are the same as
    /// for [`item_src_fs`](Self::item_src_fs). Only the delete job fills it.
    pub deleted_src_fs: Vec<SourceFs>,
    /// Notes about the identity of links (#2369). Only the link creation job fills `identities`.
    /// `settled` is written by the Undo job (`UndoLinksJob`).
    pub links: LinkUndoFacts,
    /// **Top-level items that can be said for certain to have disappeared** (#1764). Only the
    /// delete job fills it.
    ///
    /// Whereas [`changed_any`](Self::changed_any) only says that "something was lost", this one
    /// says **which**. There are two consumers:
    ///
    /// - The history (`build_delete_record`) … makes a record of only the results. Even for a file
    ///   system that has no material (path inside the Recycle Bin), having this saves going back to
    ///   "all submitted items".
    /// - Tag following (`TagFollowPlan::Forget`) … drops only the assignments of the items that
    ///   disappeared. Betting on every item having succeeded and dropping them all would **silently
    ///   delete only the tags although the entity exists**.
    ///
    /// **Being conservative** is the role of this slot. What disappeared but cannot be named is
    /// picked up by [`changed_any`](Self::changed_any), so when in doubt, do not list it here.
    pub deleted_paths: Vec<PathBuf>,
    /// `(original path, local path of the set-aside destination)` of top-level items set aside in
    /// the Virtual Trash (#1434). Only the delete job fills it. The slot is separate from
    /// [`items`](Self::items) (paths inside the shell's Recycle Bin) because the way to restore
    /// differs — that one is `undelete`, this one is a restoring transfer from the set-aside
    /// destination. If mixed into the same slot, it could not be told per item which of the two
    /// kinds of material a record of a single delete holds.
    pub virtual_trashed: Vec<(PathBuf, PathBuf)>,
    /// The (local) file system of the set-aside destination of [`virtual_trashed`](Self::virtual_trashed).
    /// `Some` only for a delete that set items aside. Undo restores from this file system — even
    /// after the Virtual Trash is turned off in settings, what was already set aside must still be
    /// restorable, so it is not derived from the policy at the time of undoing.
    pub virtual_trash_fs: Option<SourceFs>,
    /// Items that were confirmed absent in restoring from the Recycle Bin (the `restore_trashed`
    /// route of `RestoreItemsJob`, #2712). They cannot be restored, so they are dropped from the
    /// record (if not dropped, the same record would sit on the Undo stack and `Z` could no longer
    /// reach older history).
    pub trash_gone: Vec<PathBuf>,
    /// Source folders that the cleanup of a move (#2029) actually removed. Only the move job fills
    /// it (folders removed by the cleanup of descent aggregation / lift). Empty for other
    /// operations. The reader is tag following (#2784).
    pub removed_sources: Vec<RemovedSource>,
    /// Intermediate folders that the move job confirmed / created under the destination with
    /// `ensure_dest_subdir`. The key is the list of relative segments from the destination `dest`
    /// (each prefix), and the value is the boundary path of the actual folder (a newly recreated ID
    /// on ID-based file systems). The reader is the tag re-attachment for Undo of a move (#2784).
    /// Empty except for the move job.
    pub ensured_dirs: std::collections::HashMap<Vec<String>, PathBuf>,
    /// The `(source FS, boundary path)` of the items of a transfer (copy / move) that did **not
    /// arrive** (#3403). Not only top-level items: the leaves underneath go in too. For a merged
    /// folder (`overwritten`) the shell reports the folder as one carried item, so without this the
    /// tags of the skipped or failed children would move along. The kinds that go in are Skipped /
    /// SameNameInTransfer / Failed / NotAttempted / Unknown (Unknown leans to the safe side, not
    /// tagging someone else's file, the same idea as `AssumeTransferred`); the `Verify*` kinds and
    /// NotVerified arrived, so they stay out. The reader is the tag follow-up. Only the transfer
    /// jobs (CopyJob / MoveJob) fill it; it is empty for other operations.
    pub unarrived: Vec<UnarrivedItem>,
    /// The folders on the sending side that tell names apart by case, among those whose children
    /// this transfer reported one by one: the colliding folders it opened, and the folders above
    /// each of [`descendant_items`](Self::descendant_items) (#3401). The reader is tag following,
    /// which must not take the tag of an `A.txt` that was not carried — skipped, canceled before
    /// its turn, or gone — for that of the carried `a.txt`. The rows of
    /// [`unarrived`](Self::unarrived) cannot tell: a cancellation makes none, nor does a file that
    /// was already gone. Only the sending side counts: where that folder ignores case, `A.txt` is
    /// the recorded `a.txt` under a new spelling, whatever the arriving folder does. Decided by the
    /// job, before a move removes the folders.
    pub exact_sent_dirs: std::collections::HashSet<PathBuf>,
    /// Where the children carried out of each opened folder arrived (#3401): the source folder, and
    /// the real names of the folders from below the job's destination down to the arriving one. An
    /// existing folder can be spelled in another case than both the record and the source, and a tag
    /// is looked up by the spelling that the list shows. The reader is tag following.
    pub arrived_names: std::collections::HashMap<PathBuf, Vec<String>>,
    /// The top-level folders that arrived only in part, because something below was skipped (#3444),
    /// or failed or was canceled (#3449).
    /// They are not in [`items`](Self::items): they cannot be undone, and a move keeps their source.
    /// Only the streaming route fills it. The reader is tag following, which copies the tags of what
    /// arrived.
    pub partly_arrived: Vec<PartialArrival>,
    /// What arrived below the items that landed on an existing one
    /// ([`overwritten`](Self::overwritten); #3446). The reader is tag following, which moves or copies
    /// only the tags of what is in it. An item that is not here has nothing below it (a server-side
    /// move of MEGA, which replaces only files).
    pub merged_arrivals: Vec<MergedArrival>,
    /// Key = the source of a top-level item of [`items`](Self::items) that was created anew and
    /// arrived completely between path-based file systems. Value = only the children that landed
    /// under another name than at the source, because two items of the transfer met (#3451);
    /// everything else below arrived under its own name.
    pub renamed_below: std::collections::HashMap<PathBuf, Vec<DescendantLanding>>,
    /// The paths the submitter asked to be probed ([`CopyJob::probe_sources`],
    /// [`MoveJob::probe_sources`], [`DuplicateJob::probe_sources`], [`RenameJob::probe_sources`],
    /// [`BatchRenameJob::probe_sources`]) that were certainly absent from their source file system
    /// before the transfer (#3461, #3465, #3466, #3467, #3471, #3476). A source
    /// that was gone from the start leaves no row on any route, so it is not in
    /// [`unarrived`](Self::unarrived). The reader is the tag follow-up of a copy or a duplicate and
    /// of their Redo, which must not tag a key that has no file in the folder it created, and that
    /// of a move or a rename and of their Undo / Redo, which must also leave the key at the sending
    /// side (not below a folder renamed only in case, where the old path leads to the new one). A probe
    /// that failed (unknown) is not recorded. Each has the products that hold it all the same,
    /// because it was restored while the job ran.
    pub gone_sources: Vec<GoneSource>,
}

/// What arrived below one item that landed on an existing one ([`TransferUndoInfo::merged_arrivals`],
/// #3446).
#[derive(Debug, Clone)]
pub struct MergedArrival {
    /// The source file system of the item. The same path can be sent from two connections at once.
    pub fs: SourceFs,
    pub src: PathBuf,
    /// Whether everything below it arrived under its own name without being noted
    /// ([`crate::domain::file_system::MergedArrivals::whole`]).
    pub whole: bool,
    pub descendants: Vec<DescendantLanding>,
}

/// A top-level folder that arrived only in part ([`TransferUndoInfo::partly_arrived`], #3444).
#[derive(Debug, Clone)]
pub struct PartialArrival {
    /// The source file system of the folder.
    pub fs: SourceFs,
    pub src: PathBuf,
    pub dest: PathBuf,
    /// Whether the folder was at the destination before ([`ItemOutcomeKind::CopiedPartial`]).
    pub merged: bool,
    /// Whether everything that arrived below it is in [`descendants`](Self::descendants). It is not
    /// between path-based file systems if the folder did not merge: then there is nothing at the
    /// destination but what was carried, under the names of the source except for the pairs that are in
    /// the list (two names that differ only in case can meet there), and
    /// [`TransferUndoInfo::unarrived`] tells the rest.
    pub paired: bool,
    /// What arrived below it: all of it if [`paired`](Self::paired), else only what has another name.
    pub descendants: Vec<DescendantLanding>,
}

/// One item of a transfer that did not arrive ([`TransferUndoInfo::unarrived`], #3403).
#[derive(Debug, Clone)]
pub struct UnarrivedItem {
    /// The source file system of the item.
    pub fs: SourceFs,
    /// The boundary path of the item on [`fs`](Self::fs).
    pub path: PathBuf,
    /// One flag per component of [`path`](Self::path) (`Path::components`): whether the folder
    /// holding that component tells names apart by case (a case-sensitive NTFS folder, a server
    /// that distinguishes case; `FileSystem::name_equivalence_in`, #3386). There, `A.txt` and
    /// `a.txt` — or the folders `Box` and `box` above a file — are two items, and skipping one must
    /// not hold back the tags of the other, so that component is matched as spelled. Elsewhere the
    /// shell reports the entity's spelling and a tag key may keep another one, so case is folded;
    /// a missing flag also folds. Decided by the job, which may touch the file system, not by tag
    /// following on the UI thread.
    pub exact_components: Vec<bool>,
}

/// A source that was gone before the transfer ([`TransferUndoInfo::gone_sources`], #3461).
#[derive(Debug, Clone)]
pub struct GoneSource {
    pub item: UnarrivedItem,
    /// The destinations of the items of the results that hold it, because it was restored in time for
    /// them (PR #3472 review). One source can be sent to several, as in a numbered duplicate, and be
    /// restored between two of them.
    pub arrived_in: Vec<PathBuf>,
}

impl GoneSource {
    /// Whether the item of the results that landed at `dest` does not hold this source.
    pub fn is_missing_in(&self, dest: &std::path::Path) -> bool {
        !self.arrived_in.iter().any(|at| at == dest)
    }
}

/// [`TransferUndoInfo::merged_arrivals`] by source. An overwritten file has an entry too, so a search
/// through the list for each of 10,000 items would hold up the UI thread.
pub struct MergedIndex<'a>(std::collections::HashMap<&'a std::path::Path, Vec<&'a MergedArrival>>);

impl<'a> MergedIndex<'a> {
    fn new(arrivals: &'a [MergedArrival]) -> Self {
        let mut by_src = std::collections::HashMap::<_, Vec<_>>::new();
        for merged in arrivals {
            by_src.entry(merged.src.as_path()).or_default().push(merged);
        }
        Self(by_src)
    }

    /// What arrived below the item `src` of `fs` that landed on an existing one.
    pub fn of(&self, fs: &dyn FileSystem, src: &std::path::Path) -> Option<&'a MergedArrival> {
        self.0
            .get(src)?
            .iter()
            .copied()
            .find(|m| crate::domain::file_system::is_same_filesystem(m.fs.0.as_ref(), fs))
    }

    /// The same where all the items come from one file system (an Undo / Redo).
    pub fn at(&self, src: &std::path::Path) -> Option<&'a MergedArrival> {
        self.0.get(src)?.first().copied()
    }
}

impl TransferUndoInfo {
    /// The pairs noted below the items of [`items`](Self::items), by the source of the item: all of
    /// them ([`descendant_items`](Self::descendant_items)) or the renamed ones
    /// ([`renamed_below`](Self::renamed_below), #3451). An item is in at most one of the two. The
    /// reader is the record of a copy, whose Redo finds a child by where it landed before.
    pub fn landings_below(&self) -> std::collections::HashMap<PathBuf, Vec<DescendantLanding>> {
        let mut all = self.descendant_items.clone();
        for (src, renamed) in &self.renamed_below {
            all.entry(src.clone()).or_insert_with(|| renamed.clone());
        }
        all
    }

    pub fn merged_index(&self) -> MergedIndex<'_> {
        MergedIndex::new(&self.merged_arrivals)
    }

    /// Whether the boundary path `src` of the source file system `fs` is a top-level item whose
    /// source remained in a move ([`retained_sources`](Self::retained_sources)).
    ///
    /// The reader is tag following. The identity of file systems is decided by
    /// [`is_same_filesystem`](crate::domain::file_system::is_same_filesystem) (the address of the
    /// `Arc`; delegating wrappers are stripped).
    pub fn is_source_retained(&self, fs: &dyn FileSystem, src: &std::path::Path) -> bool {
        self.retained_sources.iter().any(|(retained_fs, p)| {
            p == src && crate::domain::file_system::is_same_filesystem(retained_fs.0.as_ref(), fs)
        })
    }
}

pub trait FileOperationNotifier: Send + Sync {
    fn notify_progress(&self, job_id: JobId, info: crate::domain::file_system::ProgressInfo);
    /// `transfer_undo` is `Some` only for jobs that carry results (copy/move, delete, create,
    /// duplicate, link, bulk change, rename and the like — those where the job filled
    /// `ctx.transfer_undo`). Otherwise it is `None`. A single rename is `Some` only when the file
    /// system knows the actual destination (#2353).
    fn notify_complete(
        &self,
        job_id: JobId,
        op_type: usize,
        result: Result<(), AppError>,
        transfer_undo: Option<TransferUndoInfo>,
        // The list of items that were not transferred (#1904). **`Some` only when there is
        // something to report** — the receiving side uses `Some` as the signal to "show the list".
        transfer_report: Option<TransferReport>,
        // The job's `log_subjects()` (#1449). `None` for jobs that do not record.
        subjects: Option<crate::application::operation_log::OperationSubjects>,
    );
}

/// Notifies the UI thread from a worker thread that the directory enumeration of the list view
/// has completed.
///
/// `FileOperationNotifier::notify_complete` is fixed to `Result<(), AppError>` and cannot carry a
/// `Vec<FileItem>`, so there is a separate route dedicated to `ListDirectoryJob`.
pub trait ListDirectoryNotifier: Send + Sync {
    fn notify_list_complete(&self, completion: ListDirCompletion);

    /// Notifies the UI progressively of batches that arrive in the middle of an enumeration scan
    /// (#533). It is used to show rows in a huge directory without waiting for the whole scan to
    /// complete. Completion is finalized separately by `notify_list_complete`. The default is a
    /// no-op (partial display is an optional optimization).
    fn notify_list_partial(&self, _partial: ListDirPartial) {}
}

/// The payload of `AppMessage::ListDirComplete`.
///
/// The receiving side (UI thread) matches the target tab by `pane_index` and `job_id`, and
/// applies `Navigator::commit_navigation` and drawing only to the matching tab (when
/// `Tab.in_flight_listing != Some(job_id)`, it is discarded as a stale result).
pub struct ListDirCompletion {
    pub job_id: JobId,
    pub pane_index: usize,
    /// The requested path at submission (for logging and as an aid to the address bar). The final
    /// confirmed path goes in `result`.
    pub path: crate::domain::virtual_path::VirtualPath,
    pub result: Result<crate::application::navigator::PreparedListing, AppError>,
}

/// The payload of `AppMessage::ListDirPartial` (#533).
///
/// The receiving side (UI thread) matches the target tab by `pane_index` and `job_id`, and draws
/// batches progressively only on the active visible tab (when
/// `Tab.in_flight_listing != Some(job_id)`, it is discarded as a stale / canceled result).
/// Finalization is done separately by `ListDirCompletion`.
pub struct ListDirPartial {
    pub job_id: JobId,
    pub pane_index: usize,
    pub items: Vec<crate::domain::FileItem>,
    /// `Some` only for the first batch. Information for the UI side to call
    /// `Navigator::begin_navigation` on arrival and fix `current_path` to the destination before
    /// the enumeration completes (#557).
    pub nav: Option<crate::application::navigator::NavCommit>,
}

/// A no-op `ListDirectoryNotifier` for tests / headless use. It is used by `JobManager::new` and
/// also when building a `WindowServices` for tests that have no UI.
pub struct NoopListDirectoryNotifier;
impl ListDirectoryNotifier for NoopListDirectoryNotifier {
    fn notify_list_complete(&self, _completion: ListDirCompletion) {}
}

/// Notifies the UI thread from a worker thread that the child expansion of the tree view has
/// completed.
///
/// `FileOperationNotifier::notify_complete` is fixed to `Result<(), AppError>` and cannot carry a
/// `Vec<FileItem>`, so there is a separate route dedicated to `TreeExpansionJob`.
pub trait TreeExpansionNotifier: Send + Sync {
    fn notify_tree_expansion_complete(&self, completion: TreeExpansionCompletion);
}

/// The requester of the child folder enumeration job (`TreeExpansionJob`).
///
/// The processing "read child folders asynchronously, only one level" is exactly the same shape
/// for tree expansion and for the chevron flyout of the breadcrumb (#825), so the job type, lane
/// and notification route are shared, and **only the destination of the result** is distinguished
/// by this enum. The receiving side (`app_messages`) branches here.
///
/// The reason for not distinguishing by a sentinel value (a negative `h_item` or the like) is that
/// the meaning of the value would become an implicit agreement between the caller and the
/// receiver, and changing only one side would go unnoticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpansionTarget {
    /// A node of the tree view. The value is the presentation layer's node handle (an opaque
    /// isize).
    TreeNode(isize),
    /// The chevron flyout of the breadcrumb (#825). Which request it is, is identified by
    /// `job_id`, so no additional information is needed here.
    BreadcrumbFlyout,
    /// Looking for the neighboring folder when the preview's stepping reaches the edge of a folder
    /// (#1408).
    ///
    /// What is enumerated is **the parent of the folder we are in now**, and the result is not
    /// drawn to a pane — it is read only to decide "which folder is next". As with the flyout
    /// (#825), which request it is, is identified by `job_id`, so no additional information is
    /// needed here (the destination tab is noted by the requesting side).
    PreviewSibling,
    /// Subfolder completion while editing a path in the address bar (#1377). What is enumerated is
    /// **the parent of the segment being typed**, and the result is sent to the candidate dropdown.
    /// As with the flyout, which request it is, is identified by `job_id` (the spelling of the
    /// parent to match against is noted by the requesting side).
    PathCompletion,
    /// Subfolder completion of the input field of the move-destination / destination dialog
    /// (#2317). What is enumerated is the same as [`PathCompletion`](Self::PathCompletion), but
    /// the result is forwarded not to the state of the main window but to **the dialog that is
    /// modal**. The spelling of the parent to match against the destination dialog is held by the
    /// main window's note (`dialog_path_completion`) paired with `job_id`.
    DialogPathCompletion,
    /// The child folders of a submenu of the cascading destination menu (#1359). The result is put
    /// into the popup's receiving box. Which node it is for is held by the main window's note
    /// (`cascade_dest`) paired with `job_id`.
    CascadeDestMenu,
}

/// The payload of `AppMessage::TreeExpandComplete`.
///
/// The receiving side (UI thread) dispatches by `target` to the destination; for a tree, it
/// identifies the target tree item from `h_item` and reflects the result only when
/// `tree_view_state.in_flight_expansions[h_item] == job_id` (stale expansion requests are
/// discarded). The flyout likewise discards stale results by matching `job_id`.
pub struct TreeExpansionCompletion {
    pub job_id: JobId,
    pub target: ExpansionTarget,
    pub result: Result<Vec<crate::domain::file_system::FileItem>, AppError>,
}

/// A no-op `TreeExpansionNotifier` for tests / headless use.
pub struct NoopTreeExpansionNotifier;
impl TreeExpansionNotifier for NoopTreeExpansionNotifier {
    fn notify_tree_expansion_complete(&self, _completion: TreeExpansionCompletion) {}
}

/// Notifies the UI thread from a worker thread that a visible-range role resolution job
/// (`RoleResolveJob`) has completed.
///
/// It is notified once per item × role. The receiving side updates the corresponding index of the
/// target view (LV/TV).
pub trait RoleResolvedNotifier: Send + Sync {
    fn notify_role_resolved(&self, payload: RoleResolvedPayload);
}

/// The payload of `AppMessage::RoleResolved`.
pub struct RoleResolvedPayload {
    /// The ID of the job that produced this result. The receiving side matches it against the
    /// in-flight entry of the resolution layer and applies **only the result of the same job**
    /// (#883).
    ///
    /// `(view_id, index, kind)` alone is not enough. If a canceled job is stopped "after passing
    /// the cancellation check and before sending the notification", the notification arrives after
    /// the UI thread has submitted the next job with the same key. Without an ID, the receiving
    /// side accepts it as the result of the new job, applies the old value, and then removes the
    /// in-flight entry, so **the genuine result that arrives later is discarded as stale**. The
    /// icon size change (#883) resubmits the same key right after cancel, so it is the most likely
    /// to fall into this window.
    pub job_id: JobId,
    pub view_id: crate::application::roles_updater::ViewId,
    pub index: usize,
    pub kind: crate::application::roles_updater::RoleKind,
    pub value: crate::application::roles_updater::RoleValue,
}

/// A no-op `RoleResolvedNotifier` for tests / headless use.
pub struct NoopRoleResolvedNotifier;
impl RoleResolvedNotifier for NoopRoleResolvedNotifier {
    fn notify_role_resolved(&self, _payload: RoleResolvedPayload) {}
}

/// Notifies the UI thread from a worker thread that the background job for re-sorting by a column
/// header (`SortJob`, #540 Phase 2b route B) has completed. It has a dedicated route because it
/// carries the computed new display order `order`.
pub trait SortDoneNotifier: Send + Sync {
    fn notify_sort_done(&self, completion: SortDoneCompletion);
}

/// The payload of `AppMessage::SortDone` (#540 Phase 2b route B).
///
/// The receiving side (UI thread) identifies the target tab by `view_id`, and applies `order`
/// only when `in_flight_sort == Some(job_id)` and `generation == Tab.sort_generation`. If the
/// generation does not match (the model changed during the sort because of a file-watch diff or
/// the like), it is discarded and a synchronous re-sort is done.
pub struct SortDoneCompletion {
    pub job_id: JobId,
    pub view_id: crate::application::roles_updater::ViewId,
    /// The model generation at submission. Staleness is decided by whether it matches
    /// `Tab.sort_generation` at application time.
    pub generation: u64,
    pub spec: crate::application::item_model::SortSpec,
    /// The computed new display order (a list of source indices).
    pub order: Vec<usize>,
}

/// A no-op `SortDoneNotifier` for tests / headless use.
pub struct NoopSortDoneNotifier;
impl SortDoneNotifier for NoopSortDoneNotifier {
    fn notify_sort_done(&self, _completion: SortDoneCompletion) {}
}

/// Notifies the UI thread from a worker thread that a metadata scan job (`MetadataScanJob`,
/// #1385) has completed. It is called **exactly once, on completion** (if it were handed out in
/// small pieces midway, the list would keep re-sorting during the scan). It is not called for a
/// canceled scan.
pub trait MetadataScanNotifier: Send + Sync {
    fn notify_metadata_scanned(&self, completion: MetadataScanCompletion);
}

/// The scan result for one item.
pub struct MetadataScanResult {
    /// The stable ID of the list model (source index).
    pub stable_id: usize,
    /// The modification time at the moment the scan was submitted. It is compared with the value
    /// on the model at application time, and used to avoid putting an old value on an item that
    /// was updated during the scan.
    pub modified: Option<std::time::SystemTime>,
    /// The path of the item at the moment the scan was submitted. It is compared with the path on
    /// the model at application time, and used to avoid putting the result of the old path on an
    /// item that was renamed during the scan (a rename keeps both the stable ID and the
    /// modification time, so the modification time alone cannot tell them apart).
    pub source_path: std::path::PathBuf,
    /// The value that was read. `None` means "has no metadata / could not be read" (treated as
    /// scanned).
    pub metadata: Option<Arc<crate::domain::item_metadata::ItemMetadata>>,
}

/// The payload of `AppMessage::MetadataScanned` (#1385). The receiving side identifies the tab by
/// `view_id` and applies it only when `Tab.metadata_scan == Some(job_id)`.
pub struct MetadataScanCompletion {
    pub job_id: JobId,
    pub view_id: crate::application::roles_updater::ViewId,
    pub results: Vec<MetadataScanResult>,
}

/// A no-op `MetadataScanNotifier` for tests / headless use.
pub struct NoopMetadataScanNotifier;
impl MetadataScanNotifier for NoopMetadataScanNotifier {
    fn notify_metadata_scanned(&self, _completion: MetadataScanCompletion) {}
}

/// Notifies the UI thread from a worker thread that a preview generation job (`PreviewJob`, #795)
/// has completed.
///
/// A dedicated route that carries the generated result (image / text / handler / meta) via
/// `WM_APP`. The receiving side compares the generation of `target` with the current selection
/// and discards stale results.
pub trait PreviewReadyNotifier: Send + Sync {
    fn notify_preview_ready(&self, payload: PreviewReadyPayload);
}

/// The payload of a preview generation result (#795).
///
/// The receiving side (UI thread) adopts `result` only when `target` matches the current selection
/// generation, and redraws the host HWND. `job_id` can be used to match against the in-flight ID
/// the UI side kept at submission.
pub struct PreviewReadyPayload {
    pub job_id: JobId,
    pub target: crate::application::preview::PreviewTarget,
    pub result: crate::application::preview::PreviewResult,
}

/// A no-op `PreviewReadyNotifier` for tests / headless use.
pub struct NoopPreviewReadyNotifier;
impl PreviewReadyNotifier for NoopPreviewReadyNotifier {
    fn notify_preview_ready(&self, _payload: PreviewReadyPayload) {}
}

/// Notifies the UI thread that the metadata reading job of the Details tab (`InfoMetadataJob`,
/// #1507) has completed. It is not called for a canceled job. As with `MetadataScanNotifier`, it
/// is not passed when constructing `JobManager` but passed at each submission.
pub trait InfoMetadataNotifier: Send + Sync {
    fn notify_info_metadata(&self, payload: InfoMetadataPayload);
}

/// The metadata reading result of the Details tab (#1507). The receiving side adopts it only when
/// `target` matches the current generation.
pub struct InfoMetadataPayload {
    pub job_id: JobId,
    pub target: crate::application::preview::PreviewTarget,
    /// The value that was read. `None` means "has no metadata / could not be read" (treated as a
    /// finished read).
    pub metadata: Option<crate::domain::item_metadata::ItemMetadata>,
    /// It could not be read because another program has the file open for writing (#3384).
    pub in_use: bool,
}

/// A no-op `InfoMetadataNotifier` for tests / headless use.
pub struct NoopInfoMetadataNotifier;
impl InfoMetadataNotifier for NoopInfoMetadataNotifier {
    fn notify_info_metadata(&self, _payload: InfoMetadataPayload) {}
}

/// Notifies the UI thread of the link information of the Details tab (`InfoLinksJob`, #3373). It is
/// not called for a canceled job. It is passed at each submission, as `InfoMetadataNotifier` is.
pub trait InfoLinksNotifier: Send + Sync {
    fn notify_info_links(&self, payload: InfoLinksPayload);
}

/// The link information of the Details tab (#3373), with the named streams (#3374). The receiving
/// side adopts it only when `target` matches the current generation.
#[derive(Debug)]
pub struct InfoLinksPayload {
    pub job_id: JobId,
    pub target: crate::application::preview::PreviewTarget,
    /// `None` means the item has neither links nor named streams, or it could not be read.
    pub info: Option<crate::domain::link::LinkInfo>,
    /// `false` while the target of the link is still being checked; another payload follows.
    pub finished: bool,
}

/// A no-op `InfoLinksNotifier` for tests / headless use.
pub struct NoopInfoLinksNotifier;
impl InfoLinksNotifier for NoopInfoLinksNotifier {
    fn notify_info_links(&self, _payload: InfoLinksPayload) {}
}

/// Notifies the UI thread from a worker thread that a shortcut resolution job
/// (`ShortcutResolveJob`, #1054) has completed.
///
/// Checking that the target actually exists can block for a long time on an unresponsive network
/// share, so it is not done on the UI thread. The result is put on this route via `WM_APP`, and
/// the UI side dispatches it to navigation / notification.
pub trait ShortcutResolvedNotifier: Send + Sync {
    fn notify_shortcut_resolved(&self, payload: ShortcutResolvedPayload);
}

/// The payload of a shortcut resolution result (#1054).
///
/// Two identifiers are used to decide staleness on receipt. `job_id` is for matching against the
/// in-flight ID the UI side kept. `view_id` is **the tab it was submitted from**; without it, if
/// the tab is switched or closed before the resolution completes, the result would be applied to a
/// different tab of the same pane (a tab switch is `refresh_pane()` = `NavKind::Replace`, so it is
/// not a target of navigation-side cancellation).
pub struct ShortcutResolvedPayload {
    pub job_id: JobId,
    pub pane_index: usize,
    pub view_id: crate::application::roles_updater::ViewId,
    /// The link file (`.lnk` / `.url`) or symbolic link (#2879) whose resolution was requested.
    /// When falling back to the conventional route, what becomes the execution target is **this
    /// file itself**, not the resolved path.
    pub link_path: PathBuf,
    /// The display name of the link file. The conventional route needs it to dispatch to a cloud
    /// Office URI / browser URL (on a file system whose path is an opaque ID, the real name cannot
    /// be recovered from `link_path`, #1062).
    pub link_name: String,
    /// For the resolution of a symbolic link (#2879), the row of the list at submission. When the
    /// target turns out to be a folder, the UI side sends this row to the same entry point as a
    /// folder row. `None` for the resolution of a link file.
    pub symlink_item: Option<crate::domain::FileItem>,
    pub target: crate::domain::shortcut::ShortcutTarget,
}

/// A no-op `ShortcutResolvedNotifier` for tests / headless use.
pub struct NoopShortcutResolvedNotifier;
impl ShortcutResolvedNotifier for NoopShortcutResolvedNotifier {
    fn notify_shortcut_resolved(&self, _payload: ShortcutResolvedPayload) {}
}

/// Notifies the UI thread from a worker thread that a unique-name resolution job for duplicates
/// (`DuplicateNameResolveJob`, #1087) has completed.
///
/// The check (`exists` / `resolve_existing`) becomes a synchronous HTTP call on cloud file
/// systems, and the more duplicates of the same name there are, the more round trips. Running it
/// on the UI thread would freeze the window until the input dialog appears, and on an
/// unresponsive server it would not return until the timeout. The result is put on this route via
/// `WM_APP`, and the UI side opens the input dialog after receiving it.
pub trait DuplicateNameResolvedNotifier: Send + Sync {
    fn notify_duplicate_name_resolved(&self, payload: DuplicateNameResolvedPayload);
}

/// One entry of "which item to duplicate under which name" (#1427).
///
/// From the resolution of unique names ([`DuplicateNameResolveJob`]) through the duplicate job
/// ([`DuplicateJob`]) to the Undo record (`OperationRecord::Duplicate`), it **flows in the same
/// shape**. If each of the 3 layers built its own pair, omissions such as only the display name
/// being dropped / only the new name being dropped would arise at each layer boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateItem {
    /// The path of the item being duplicated (in file-system boundary form).
    pub source: PathBuf,
    /// The display name of the item being duplicated. Used for the input dialog's "unchanged"
    /// check and for reporting leftovers (`source.file_name()` becomes the file_id on flat-ID
    /// clouds).
    pub display_name: String,
    /// The resolved unique name. For a single duplicate it becomes the initial value of the input
    /// dialog; for multiple duplicates it is the generated name as is.
    pub new_name: String,
    /// The destination folder of the duplicate. **Held per item** — a duplicate from search results
    /// has a different parent folder for each item (#2261). In a normal view, all items in the
    /// batch hold the same value (the pane's current folder). When passing it to the file system,
    /// it is lowered to boundary form with [`VirtualPath::fs_boundary_path`].
    pub dest_dir: crate::domain::virtual_path::VirtualPath,
}

/// The payload of the unique-name resolution result for duplicates (#1087).
///
/// The staleness check has the same 2 stages (`job_id` / `view_id`) as the `.lnk` resolution
/// ([`ShortcutResolvedPayload`]). The `fs` used for the resolution is carried as is so that, even
/// if the active pane has moved elsewhere by the time of completion, the duplicate is thrown
/// **to the place it was submitted from** (looking it up again on the receiving side could throw
/// it to a different file system). The destination of the duplicate is held per item by
/// `DuplicateItem::dest_dir` (#2261).
pub struct DuplicateNameResolvedPayload {
    pub job_id: JobId,
    pub pane_index: usize,
    /// The tab it was submitted from. The receiving side compares it with the current active tab
    /// to decide staleness.
    pub view_id: crate::application::roles_updater::ViewId,
    /// The items to duplicate and the resolved names. Same order and same count as the request
    /// (#1427).
    pub items: Vec<DuplicateItem>,
    /// The file system to which the duplicate source and each item's `dest_dir` belong.
    pub fs: Arc<dyn FileSystem>,
    /// `Some` for the resolution result of a numbered series (#2677). The dialog that asked for the
    /// name and the number of duplicates doubled as the approval, so the receiving side submits it
    /// without adding a confirmation and without subjecting it to the staleness decision
    /// (`job_id` / `view_id`). The content is the list of the submission origin at approval time
    /// ([`DuplicateSeries::listing`]).
    pub approved_listing: Option<crate::domain::virtual_path::VirtualPath>,
}

/// A no-op `DuplicateNameResolvedNotifier` for tests / headless use.
pub struct NoopDuplicateNameResolvedNotifier;
impl DuplicateNameResolvedNotifier for NoopDuplicateNameResolvedNotifier {
    fn notify_duplicate_name_resolved(&self, _payload: DuplicateNameResolvedPayload) {}
}

/// Notifies the UI thread from a worker thread of the intermediate progress and completion of the
/// folder size calculation job (`FolderSizeJob`, #39).
///
/// **It carries not only completion but also intermediate progress on the same route.** A scan can
/// take tens of seconds, so if nothing is shown until it finishes, the user cannot even tell that
/// it was pressed. The generic progress route (`FileOpProgress` → progress dialog) is not used
/// because a dialog should not be opened for every press of an on-demand operation that is pressed
/// casually (`FOLDER_SIZE` is `Dedicated`).
pub trait FolderSizeNotifier: Send + Sync {
    fn notify_folder_size(&self, payload: FolderSizeUpdate);
}

/// The phase of the folder size calculation (#39).
///
/// The point is to distinguish an interruption from [`Finished`](Self::Finished). If they were not
/// distinguished and the partial total were shown as the final value, **the result of a cancel
/// would be displayed with the look of a "correct number" that is smaller than the real one**.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderSizePhase {
    /// Intermediate progress during the scan.
    Running,
    /// All targets have been measured. `collected` holds the result for each target.
    Finished,
    /// Interrupted. `totals` covers only the targets that were measured and is not the final value.
    Cancelled,
}

/// The notification payload of the folder size calculation (#39).
///
/// `job_id` alone is enough to decide staleness. The UI side holds only one in-flight `JobId`, and
/// on every move or re-request it `request_cancel`s the old one and replaces it, so notifications
/// that do not match can be discarded.
pub struct FolderSizeUpdate {
    pub job_id: JobId,
    /// The totals fixed so far ([`FolderSizePhase::Running`] also includes the intermediate
    /// progress of the target being scanned).
    pub totals: crate::application::folder_size::FolderSizeTotals,
    pub phase: FolderSizePhase,
}

/// A no-op `FolderSizeNotifier` for tests / headless use.
pub struct NoopFolderSizeNotifier;
impl FolderSizeNotifier for NoopFolderSizeNotifier {
    fn notify_folder_size(&self, _payload: FolderSizeUpdate) {}
}

type CancellationTokenStore =
    Arc<std::sync::Mutex<HashMap<JobId, Arc<std::sync::atomic::AtomicBool>>>>;

/// A struct that manages the cancellation token corresponding to one job (`JobId`).
///
/// The token is registered in the store when the job is submitted (`submit`), and this guard, on
/// the executing thread, obtains (creating it if absent) and holds the token of that `JobId`, and
/// removes it from the store on Drop. This lets a job waiting in the queue also be canceled with
/// `request_cancel(JobId)`.
struct CancellationGuard {
    store: CancellationTokenStore,
    id: JobId,
    token: Arc<std::sync::atomic::AtomicBool>,
}

impl CancellationGuard {
    fn new(store: &CancellationTokenStore, id: JobId) -> Self {
        let token = if let Ok(mut guard) = store.lock() {
            guard
                .entry(id)
                .or_insert_with(|| Arc::new(std::sync::atomic::AtomicBool::new(false)))
                .clone()
        } else {
            Arc::new(std::sync::atomic::AtomicBool::new(false))
        };
        Self {
            store: store.clone(),
            id,
            token,
        }
    }

    fn token(&self) -> &std::sync::atomic::AtomicBool {
        &self.token
    }
}

impl Drop for CancellationGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.store.lock() {
            guard.remove(&self.id);
        }
    }
}

/// A handle that identifies one job submitted to the backend.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct JobId(u64);

impl JobId {
    /// Converts to the raw value to be put in a Win32 message's `WPARAM` and the like.
    pub fn to_raw(self) -> u64 {
        self.0
    }

    /// Restores a `JobId` from a raw value obtained by `to_raw`.
    pub fn from_raw(value: u64) -> Self {
        JobId(value)
    }
}

/// The state of a **running** job that JobManager tracks.
///
/// The registry is dedicated to tracking running jobs, and the entry of a job that has completed
/// (succeeded / failed / canceled) is removed immediately when `run_job` completes (#450). So the
/// terminal states (`Succeeded` / `Failed` / `Cancelled`) do not remain in the registry, and
/// `job_status()` returns `None` after completion. Whether a job succeeded is notified to the UI
/// via `FileOperationNotifier`, and there is no route to query it through the registry.
///
/// The list of unfinished jobs is obtained with [`JobManager::list_jobs`] (#2018).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum JobStatus {
    Queued,
    Running,
}

/// Everything the registry remembers about one job (#2018).
///
/// The state alone cannot build a row of the list — "what job it is, in which lane, and when it was
/// submitted" is **known only at submission**, so `submit()` writes it here.
///
/// **It holds no display text.** To keep i18n (`fl!`) out of the application layer, the UI side
/// looks up the text from `op_type` (`op_type` is declared by `define_file_ops!` as the single
/// source). The summary of the target ("`report.txt` and 3 others → `D:\backup`") is also the UI
/// side's property, found in `WindowState.ui.pending_op_labels`.
#[derive(Clone, Debug)]
struct JobEntry {
    status: JobStatus,
    lane: JobLane,
    op_type: usize,
    submitted_at: std::time::SystemTime,
}

/// The descriptor of one unfinished job (#2018). Returned by [`JobManager::list_jobs`].
///
/// A completed job disappears from the registry (#450), so what appears here is
/// **either waiting (`Queued`) or running (`Running`)**.
#[derive(Clone, Debug)]
pub struct JobDescriptor {
    pub id: JobId,
    /// Whether it is waiting or running. **Only `JobManager` knows this**; the UI side's
    /// `processing_tasks_count` distinguishes neither the lane nor the state.
    pub status: JobStatus,
    pub lane: JobLane,
    /// The same operation type that is carried in the completion notification (`file_op::*`).
    pub op_type: usize,
    /// The submission time (the moment `submit()` assigned the number).
    pub submitted_at: std::time::SystemTime,
    /// Whether a cancel has been requested (#2019).
    ///
    /// **`status` alone does not show that a cancel was requested.** What [`request_cancel`] sets
    /// is only the token, and the registry entry of a waiting job stays `Queued` — **nothing
    /// changes until a worker picks up that job** (at the start of `run_job` it looks at the token,
    /// and if set, completes as `Cancelled` without running). If a 1-hour transfer is running at the
    /// head, a job for which a cancel was requested sits there as `Queued` for that 1 hour.
    ///
    /// The list looks at this flag and shows "Canceling". Without it, a cancel on a waiting row
    /// would become **a button that does nothing when pressed** (the same way of breaking as #1183;
    /// it actually looked that way in the in-app verification of 2026-09-09). The same holds for a
    /// running job: the flag is set right after the cancel button of the progress dialog is
    /// pressed.
    ///
    /// [`request_cancel`]: JobManager::request_cancel
    pub cancel_requested: bool,
}

type JobRegistry = Arc<std::sync::Mutex<HashMap<JobId, JobEntry>>>;

/// A backend that accepts file operation jobs, hands out a `JobId`, runs them, and tracks their
/// state.
///
/// It has 2 lanes:
/// - `Exclusive`: the dispatcher thread handles one queue in submission order (file operations in
///   general). Only jobs whose resource keys (declared by each job, [`FileJob::resource_keys`])
///   **do not intersect** run side by side, and jobs that intersect are serialized in submission
///   order (#1475; the rule is in [`scheduler`]). Parallelism is chosen in settings
///   ([`set_parallel_transfers`]). The default is off, and then every job is given
///   [`ResourceKey::All`], so it is the same as the FIFO serialization since #445.
/// - `Concurrent`: a thread is spawned per job and they run in parallel (read-type jobs that do
///   not involve a dialog).
///
/// [`set_parallel_transfers`]: JobManager::set_parallel_transfers
pub struct JobManager {
    /// The submission port of the Exclusive lane. **Only `JobManager` holds this sending end** —
    /// when it is dropped, this is the only way for the dispatcher to know "no more submissions
    /// will come".
    sender: Sender<Submission>,
    // Held to manage the lifetime of the dispatcher thread on Drop (the value need not be read)
    _dispatcher_thread: Option<thread::JoinHandle<()>>,
    /// Whether jobs with non-intersecting resource keys run side by side in the Exclusive lane
    /// (#1475). **`submit()` reads it at the moment of submission and bundles it into the
    /// [`Submission`]** — a switch takes effect from the next submission and does not reach back to
    /// jobs already submitted. If it were read on the dispatcher side, work submitted while the
    /// dispatcher was stopped on the key resolution of the previous job would be resolved in the
    /// mode after the switch (PR#2072 review P2).
    parallel_transfers: AtomicBool,
    /// The Virtual Trash policy (#1434). `None` means disabled (deleting from a location without a
    /// Recycle Bin stays permanent). Like [`parallel_transfers`](Self::parallel_transfers), it is
    /// **read at the moment of submission** and bundled into the delete job — a switch takes effect
    /// from the next delete.
    virtual_trash: std::sync::Mutex<Option<crate::domain::virtual_trash::VirtualTrashPolicy>>,
    cancellation_tokens: CancellationTokenStore,
    next_id: AtomicU64,
    registry: JobRegistry,
    // Held to pass to the spawn thread of the Concurrent lane.
    notifier: Arc<dyn FileOperationNotifier>,
    // The destination to which jobs delegate UI such as overwrite conflicts. Held to pass to the
    // Concurrent thread.
    ui_delegate: Arc<dyn JobUiDelegate>,
    // The result notification destination dedicated to ListDirectoryJob. A separate route that
    // carries `Vec<FileItem>` to the UI.
    list_notifier: Arc<dyn ListDirectoryNotifier>,
    // The result notification destination dedicated to TreeExpansionJob. A separate route that
    // carries the children of the tree view to the UI.
    tree_notifier: Arc<dyn TreeExpansionNotifier>,
    // The result notification destination dedicated to RoleResolveJob. A separate route that
    // carries the visible-range icon resolution results to the UI.
    role_notifier: Arc<dyn RoleResolvedNotifier>,
    // The result notification destination dedicated to SortJob. A separate route that carries the
    // new display order of the background sort to the UI (#540 route B).
    sort_notifier: Arc<dyn SortDoneNotifier>,
    // The result notification destination dedicated to PreviewJob. A separate route that carries
    // the generated preview content to the UI (#795).
    preview_notifier: Arc<dyn PreviewReadyNotifier>,
    // The result notification destination dedicated to ShortcutResolveJob. A separate route that
    // carries the target of a `.lnk` to the UI (#1054).
    shortcut_notifier: Arc<dyn ShortcutResolvedNotifier>,
    // The result notification destination dedicated to DuplicateNameResolveJob. A separate route
    // that carries the unique names of duplicates to the UI (#1087).
    duplicate_name_notifier: Arc<dyn DuplicateNameResolvedNotifier>,
    // The notification destination dedicated to FolderSizeJob. A separate route that carries the
    // intermediate progress and totals of the scan to the UI (#39).
    folder_size_notifier: Arc<dyn FolderSizeNotifier>,
    // The custodian of the keys of encrypted archives (#2187). The same `Arc` that was handed to
    // the viewing-side provider. Held to pass to the spawn thread of the Concurrent lane and to
    // the `Dispatcher`.
    archive_password: Arc<crate::application::archive_password::ArchivePassword>,
    // Reuses the hashes of duplicate search for the lifetime of this JobManager (= the window's
    // session) (#2565).
    duplicate_hash_cache: Arc<crate::application::duplicate_finder::DuplicateHashCache>,
}

/// The "transfer behavior" passed when submitting a copy / move. Every one is a **value resolved
/// from settings**, and the default ([`Default`]) is the current behavior in every case.
///
/// The three are bundled because they come from the same place (read `AppConfig` once and
/// resolve), and because the arguments of the submission API would otherwise grow each time one is
/// added. It is assembled by `file_operation_controller::TransferPolicy` (the only place that
/// reads settings).
#[derive(Debug, Clone, Default)]
pub struct TransferBehavior {
    /// The adjustment to apply to the destination's access rights after the transfer (#1583). Only
    /// for Undo of a move (the restoring transfer) does it come not from settings but from the
    /// record ([`AclAction::Restore`](crate::domain::acl::AclAction::Restore)).
    pub acl: crate::domain::acl::AclAction,
    /// Whether to align the modification time of created folders with the source (#1486). A move
    /// within the same volume has the OS re-attach them including the times (measured), so there it
    /// becomes a no-op that only rewrites the same value.
    pub preserve_dir_timestamps: bool,
    /// The default action of unattended mode (#1448). **`None` for the restoring transfer of
    /// Undo** — when there is something at the restore destination, it is because "the operation
    /// to be undone had overwritten it", and handling that existing item silently under an
    /// unattended policy would make the undo a second destruction.
    pub unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
    /// The tolerance for regarding modification times as "the same time" (#1485). Used by the
    /// decision where the overwrite confirmation dialog attaches the "newer" mark. **It follows the
    /// settings even for the restoring transfer of Undo** — this is a display rule and does not
    /// change what is overwritten, so there is no reason to split it by direction.
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// Whether to re-read and compare the source and destination after copying (#1387). Effective
    /// only for copy, and ignored for move.
    pub verify: bool,
}

impl JobManager {
    /// Creates one with the UI delegate and the list/tree/role notification destinations omitted.
    /// For when there is no HWND (tests, headless); on a conflict it always overwrites.
    pub fn new(notifier: Arc<dyn FileOperationNotifier>) -> Self {
        Self::new_with_ui_delegate(
            notifier,
            Arc::new(NoopJobUiDelegate),
            Arc::new(NoopListDirectoryNotifier),
            Arc::new(NoopTreeExpansionNotifier),
            Arc::new(NoopRoleResolvedNotifier),
            Arc::new(NoopSortDoneNotifier),
            Arc::new(NoopPreviewReadyNotifier),
            Arc::new(NoopShortcutResolvedNotifier),
            Arc::new(NoopDuplicateNameResolvedNotifier),
            Arc::new(NoopFolderSizeNotifier),
            // A custodian that nobody looks at is fine because `NoopJobUiDelegate` never answers a
            // key.
            Arc::new(crate::application::archive_password::ArchivePassword::new()),
        )
    }

    /// Creates one by specifying the notification destination, the UI delegate, and the
    /// list/tree/role/sort/preview/shortcut/duplicate-name/folder-size notification destinations.
    /// Production (presentation) uses this one.
    ///
    /// The arguments are just one result notification destination per job kind, and bundling them
    /// would not change the amount of information on the caller's side, so they are left
    /// enumerated.
    ///
    /// `archive_password` is the custodian of the keys of encrypted archives (#2187). Pass **the
    /// same `Arc`** that was handed to the viewing-side provider.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_ui_delegate(
        notifier: Arc<dyn FileOperationNotifier>,
        ui_delegate: Arc<dyn JobUiDelegate>,
        list_notifier: Arc<dyn ListDirectoryNotifier>,
        tree_notifier: Arc<dyn TreeExpansionNotifier>,
        role_notifier: Arc<dyn RoleResolvedNotifier>,
        sort_notifier: Arc<dyn SortDoneNotifier>,
        preview_notifier: Arc<dyn PreviewReadyNotifier>,
        shortcut_notifier: Arc<dyn ShortcutResolvedNotifier>,
        duplicate_name_notifier: Arc<dyn DuplicateNameResolvedNotifier>,
        folder_size_notifier: Arc<dyn FolderSizeNotifier>,
        archive_password: Arc<crate::application::archive_password::ArchivePassword>,
    ) -> Self {
        let (sender, receiver) = unbounded();
        let (done_tx, done_rx) = unbounded();
        let cancellation_tokens: CancellationTokenStore =
            Arc::new(std::sync::Mutex::new(HashMap::new()));
        let registry: JobRegistry = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let dispatcher = Dispatcher {
            submissions: receiver,
            done_rx,
            done_tx,
            notifier: notifier.clone(),
            cancellation_tokens: cancellation_tokens.clone(),
            registry: registry.clone(),
            ui_delegate: ui_delegate.clone(),
            queue: VecDeque::new(),
            running: Vec::new(),
            archive_password: archive_password.clone(),
        };
        let thread_handle = thread::spawn(move || dispatcher.run());

        Self {
            sender,
            _dispatcher_thread: Some(thread_handle),
            parallel_transfers: AtomicBool::new(false),
            virtual_trash: std::sync::Mutex::new(None),
            cancellation_tokens,
            next_id: AtomicU64::new(1),
            registry,
            notifier,
            ui_delegate,
            list_notifier,
            tree_notifier,
            role_notifier,
            sort_notifier,
            preview_notifier,
            shortcut_notifier,
            duplicate_name_notifier,
            folder_size_notifier,
            archive_password,
            duplicate_hash_cache: Arc::new(
                crate::application::duplicate_finder::DuplicateHashCache::new(),
            ),
        }
    }

    /// Whether jobs with non-intersecting resource keys run side by side in the Exclusive lane
    /// (#1475).
    ///
    /// The presentation side feeds in the setting value at startup and when settings change. **The
    /// default is off** — the storage medium is not detected automatically (for an HDD, head-seek
    /// contention makes serial faster, and for an SSD parallel is faster, but on NAS and virtual
    /// drives "could not be obtained" and "none" of the seek penalty cannot be told apart), so only
    /// users in an environment known to be faster choose it.
    pub fn set_parallel_transfers(&self, enabled: bool) {
        self.parallel_transfers.store(enabled, Ordering::Relaxed);
    }

    /// Replaces the Virtual Trash policy (#1434). The presentation side feeds it in at startup and
    /// when settings change. `None` disables it.
    pub fn set_virtual_trash(
        &self,
        policy: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
    ) {
        *self.virtual_trash.lock().unwrap_or_else(|e| e.into_inner()) = policy;
    }

    /// The current value of [`set_virtual_trash`](Self::set_virtual_trash).
    pub fn virtual_trash(&self) -> Option<crate::domain::virtual_trash::VirtualTrashPolicy> {
        self.virtual_trash
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The current value of [`set_parallel_transfers`](Self::set_parallel_transfers).
    pub fn parallel_transfers(&self) -> bool {
        self.parallel_transfers.load(Ordering::Relaxed)
    }

    /// Cancels the job with the specified `JobId`. Both running and queued jobs are targets.
    pub fn request_cancel(&self, id: JobId) {
        if let Ok(tokens) = self.cancellation_tokens.lock()
            && let Some(token) = tokens.get(&id)
        {
            token.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Returns the current state of a running job. `None` for an unknown `JobId` or for a job that
    /// has already completed and been removed from the registry (#450). Whether a job succeeded is
    /// notified via `FileOperationNotifier`.
    pub fn job_status(&self, id: JobId) -> Option<JobStatus> {
        self.registry
            .lock()
            .ok()
            .and_then(|r| r.get(&id).map(|e| e.status.clone()))
    }

    /// The `JobId` that will be assigned next (#1536). It serves as a marker for asking
    /// [`has_pending_since`] about jobs submitted from this point on.
    ///
    /// [`has_pending_since`]: Self::has_pending_since
    pub fn next_job_id(&self) -> JobId {
        JobId(self.next_id.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Whether any job numbered at or after `since` remains unfinished (waiting or running)
    /// (#1536).
    ///
    /// The kind does not matter — `Dedicated` jobs that carry their result in a dedicated message
    /// (such as the resolution of duplicate names) are counted too. They do not go through the UI
    /// side's bookkeeping (the processing count), so this is the only place they are visible.
    /// Removal from the registry comes before the completion notification
    /// ([`run_job`](Self::run_job)), so by the time this becomes false, both the result message and
    /// the completion notification have already been posted.
    pub fn has_pending_since(&self, since: JobId) -> bool {
        self.registry
            .lock()
            .map(|reg| reg.keys().any(|id| id.0 >= since.0))
            .unwrap_or(false)
    }

    /// Submits an arbitrary job from a test (#1536; a job whose completion can be held back makes
    /// an "unfinished" state).
    #[cfg(test)]
    pub(crate) fn submit_for_test(&self, job: Box<dyn FileJob>) -> JobId {
        self.submit(job)
    }

    /// Returns the unfinished jobs (both waiting and running) in **submission order** (#2018).
    ///
    /// A completed job disappears from the registry (#450), so it does not appear here. The order
    /// is ascending `JobId` — numbering is monotonic, so it matches submission order, and it is
    /// **deterministic even for 2 jobs submitted at the same time** (ordering by `submitted_at`
    /// would make the order jitter depending on the resolution of the system clock).
    ///
    /// If the lock is poisoned, it returns empty (the same manner as `job_status()`). The list
    /// merely looks temporarily empty, and a panic is not propagated to take down the UI thread.
    ///
    /// **Do not nest the 2 locks.** Read the registry and release it before reading
    /// `cancellation_tokens`. Both `submit()` and `run_job` take these two in sequence (not
    /// nested), so nesting them only here would add one more ordering convention in a single place.
    pub fn list_jobs(&self) -> Vec<JobDescriptor> {
        let mut jobs: Vec<JobDescriptor> = {
            let Ok(reg) = self.registry.lock() else {
                return Vec::new();
            };
            reg.iter()
                .map(|(id, entry)| JobDescriptor {
                    id: *id,
                    status: entry.status.clone(),
                    lane: entry.lane,
                    op_type: entry.op_type,
                    submitted_at: entry.submitted_at,
                    // Filled in below. Do not go for the token while holding the registry lock.
                    cancel_requested: false,
                })
                .collect()
        };
        if let Ok(tokens) = self.cancellation_tokens.lock() {
            for job in &mut jobs {
                job.cancel_requested = tokens
                    .get(&job.id)
                    .is_some_and(|t| t.load(std::sync::atomic::Ordering::Relaxed));
            }
        }
        jobs.sort_by_key(|d| d.id.to_raw());
        jobs
    }

    /// Numbers the job, hands it to execution according to its lane, and returns the `JobId`.
    ///
    /// The cancellation token is registered at submission, so a job waiting in the queue can also
    /// be canceled with `request_cancel(JobId)`.
    fn submit(&self, job: Box<dyn FileJob>) -> JobId {
        let id = JobId(
            self.next_id
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        // The material for the descriptor can be obtained **only here** (#2018). After this, the
        // job body is handed to a channel or a spawned thread, and there is no way to peek inside
        // the `Box<dyn FileJob>` later.
        let lane = job.lane();
        if let Ok(mut reg) = self.registry.lock() {
            reg.insert(
                id,
                JobEntry {
                    status: JobStatus::Queued,
                    lane,
                    op_type: job.op_type(),
                    submitted_at: std::time::SystemTime::now(),
                },
            );
        }
        if let Ok(mut tokens) = self.cancellation_tokens.lock() {
            tokens.insert(id, Arc::new(std::sync::atomic::AtomicBool::new(false)));
        }

        match lane {
            JobLane::Exclusive => {
                let _ = self.sender.send(Submission {
                    id,
                    job,
                    parallel: self.parallel_transfers(),
                });
            }
            JobLane::Concurrent => {
                let notifier = self.notifier.clone();
                let tokens = self.cancellation_tokens.clone();
                let registry = self.registry.clone();
                let ui = self.ui_delegate.clone();
                let archive_password = self.archive_password.clone();
                thread::spawn(move || {
                    let _com = ComScope::new();
                    Self::run_job(
                        id,
                        job,
                        &notifier,
                        &tokens,
                        &registry,
                        &ui,
                        &archive_password,
                    );
                });
            }
        }
        id
    }

    /// Submits a job that creates a folder. `parent_path` is the file-system boundary path of the
    /// **parent**, and `name` is the name of the folder to create (#1855). They are not passed
    /// concatenated because flat-id file systems cannot recover the parent id from the spelling —
    /// Google Drive allows `/` and `\` in names, so concatenating `a/b` would split into the name
    /// `b` and a parent id that does not exist.
    pub fn request_create_dir(
        &self,
        parent_path: PathBuf,
        name: String,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(CreateDirJob {
            parent_path,
            name,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// Submits a job that creates multiple hierarchical paths at once (#1365). Each item of
    /// `entries` is a list of segments from `parent_path`; levels that already exist are used as
    /// is, and only missing levels are created. The result is written to `outcome` (read when the
    /// completion notification is received).
    pub fn request_create_dirs(
        &self,
        parent_path: PathBuf,
        entries: Vec<Vec<String>>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        outcome: Arc<std::sync::Mutex<CreateDirsOutcome>>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(CreateDirsJob {
            parent_path,
            entries,
            fs,
            hwnd: hwnd.map(|h| h.0),
            outcome,
        })))
    }

    /// Submits a job that creates an empty file. `base_name` is the **base name**, and if the same
    /// name already exists, the job side (the worker thread) resolves it by appending `(2)`,
    /// `(3)` … (#1079).
    ///
    /// The point is that the resolution of a unique name is not done on the UI thread. On cloud
    /// file systems the check becomes a synchronous HTTP call, and SharePoint makes multiple round
    /// trips per check, so the UI used to freeze. The actual path that was generated is returned to
    /// the UI in the completion notification (`TransferUndoInfo`), where the Undo record is
    /// finalized (#541).
    pub fn request_create_file(
        &self,
        parent_path: PathBuf,
        base_name: String,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(CreateFileJob {
            parent_path,
            base_name,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// Submits a job that creates a file from a shell "New" template (#884). The generated path has
    /// already been made unique by the caller (to make the Undo target deterministic, as with
    /// `request_create_file`).
    pub fn request_create_from_template(
        &self,
        template: crate::domain::shell_new::ShellNewTemplate,
        dest: PathBuf,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(CreateFromTemplateJob { template, dest })))
    }

    /// Submits a job that creates files in bulk from a template with a list of already-fixed names
    /// (#2678). The result is written to `outcome` (read when the completion notification is
    /// received). If `names` is empty, nothing is submitted.
    pub fn request_create_files_from_template(
        &self,
        template: crate::domain::shell_new::ShellNewTemplate,
        parent: PathBuf,
        names: Vec<String>,
        outcome: Arc<std::sync::Mutex<CreateFilesOutcome>>,
    ) -> Option<JobId> {
        if names.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CreateFilesFromTemplateJob {
            template,
            parent,
            names,
            outcome,
        })))
    }

    /// Submits a shortcut (`.lnk`) creation job (#590). `items` is `(link target, full .lnk path)`.
    /// The generated paths have already been made unique by the caller (to identify the Undo
    /// target deterministically).
    pub fn request_create_shortcuts(&self, items: Vec<(PathBuf, PathBuf)>) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CreateShortcutsJob { items })))
    }

    /// Submits a link creation job (#1342). `items` is `(source path, display name, source file
    /// system)`, and if `dest_name` is `Some`, the link is placed under that name (used to
    /// reproduce the name that Redo recorded). A same-name conflict at the destination is handled
    /// by the `ConflictResolver` inside the job. If empty, nothing is submitted.
    pub fn request_create_links(
        &self,
        items: Vec<TransferSource>,
        dest_dir: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        mode: crate::domain::link::LinkMode,
        unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
        timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CreateLinksJob {
            items,
            dest_dir,
            dest_fs,
            mode,
            unattended,
            timestamp_tolerance,
            failure_recorded_for_undo: true,
        })))
    }

    /// Submits the Redo of link creation (#1342). The content is the same as
    /// [`request_create_links`], but the results of a failed run do not go into the Undo history (a
    /// failed Redo only returns the record to the redo side;
    /// `undo_controller::split_history_outcome`), so a link left over after rollback is not
    /// announced as "can be removed with Undo" (#2365, PR#2378 review P2).
    ///
    /// Unattended mode is not applied (the same reason as the restoring transfer; #1448).
    ///
    /// [`request_create_links`]: Self::request_create_links
    pub fn request_redo_create_links(
        &self,
        items: Vec<TransferSource>,
        dest_dir: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        mode: crate::domain::link::LinkMode,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CreateLinksJob {
            items,
            dest_dir,
            dest_fs,
            mode,
            unattended: None,
            timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance::default(),
            failure_recorded_for_undo: false,
        })))
    }

    /// Submits a single rename that asks about no tagged file. A command of the user goes through
    /// [`request_rename_probing`](Self::request_rename_probing), or the tags of gone files move (#3476).
    pub fn request_rename(
        &self,
        target: PathBuf,
        new_name: String,
        intent: crate::domain::file_system::RenameIntent,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        self.request_rename_probing(target, new_name, Vec::new(), intent, fs, hwnd)
    }

    /// [`request_rename`](Self::request_rename) of a folder with tagged files below it (#3476): the
    /// job asks before the rename which of `probe_sources` are gone, for example to the Recycle Bin,
    /// and puts the certainly absent ones in [`TransferUndoInfo::gone_sources`]. Each names `target`
    /// as its [`SourceProbe::item`].
    pub fn request_rename_probing(
        &self,
        target: PathBuf,
        new_name: String,
        probe_sources: Vec<SourceProbe>,
        intent: crate::domain::file_system::RenameIntent,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(RenameJob {
            target,
            new_name,
            probe_sources,
            intent,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// Submits a batch rename job (#934, parent #43). `plan` is what the caller (#935) computed
    /// with [`batch_rename::build_plan`]. If there are 0 execution targets (`Ok`), nothing is
    /// submitted. Asks about no tagged file, see [`request_rename`](Self::request_rename).
    pub fn request_batch_rename(
        &self,
        plan: crate::application::batch_rename::RenamePlan,
        intent: crate::domain::file_system::RenameIntent,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        self.request_batch_rename_probing(plan, Vec::new(), intent, fs, hwnd)
    }

    /// [`request_batch_rename`](Self::request_batch_rename) with the tagged files below the items to
    /// ask about, as [`request_rename_probing`](Self::request_rename_probing) (#3476). Each names the
    /// old path of its item.
    pub fn request_batch_rename_probing(
        &self,
        plan: crate::application::batch_rename::RenamePlan,
        probe_sources: Vec<SourceProbe>,
        intent: crate::domain::file_system::RenameIntent,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if !plan.has_applicable() {
            return None;
        }
        Some(self.submit(Box::new(BatchRenameJob {
            plan,
            probe_sources,
            intent,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// Changes the attributes of multiple targets in bulk (#939). Each of `entries` is `(path,
    /// attribute value, mask)`. Only the bits of `mask` take the attribute value, and the rest keep
    /// the actual attributes at the time of application (#1464). If empty, no job is started and
    /// `None` is returned.
    pub fn request_change_attributes(
        &self,
        entries: Vec<(PathBuf, u32, u32)>,
        fs: Arc<dyn FileSystem>,
    ) -> Option<JobId> {
        if entries.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(ChangeAttributesJob { entries, fs })))
    }

    /// Submits a delete (send to the Recycle Bin). `items` carries the source file system per item
    /// (#1757) — a single selection in a cross-aggregation list (`tag://{id}`, #1318) can span
    /// local and cloud.
    ///
    /// **Callers with a single file system use the same entry point too** (wrap with
    /// [`TransferSource::all_from`]). If a separate "single file system" version were kept, it
    /// would become unclear which routes had not been resolved per item.
    ///
    /// **It does not go through the Virtual Trash (#1434).** What goes through here are deletes the
    /// user did not choose as "delete", such as deleting the product of Undo or deleting the source
    /// of a move to the outside; setting them aside would stop the undo or the move itself at the
    /// limit, and would hold the content that was already carried over twice. The user's delete is
    /// [`request_delete_items_to_virtual_trash`](Self::request_delete_items_to_virtual_trash).
    pub fn request_delete_items(
        &self,
        items: Vec<TransferSource>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        self.submit_delete(items, hwnd, false, None)
    }

    /// Submits a normal delete chosen by the user (#1434). If `policy` is `Some`, items on a
    /// storage location without a Recycle Bin are set aside in the Virtual Trash. If `None`, it is
    /// the same as [`request_delete_items`](Self::request_delete_items). The caller decides the
    /// policy — redo (`Y`) is rebuilt from the set-aside destination in the record, so it is not
    /// necessarily the setting at the time of submission ([`virtual_trash`](Self::virtual_trash)).
    pub fn request_delete_items_to_virtual_trash(
        &self,
        items: Vec<TransferSource>,
        hwnd: Option<WindowHandle>,
        policy: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
    ) -> Option<JobId> {
        self.submit_delete(items, hwnd, false, policy)
    }

    /// Submits a permanent delete that does not go through the Recycle Bin (#862). Not a target of
    /// Undo.
    pub fn request_delete_items_permanently(
        &self,
        items: Vec<TransferSource>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        self.submit_delete(items, hwnd, true, None)
    }

    fn submit_delete(
        &self,
        items: Vec<TransferSource>,
        hwnd: Option<WindowHandle>,
        permanent: bool,
        virtual_trash: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(DeleteJob {
            items,
            hwnd: hwnd.map(|h| h.0),
            permanent,
            virtual_trash,
        })))
    }

    /// Submits a restore from the Virtual Trash (the Undo of delete; #1434). `items` is
    /// `(original path, set-aside destination)`, and `shell_paths` is the path inside the Recycle
    /// Bin of items that the same delete sent to the shell's Recycle Bin. If both are empty,
    /// nothing is submitted and `None` is returned.
    pub fn request_restore_virtual_trash(
        &self,
        items: Vec<(PathBuf, PathBuf)>,
        shell_paths: Vec<PathBuf>,
        fs: Arc<dyn FileSystem>,
        local_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if items.is_empty() && shell_paths.is_empty() {
            return None;
        }
        Some(
            self.submit(Box::new(virtual_trash_jobs::RestoreVirtualTrashJob {
                items,
                fs,
                local_fs,
                shell_paths,
                hwnd: hwnd.map(|h| h.0),
            })),
        )
    }

    /// Submits a job that permanently deletes what was set aside in the Virtual Trash (#2714).
    /// `targets` are items inside a set-aside unit or the folder of a set-aside unit. If it
    /// includes anything outside `root`, the job fails without deleting anything. If empty, nothing
    /// is submitted and `None` is returned.
    pub fn request_discard_virtual_trash(
        &self,
        targets: Vec<PathBuf>,
        root: PathBuf,
        local_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if targets.is_empty() {
            return None;
        }
        Some(
            self.submit(Box::new(virtual_trash_jobs::DiscardVirtualTrashJob {
                root,
                local_fs,
                targets,
                hwnd: hwnd.map(|h| h.0),
            })),
        )
    }

    /// Submits the Undo of link creation (sends the created links to the Recycle Bin) (#2369).
    ///
    /// Each item is `(path of the link, the note taken right after creation)`. If there is a note,
    /// the job matches it against the current item and sends only those confirmed to be the same
    /// item (items that were replaced by a different item, and items that cannot be queried, are
    /// not deleted). Items without a note are sent without matching. The matching is done on the
    /// job side, so queries such as SMB do not block the UI thread. If empty, nothing is submitted
    /// and `None` is returned.
    pub fn request_undo_create_links(
        &self,
        items: Vec<(PathBuf, Option<crate::domain::link::LinkIdentity>)>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(UndoLinksJob {
            items,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// Submits a job that restores items sent to the Recycle Bin to their original paths (the Undo
    /// of Delete; #541).
    pub fn request_restore_items(
        &self,
        paths: Vec<PathBuf>,
        origins: Vec<PathBuf>,
        names: Option<Vec<String>>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if paths.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(RestoreItemsJob {
            paths,
            origins,
            names,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// Submits a job that restores all items of the Recycle Bin to their original paths (#1326).
    ///
    /// The target is the content of the Recycle Bin at execution time, so whether it is empty is
    /// not checked at submission (there is no early return equivalent to the `paths.is_empty()` of
    /// [`request_restore_items`](Self::request_restore_items)).
    pub fn request_restore_all_items(
        &self,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> JobId {
        self.submit(Box::new(RestoreAllItemsJob {
            fs,
            hwnd: hwnd.map(|h| h.0),
        }))
    }

    /// Submits a copy. `items` **carries the source file system per item** (#1644).
    ///
    /// Callers whose items are all from the same file system build it with
    /// [`TransferSource::all_from`]. A selection that mixes file systems, such as a synthetic list
    /// (`pinned://`), can be passed as is, and [`CopyJob`] regroups it per file system and runs it.
    ///
    /// `behavior` is the transfer behavior ([`TransferBehavior`]). The submitter passes values
    /// resolved from settings — the job layer does not hold `AppConfig`, and the interpretation of
    /// the spelling is held in one place by the `AppConfig`-side gateway.
    pub fn request_copy_items(
        &self,
        items: Vec<TransferSource>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        behavior: TransferBehavior,
    ) -> Option<JobId> {
        self.submit_copy(items, Vec::new(), dst, dest_fs, hwnd, behavior)
    }

    /// [`request_copy_items`](Self::request_copy_items) that also asks the job to probe sources
    /// (#3461). A copy the user starts (#3466) and the Redo of a copy use it, and so must any
    /// submission whose tags are followed: without the probes, the tag of a file that is in the
    /// Recycle Bin goes to the destination. Each of `probe_sources` names its owner among `items`
    /// explicitly ([`SourceProbe::item`]); the job asks that item's file system whether the path
    /// exists before the transfer, and records the certainly absent ones in
    /// [`TransferUndoInfo::gone_sources`].
    pub fn request_copy_items_probing(
        &self,
        items: Vec<TransferSource>,
        probe_sources: Vec<SourceProbe>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        behavior: TransferBehavior,
    ) -> Option<JobId> {
        self.submit_copy(items, probe_sources, dst, dest_fs, hwnd, behavior)
    }

    /// The submission shared by [`request_copy_items`](Self::request_copy_items) and
    /// [`request_copy_items_probing`](Self::request_copy_items_probing).
    fn submit_copy(
        &self,
        items: Vec<TransferSource>,
        probe_sources: Vec<SourceProbe>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        behavior: TransferBehavior,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        let TransferBehavior {
            acl,
            preserve_dir_timestamps,
            unattended,
            timestamp_tolerance,
            verify,
        } = behavior;
        Some(self.submit(Box::new(CopyJob {
            items,
            probe_sources,
            dest: dst,
            dest_fs,
            hwnd: hwnd.map(|h| h.0),
            acl,
            preserve_dir_timestamps,
            unattended,
            timestamp_tolerance,
            verify,
        })))
    }

    /// Submits a move. The convention for `items` is the same as
    /// [`request_copy_items`](Self::request_copy_items).
    ///
    /// `behavior.acl` is the value resolved from settings for a forward move, and
    /// [`AclAction::Restore`](crate::domain::acl::AclAction::Restore) for the restoring transfer of
    /// Undo.
    pub fn request_move_items(
        &self,
        items: Vec<TransferSource>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        behavior: TransferBehavior,
    ) -> Option<JobId> {
        self.submit_move(items, Vec::new(), dst, dest_fs, hwnd, behavior)
    }

    /// [`request_move_items`](Self::request_move_items) that also asks the job to probe sources, as
    /// [`request_copy_items_probing`](Self::request_copy_items_probing) does. A first move (#3471)
    /// and its Undo and Redo (#3467) use it: without the probes, the tag of a file that is in the
    /// Recycle Bin leaves the key it would be restored to.
    pub fn request_move_items_probing(
        &self,
        items: Vec<TransferSource>,
        probe_sources: Vec<SourceProbe>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        behavior: TransferBehavior,
    ) -> Option<JobId> {
        self.submit_move(items, probe_sources, dst, dest_fs, hwnd, behavior)
    }

    /// The submission shared by [`request_move_items`](Self::request_move_items) and
    /// [`request_move_items_probing`](Self::request_move_items_probing).
    fn submit_move(
        &self,
        items: Vec<TransferSource>,
        probe_sources: Vec<SourceProbe>,
        dst: PathBuf,
        dest_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        behavior: TransferBehavior,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        let TransferBehavior {
            acl,
            preserve_dir_timestamps,
            unattended,
            timestamp_tolerance,
            verify,
        } = behavior;
        Some(self.submit(Box::new(MoveJob {
            items,
            probe_sources,
            dest: dst,
            dest_fs,
            hwnd: hwnd.map(|h| h.0),
            acl,
            preserve_dir_timestamps,
            unattended,
            timestamp_tolerance,
            verify,
        })))
    }

    /// Submits a duplicate (extended to multiple items in #1427). If the targets are empty, nothing
    /// is submitted — if the job completed without touching a single item, only the progress dialog
    /// and a re-enumeration would happen and an empty record would be pushed onto the history.
    ///
    /// `acl` is a value resolved from **the same setting as copy** (#1583). The duplicate is also a
    /// newly created object, and the inheritance block being lifted is the same as for copy.
    pub fn request_duplicate_items(
        &self,
        items: Vec<DuplicateItem>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        acl: crate::domain::acl::AclAction,
    ) -> Option<JobId> {
        self.submit_duplicate(items, Vec::new(), fs, hwnd, acl)
    }

    /// [`request_duplicate_items`](Self::request_duplicate_items) that also asks the job to probe
    /// sources (#3465). A duplicate the user starts (#3466) and its Redo use it, for the same
    /// reason as [`request_copy_items_probing`](Self::request_copy_items_probing). Each of
    /// `probe_sources` names its owner among `items` explicitly ([`SourceProbe::item`] is an item's
    /// `source`); the job asks `fs` whether the path exists before duplicating, and records the
    /// certainly absent ones in [`TransferUndoInfo::gone_sources`].
    pub fn request_duplicate_items_probing(
        &self,
        items: Vec<DuplicateItem>,
        probe_sources: Vec<SourceProbe>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        acl: crate::domain::acl::AclAction,
    ) -> Option<JobId> {
        self.submit_duplicate(items, probe_sources, fs, hwnd, acl)
    }

    /// The submission shared by [`request_duplicate_items`](Self::request_duplicate_items) and
    /// [`request_duplicate_items_probing`](Self::request_duplicate_items_probing).
    fn submit_duplicate(
        &self,
        items: Vec<DuplicateItem>,
        probe_sources: Vec<SourceProbe>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        acl: crate::domain::acl::AclAction,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(DuplicateJob {
            items,
            probe_sources,
            fs,
            hwnd: hwnd.map(|h| h.0),
            acl,
        })))
    }

    pub fn request_compress_items(
        &self,
        srcs: Vec<PathBuf>,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        _dest_fs: Arc<dyn FileSystem>,
        options: CompressOptions,
    ) -> Option<JobId> {
        if srcs.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CompressJob {
            srcs,
            src_fs,
            dest: dst,
            options,
        })))
    }

    pub fn request_extract_items(
        &self,
        src: PathBuf,
        src_fs: Arc<dyn FileSystem>,
        dst: PathBuf,
        _dest_fs: Arc<dyn FileSystem>,
        options: crate::domain::archive_format::ExtractOptions,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(ExtractJob {
            src,
            src_fs,
            dest: dst,
            options,
        })))
    }

    /// Splits the selected file into parts of `part_size` bytes each (#868).
    ///
    /// The parts are created in `dest_dir` as `base_name.001`, `.002`, …. `size_display` is the
    /// spelling of the size the user typed, and is used in the error text when there are too many
    /// parts.
    #[allow(clippy::too_many_arguments)]
    pub fn request_split_file(
        &self,
        src: PathBuf,
        fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        base_name: String,
        total_bytes: u64,
        part_size: u64,
        size_display: String,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(SplitFileJob {
            src,
            fs,
            dest_dir,
            base_name,
            total_bytes,
            part_size,
            size_display,
        })))
    }

    /// Joins the numbered series (from `.001`) with the same base name as `selected_part` into
    /// `out_name` (#868).
    pub fn request_join_files(
        &self,
        selected_part: String,
        fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        out_name: String,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(JoinFilesJob {
            selected_part,
            fs,
            dest_dir,
            out_name,
        })))
    }

    /// Changes the timestamps of multiple targets in bulk (#939). Each of `entries` is `(path, time
    /// to set)`. Each `FileTimestamps` sets only the kinds that are `Some` and leaves `None` as
    /// is. If empty, no job is started and `None` is returned.
    ///
    /// `names` are the display names in the same order as `entries`. On cloud flat-ID paths
    /// `file_name` becomes the ID, so the submitting side carries them (#2672).
    pub fn request_update_timestamps(
        &self,
        entries: Vec<(PathBuf, FileTimestamps)>,
        names: Vec<String>,
        fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
    ) -> Option<JobId> {
        if entries.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(UpdateTimestampsJob {
            entries,
            names,
            fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// Submits a job that deletes the `Zone.Identifier` (Mark of the Web) of the selected items in
    /// bulk (#1373).
    ///
    /// `roots` are the targets the submitting side took from the selection (files and folders may
    /// be mixed). `removed` is the output slot for the number of streams actually deleted; it is
    /// not carried in the completion notification, so the UI side keeps it at submission (the same
    /// shape as `collected` of `ApplyViewPropsJob`).
    pub fn request_unblock_items(
        &self,
        roots: Vec<PathBuf>,
        fs: Arc<dyn FileSystem>,
        removed: Arc<std::sync::atomic::AtomicUsize>,
    ) -> Option<JobId> {
        if roots.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(UnblockJob { roots, fs, removed })))
    }

    /// Submits the directory enumeration of the list view to the Concurrent lane.
    ///
    /// `req` is what was obtained on the UI thread from `Navigator::prepare_*`. The completion
    /// result is notified to the UI thread as `AppMessage::ListDirComplete` via
    /// `list_notifier.notify_list_complete`. A stale navigation request can be interrupted with
    /// `request_cancel`.
    pub fn request_list_directory(
        &self,
        req: crate::application::navigator::NavigationRequest,
        pane_index: usize,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(ListDirectoryJob {
            req,
            pane_index,
            list_notifier: self.list_notifier.clone(),
        })))
    }

    /// Submits the standard directory enumeration of child folders to the Concurrent lane.
    ///
    /// The destination (a tree node / the breadcrumb flyout) is decided by `target`. The completion
    /// result is notified to the UI thread as `AppMessage::TreeExpandComplete` via
    /// `tree_notifier.notify_tree_expansion_complete`. A stale request can be interrupted with
    /// `request_cancel`.
    pub fn request_tree_expansion(
        &self,
        fs: Arc<dyn FileSystem>,
        path: PathBuf,
        target: ExpansionTarget,
        visibility: crate::application::visibility_filter::VisibilityFilter,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(TreeExpansionJob::new_for_directory(
            fs,
            path,
            target,
            self.tree_notifier.clone(),
            visibility,
        ))))
    }

    /// Submits a custom child expansion of the tree view to the Concurrent lane. Arbitrary logic
    /// (such as OAuth acquisition for the OneDrive root + dynamic construction of labels) is run
    /// inside the `producer` closure, which returns a `Vec<FileItem>`. The completion notification
    /// route is the same as `request_tree_expansion`.
    pub fn request_tree_expansion_custom(
        &self,
        target: ExpansionTarget,
        producer: TreeExpansionProducer,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(TreeExpansionJob::new_custom(
            target,
            producer,
            self.tree_notifier.clone(),
        ))))
    }

    /// Submits the resolution of 1 item × 1 role to the Concurrent lane.
    ///
    /// Completion is notified to the UI via `role_notifier.notify_role_resolved` →
    /// `AppMessage::RoleResolved`. A request that scrolled out of range can be interrupted with
    /// `request_cancel`.
    pub fn request_role_resolve(
        &self,
        view_id: crate::application::roles_updater::ViewId,
        item: crate::application::roles_updater::RoleItem,
        kind: crate::application::roles_updater::RoleKind,
        resolver: Arc<dyn crate::application::roles_updater::RoleResolver>,
    ) -> JobId {
        self.submit(Box::new(RoleResolveJob {
            view_id,
            item,
            kind,
            resolver,
            role_notifier: self.role_notifier.clone(),
        }))
    }

    /// Submits a full metadata scan to the Concurrent lane (#1385).
    ///
    /// `resolver` is the resolution backend of `RoleKind::Metadata` (the same one as the
    /// visible-range resolution). The result arrives exactly once, on completion, via
    /// `notifier.notify_metadata_scanned` → `AppMessage::MetadataScanned`. Unlike other jobs, the
    /// notification destination is passed per call (so the arguments of `new_with_ui_delegate` are
    /// not increased).
    pub fn request_metadata_scan(
        &self,
        view_id: crate::application::roles_updater::ViewId,
        targets: Vec<MetadataScanTarget>,
        resolver: Arc<dyn crate::application::roles_updater::RoleResolver>,
        notifier: Arc<dyn MetadataScanNotifier>,
    ) -> JobId {
        self.submit(Box::new(MetadataScanJob {
            view_id,
            targets,
            resolver,
            notifier,
        }))
    }

    /// Submits the column-header re-sort to the Concurrent lane (#540 Phase 2b route B).
    ///
    /// `snapshot` is the keys + display order obtained from the model in O(1). A worker computes
    /// the new display order and notifies the UI via `sort_notifier.notify_sort_done` →
    /// `AppMessage::SortDone`. `generation` is the model generation at submission, used for the
    /// staleness decision at application time. The returned `JobId` is held in
    /// `Tab.in_flight_sort`, and on a re-click the old sort is discarded with `request_cancel`.
    pub fn request_sort(
        &self,
        view_id: crate::application::roles_updater::ViewId,
        generation: u64,
        snapshot: crate::application::item_model::SortSnapshot,
        spec: crate::application::item_model::SortSpec,
    ) -> JobId {
        self.submit(Box::new(SortJob {
            view_id,
            generation,
            snapshot,
            spec,
            sort_notifier: self.sort_notifier.clone(),
        }))
    }

    /// Submits the bulk application of view settings to a subtree (the scan) to the Concurrent lane
    /// (#485).
    ///
    /// It enumerates recursively under `start` and pushes the canonical URLs of descendant folders
    /// into `collected` (shared with the UI thread). It rides on the generic progress
    /// (`FileOpProgress`) and completion (`FileOpComplete`, `op_type=APPLY_VIEW_PROPS`)
    /// notifications, so the progress dialog and cancellation are handled by the existing
    /// mechanism. On completion the UI thread reads out `collected` and applies and saves the
    /// snapshot in bulk (to keep the invariant that config writes are done by the UI thread alone).
    pub fn request_apply_view_props(
        &self,
        fs: Arc<dyn FileSystem>,
        start: crate::domain::virtual_path::VirtualPath,
        collected: Arc<std::sync::Mutex<Vec<String>>>,
    ) -> Option<JobId> {
        Some(self.submit(Box::new(ApplyViewPropsJob {
            start,
            fs,
            collected,
        })))
    }

    /// Submits the scan for folder sync to the Concurrent lane (#940).
    ///
    /// It matches recursively under the left and right starting points, and pushes the differences
    /// into `collected` (shared with the UI thread). The progress dialog and cancellation are
    /// handled by the generic notification mechanism (`op_type=SYNC_SCAN`). On completion the UI
    /// thread reads out `collected` and shows a preview, builds a
    /// [`SyncPlan`](crate::application::folder_sync::SyncPlan) from the mode chosen there, and
    /// passes it to [`request_sync_apply`](Self::request_sync_apply).
    ///
    /// `timestamp_tolerance` (#1485) is resolved from settings by the caller and passed in. The
    /// job side does not re-read settings because, if settings changed midway through the scan, two
    /// generations would be mixed into a single comparison.
    ///
    /// If `compare_content` (#1383) is true, it reads and compares even the content of pairs of
    /// files of the same size.
    #[allow(clippy::too_many_arguments)]
    pub fn request_sync_scan(
        &self,
        source_root: crate::domain::virtual_path::VirtualPath,
        target_root: crate::domain::virtual_path::VirtualPath,
        source_fs: Arc<dyn FileSystem>,
        target_fs: Arc<dyn FileSystem>,
        collected: Arc<std::sync::Mutex<crate::application::folder_sync::SyncScan>>,
        timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
        compare_content: bool,
    ) -> JobId {
        self.submit(Box::new(SyncScanJob {
            source_root,
            target_root,
            source_fs,
            target_fs,
            collected,
            timestamp_tolerance,
            compare_content,
        }))
    }

    /// Submits the execution of folder sync (#940). The plan approved in the preview is run as is.
    ///
    /// For `timestamp_tolerance` (#1485), pass **the same value that was passed to the scan**. It
    /// has no effect on approved overwrites, which are not asked about, but in an "unexpected
    /// conflict" where another process created the same name between the scan and the execution, a
    /// dialog actually appears — if only that fell back to the default, then within one and the
    /// same sync the preview and the dialog would decide "newer" by different rules.
    ///
    /// If there is nothing to change, no job is started and `None` is returned. Copy and delete are
    /// mixed, so no Undo information is carried (see [`SyncApplyJob`]).
    ///
    /// `virtual_trash` (#3072) is the policy of the user's delete (`JobManager::virtual_trash`):
    /// the mirror's deletions on a location without a Recycle Bin are set aside to the Virtual
    /// Trash. `None` means the setting is off.
    pub fn request_sync_apply(
        &self,
        plan: crate::application::folder_sync::SyncPlan,
        source_fs: Arc<dyn FileSystem>,
        target_fs: Arc<dyn FileSystem>,
        hwnd: Option<WindowHandle>,
        timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
        virtual_trash: Option<crate::domain::virtual_trash::VirtualTrashPolicy>,
    ) -> Option<JobId> {
        if plan.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(SyncApplyJob {
            plan,
            timestamp_tolerance,
            virtual_trash,
            source_fs,
            target_fs,
            hwnd: hwnd.map(|h| h.0),
        })))
    }

    /// Submits a job that creates a checksum file of the selected files in `dest_dir` (#1391).
    ///
    /// If the targets are empty, no job is started and `None` is returned. The result (the file
    /// that was created) goes into `outcome` on success.
    pub fn request_create_checksum(
        &self,
        items: Vec<crate::application::file_hash::HashTarget>,
        fs: Arc<dyn FileSystem>,
        dest_dir: PathBuf,
        format: crate::application::checksum_file::ChecksumFormat,
        mode: crate::application::checksum_file::ChecksumCreateMode,
        outcome: Arc<
            std::sync::Mutex<Option<crate::application::checksum_file::ChecksumCreateOutcome>>,
        >,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(CreateChecksumJob {
            items,
            fs,
            dest_dir,
            format,
            mode,
            outcome,
        })))
    }

    /// Submits the analysis of the character encoding and line ending of text files to the
    /// Concurrent lane (#1369).
    ///
    /// Read only. If the targets are empty, no job is started and `None` is returned. The results
    /// go into `outcome` in the same order as the input. `ansi` is the candidate for reading a body
    /// that has neither a BOM nor valid UTF-8 (the system's ANSI code page).
    pub fn request_analyze_text(
        &self,
        items: Vec<crate::application::file_hash::HashTarget>,
        fs: Arc<dyn FileSystem>,
        ansi: crate::application::preview::TextEncoding,
        outcome: Arc<std::sync::Mutex<Vec<AnalyzedText>>>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(AnalyzeTextJob {
            items,
            fs,
            ansi,
            outcome,
        })))
    }

    /// Submits the conversion of the character encoding and line ending of text files (rewriting
    /// the original file) (#1369).
    ///
    /// If the targets are empty, no job is started and `None` is returned. The results (rewritten /
    /// unchanged / the `.bak` that was kept) go into `outcome` up to the intermediate progress even
    /// if it ends in an error.
    pub fn request_convert_text(
        &self,
        items: Vec<ConvertItem>,
        fs: Arc<dyn FileSystem>,
        target: crate::application::text_convert::TargetEncoding,
        eol: crate::application::text_convert::EolTarget,
        keep_backup: bool,
        outcome: Arc<std::sync::Mutex<ConvertTextOutcome>>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(ConvertTextJob {
            items,
            fs,
            target,
            eol,
            keep_backup,
            outcome,
        })))
    }

    /// Submits the rotation of image files (rewriting the actual files) (#2016).
    ///
    /// The forward operation, the re-request after the re-encode confirmation, and Undo/Redo all go
    /// through this single one. If the targets are empty, no job is started and `None` is returned.
    /// The results go into `outcome` up to the intermediate progress even if it ends in an error.
    pub fn request_rotate_images(
        &self,
        items: Vec<RotateTarget>,
        turn: crate::application::image_rotate::QuarterTurn,
        mode: crate::application::image_rotate::RotateMode,
        rotator: Arc<dyn crate::application::image_rotate::ImageRotator>,
        outcome: Arc<std::sync::Mutex<RotateImagesOutcome>>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(RotateImagesJob {
            items,
            turn,
            mode,
            rotator,
            outcome,
        })))
    }

    /// Submits the bulk verification by the chosen checksum files to the Concurrent lane (#1391).
    ///
    /// `base_dir` is the folder where all `sources` are placed, and the base of the relative paths
    /// in the checksums. If the targets are empty, no job is started and `None` is returned.
    pub fn request_verify_checksums(
        &self,
        sources: Vec<crate::application::file_hash::HashTarget>,
        fs: Arc<dyn FileSystem>,
        base_dir: PathBuf,
        ansi: crate::application::preview::TextEncoding,
        outcome: Arc<std::sync::Mutex<crate::application::checksum_file::ChecksumVerifyOutcome>>,
    ) -> Option<JobId> {
        if sources.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(VerifyChecksumJob {
            sources,
            fs,
            base_dir,
            ansi,
            outcome,
        })))
    }

    /// Submits the hash computation and signature verification of the selected files to the
    /// Concurrent lane (#643 / #1240).
    ///
    /// If the targets are empty, no job is started and `None` is returned (the same treatment as
    /// `request_sync_apply` — to avoid the progress dialog opening and closing although there is
    /// nothing to compute). The progress dialog and cancellation are handled by the generic
    /// notification mechanism (`op_type = HASH_FILES`). On completion the UI thread reads out
    /// `collected` and shows the result dialog.
    ///
    /// `verifier` is passed only when the targets are local (`WinVerifyTrust` requires an actual
    /// file path). If `None`, the signature column stays "not verified" and is not displayed as
    /// "no signature".
    pub fn request_file_hashes(
        &self,
        items: Vec<crate::application::file_hash::HashTarget>,
        fs: Arc<dyn FileSystem>,
        algorithms: Vec<crate::application::file_hash::HashAlgorithm>,
        verifier: Option<Arc<dyn crate::application::file_signature::SignatureVerifier>>,
        collected: Arc<std::sync::Mutex<Vec<crate::application::file_hash::FileHashEntry>>>,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(FileHashJob {
            items,
            fs,
            algorithms,
            verifier,
            collected,
        })))
    }

    /// Submits the total size calculation of the selected items to the Concurrent lane (#39).
    ///
    /// If the targets are empty, no job is started and `None` is returned. The intermediate
    /// progress and result reach the UI via `folder_size_notifier` → `WM_APP`, and the per-target
    /// breakdown is pushed into `collected`. The UI side holds the returned `JobId` and discards it
    /// with `request_cancel` on a move or a re-request.
    pub fn request_folder_size(
        &self,
        targets: Vec<crate::application::folder_size::FolderSizeTarget>,
        fs: Arc<dyn FileSystem>,
        collected: Arc<std::sync::Mutex<Vec<crate::application::folder_size::FolderSizeEntry>>>,
        mask: Option<String>,
        on_disk: bool,
    ) -> Option<JobId> {
        if targets.is_empty() {
            return None;
        }
        Some(self.submit(Box::new(FolderSizeJob {
            targets,
            fs,
            collected,
            notifier: self.folder_size_notifier.clone(),
            mask,
            on_disk,
        })))
    }

    /// Submits the duplicate file search under the specified folder to the Concurrent lane (#879).
    ///
    /// The targets are never empty (there is always one starting folder), so, like
    /// `request_sync_scan`, it always returns a `JobId`. The progress dialog and cancellation are
    /// handled by the generic notification mechanism (`op_type = FIND_DUPLICATES`). On completion
    /// the UI thread reads out `collected` and shows the result dialog.
    pub fn request_duplicate_scan(
        &self,
        roots: Vec<DuplicateScanRoot>,
        references: Vec<DuplicateReference>,
        filter: Option<crate::application::item_condition::ItemCondition>,
        collected: Arc<std::sync::Mutex<crate::application::duplicate_finder::DuplicateScan>>,
    ) -> JobId {
        self.submit(Box::new(DuplicateScanJob {
            roots,
            references,
            filter,
            hash_cache: self.duplicate_hash_cache.clone(),
            collected,
        }))
    }

    /// Submits the pre-confirmation scan for conditional delete (#2240) to the Concurrent lane.
    ///
    /// Read only — it deletes nothing. It expands folders with a mask into the files under them and
    /// collects them into `collected`, which the confirmation dialog uses to show "the number of
    /// files that will actually be deleted" (`op_type = COLLECT_FILTERED_DELETE`). The execution of
    /// the delete is submitted separately as `DELETE_ITEMS`.
    pub fn request_filtered_delete_scan(
        &self,
        items: Vec<TransferSource>,
        collected: Arc<std::sync::Mutex<FilteredDeleteScan>>,
    ) -> JobId {
        self.submit(Box::new(FilteredDeleteScanJob { items, collected }))
    }

    /// Submits the CSV/TSV export of the list (#1366) to the Concurrent lane.
    ///
    /// It only scans `targets` and writes one file to `dest`, and changes no existing entity
    /// (`op_type = EXPORT_LIST`). On completion the UI thread reads out `outcome` and shows a
    /// completion toast.
    pub fn request_export_list(
        &self,
        targets: Vec<ExportTarget>,
        options: crate::application::list_export::ExportOptions,
        display_path: crate::application::list_export::DisplayPathFn,
        dest: PathBuf,
        outcome: Arc<std::sync::Mutex<ExportOutcome>>,
    ) -> JobId {
        self.submit(Box::new(ExportListJob {
            targets,
            options,
            display_path,
            dest,
            outcome,
        }))
    }

    /// Submits the scan for copying the folder structure (#1365) to the Concurrent lane.
    ///
    /// Read only (`op_type = COPY_DIR_TREE`). On completion the UI thread reads out `outcome` and
    /// puts it on the clipboard.
    pub fn request_copy_dir_tree(
        &self,
        roots: Vec<DirTreeRoot>,
        outcome: Arc<std::sync::Mutex<CopyDirTreeOutcome>>,
    ) -> JobId {
        self.submit(Box::new(CopyDirTreeJob { roots, outcome }))
    }

    /// Submits the content comparison for folder comparison marks (#1349) to the Concurrent lane.
    ///
    /// `pairs` are pairs already narrowed down to the same name and size (the decision is
    /// `FolderIndex::content_counterpart`). Read only, changes nothing
    /// (`op_type = COMPARE_CONTENT`). On completion the UI thread reads out `collected`, feeds it
    /// into [`crate::application::folder_compare::FolderIndex::record_content_equal`], and then
    /// re-applies the marks.
    pub fn request_content_compare(
        &self,
        pairs: Vec<crate::application::folder_compare::ContentComparePair>,
        own_fs: Arc<dyn FileSystem>,
        other_fs: Arc<dyn FileSystem>,
        collected: Arc<std::sync::Mutex<crate::application::folder_compare::ContentCompareResult>>,
    ) -> JobId {
        self.submit(Box::new(ContentCompareJob {
            pairs,
            own_fs,
            other_fs,
            collected,
        }))
    }

    /// Submits the fetch of remote files to be passed to the diff tool (#1382) to the Concurrent
    /// lane.
    ///
    /// `op_type = FETCH_FOR_DIFF`. On the completion notification, the UI thread launches the diff
    /// tool on success, and otherwise deletes the temporary directory.
    pub fn request_diff_fetch(&self, targets: Vec<DiffFetchTarget>) -> JobId {
        self.submit(Box::new(DiffFetchJob {
            targets,
            purpose: FetchPurpose::Diff,
        }))
    }

    /// Submits the fetch of a remote file to be edited in an external editor (#1458) to the
    /// Concurrent lane.
    ///
    /// `op_type = FETCH_FOR_EDIT`. The differences from the one for diff
    /// ([`request_diff_fetch`](Self::request_diff_fetch)) are that the fetched file is not made
    /// read-only, and that the SHA-256 of the content is returned to `target.digest`. On the
    /// completion notification, the UI thread launches the editor and starts watching on success,
    /// and otherwise deletes the temporary directory.
    pub fn request_edit_fetch(&self, target: DiffFetchTarget) -> JobId {
        self.submit(Box::new(DiffFetchJob {
            targets: vec![target],
            purpose: FetchPurpose::Edit,
        }))
    }

    /// Submits the fetch of a remote file to be opened with the associated app (#2880) to the
    /// Concurrent lane.
    ///
    /// `op_type = FETCH_FOR_OPEN`. The fetched file is made read-only. On the completion
    /// notification, the UI thread opens it with the association on success, and otherwise deletes
    /// the temporary directory.
    pub fn request_open_fetch(&self, target: DiffFetchTarget) -> JobId {
        self.submit(Box::new(DiffFetchJob {
            targets: vec![target],
            purpose: FetchPurpose::Open,
        }))
    }

    /// Submits the write-back of remote editing (#1458) to the Concurrent lane.
    ///
    /// `op_type = EDIT_WRITE_BACK`. Overwrites `dest_path` of `dest_fs` — the very path of the item
    /// used for the fetch — with `source` (the copy of the temporary copy). The reason it does not
    /// go through a transfer (copy) is in the module doc of [`EditWriteBackJob`].
    pub fn request_edit_write_back(
        &self,
        source: std::path::PathBuf,
        dest_fs: Arc<dyn crate::domain::FileSystem>,
        dest_path: std::path::PathBuf,
        name: String,
    ) -> JobId {
        self.submit(Box::new(EditWriteBackJob {
            source,
            dest_fs,
            dest_path,
            name,
        }))
    }

    /// Submits the preview generation of the selected file to the Concurrent lane (#795).
    ///
    /// `resolver` resolves `request` (image WIC decode / text read / meta) and notifies the UI via
    /// `preview_notifier.notify_preview_ready` → `WM_APP`. The UI side holds the returned `JobId`
    /// and discards the old generation with `request_cancel` when the selection changes. `target`
    /// is used for the staleness decision of the result.
    pub fn request_preview(
        &self,
        target: crate::application::preview::PreviewTarget,
        request: crate::application::preview::PreviewRequest,
        resolver: Arc<dyn crate::application::preview::PreviewResolver>,
    ) -> JobId {
        self.submit(Box::new(PreviewJob {
            target,
            request,
            resolver,
            preview_notifier: self.preview_notifier.clone(),
        }))
    }

    /// Submits the metadata reading of the selected item of the Details tab to the Concurrent lane
    /// (#1507).
    ///
    /// `resolver` is the resolution backend of `RoleKind::Metadata` (the same one as the list's
    /// columns; virtual paths and directories are returned without a value). The result arrives via
    /// `notifier.notify_info_metadata` → `AppMessage::InfoMetadataReady`. `target` is used for the
    /// staleness decision of the result.
    pub fn request_info_metadata(
        &self,
        target: crate::application::preview::PreviewTarget,
        item: crate::application::roles_updater::RoleItem,
        resolver: Arc<dyn crate::application::roles_updater::RoleResolver>,
        notifier: Arc<dyn InfoMetadataNotifier>,
    ) -> JobId {
        self.submit(Box::new(InfoMetadataJob {
            target,
            item,
            resolver,
            notifier,
        }))
    }

    /// Submits the reading of the link information and the named streams of the selected item of
    /// the Details tab to the Concurrent lane (#3373, #3374).
    ///
    /// It is separate from [`Self::request_info_metadata`] because reading the metadata follows
    /// the link, and would hold back the link information while the target does not answer. The
    /// result arrives via `notifier.notify_info_links` → `AppMessage::InfoLinksReady`.
    pub fn request_info_links(
        &self,
        target: crate::application::preview::PreviewTarget,
        path: PathBuf,
        reader: Arc<dyn crate::domain::link::LinkInfoReader>,
        notifier: Arc<dyn InfoLinksNotifier>,
    ) -> JobId {
        self.submit(Box::new(InfoLinksJob {
            target,
            path,
            reader,
            notifier,
        }))
    }

    /// Submits the target resolution of a link file (`.lnk` / `.url`) to the Concurrent lane
    /// (#1054 / #1055 / #1062).
    ///
    /// The resolution includes `IShellLinkW::Resolve` and checking that the target exists (`.lnk`)
    /// or reading the link file (`.url`), and can block for a long time on an unresponsive network
    /// share. For a link file on a remote file system, downloading the entity (`open_read()`) is
    /// added as well. Doing it on the UI thread would freeze the window on the "open" operation, so
    /// it is moved out to here and the result is returned to the UI via `shortcut_notifier` →
    /// `WM_APP`. The UI side holds the returned `JobId` and discards it with `request_cancel` on
    /// the next request or when leaving.
    pub fn request_resolve_shortcut(
        &self,
        request: ShortcutResolveRequest,
        resolver: Arc<dyn crate::domain::shortcut::ShortcutResolver>,
        cloud_fs: Arc<crate::application::navigator::CloudFileSystems>,
    ) -> JobId {
        self.submit(Box::new(ShortcutResolveJob {
            request,
            resolver,
            cloud_fs,
            shortcut_notifier: self.shortcut_notifier.clone(),
        }))
    }

    /// Submits the unique-name resolution for duplicates to the Concurrent lane (#1087).
    ///
    /// The check becomes a synchronous HTTP call on cloud file systems, and the more existing
    /// `foo~1`, `foo~2` … there are, the more round trips (duplicating the same item repeatedly
    /// makes the blocking grow linearly). Running it on the UI thread would freeze the window until
    /// the input dialog appears, so it is moved out to here and the result is returned to the UI
    /// via `duplicate_name_notifier` → `WM_APP`. The UI side holds the returned `JobId` and
    /// discards it with `request_cancel` on the next request or when leaving (the same shape as
    /// `request_resolve_shortcut`).
    pub fn request_resolve_duplicate_name(&self, request: DuplicateNameResolveRequest) -> JobId {
        self.submit(Box::new(DuplicateNameResolveJob {
            request,
            duplicate_name_notifier: self.duplicate_name_notifier.clone(),
        }))
    }

    /// Runs one job, performing the state transitions and the completion notification.
    ///
    /// It is called from both the Exclusive lane (the thread that the [`Dispatcher`] starts) and the
    /// Concurrent lane (the spawn in `submit`). COM initialization is the responsibility of the
    /// calling thread.
    fn run_job(
        id: JobId,
        job: Box<dyn FileJob>,
        notifier: &Arc<dyn FileOperationNotifier>,
        cancellation_tokens: &CancellationTokenStore,
        registry: &JobRegistry,
        ui_delegate: &Arc<dyn JobUiDelegate>,
        archive_password: &Arc<crate::application::archive_password::ArchivePassword>,
    ) {
        let op_type = job.op_type();
        // The targets to put in the operation log (#1449). Taken before the check, because they are
        // also handed to the route for cancellation while waiting.
        let mut subjects = job.log_subjects();
        let cancellation_guard = CancellationGuard::new(cancellation_tokens, id);

        // If it was canceled while waiting in the queue, it is not run and completes as Cancelled.
        // The registry is dedicated to tracking running jobs, so the entry is removed on
        // completion (#450).
        if cancellation_guard
            .token()
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            Self::remove_status(registry, id);
            notifier.notify_complete(
                id,
                op_type,
                Err(AppError::OperationCancelled),
                None,
                None,
                subjects,
            );
            return;
        }

        Self::set_status(registry, id, JobStatus::Running);

        let notifier_clone = notifier.clone();
        let progress_callback = move |info: ProgressInfo| {
            notifier_clone.notify_progress(id, info);
        };

        let ctx = JobContext {
            job_id: id,
            progress: &progress_callback,
            cancellation_token: cancellation_guard.token(),
            ui: ui_delegate.as_ref(),
            archive_password: Some(archive_password.as_ref()),
            transfer_undo: std::cell::RefCell::new(None),
            transfer_report: std::cell::RefCell::new(None),
        };
        // A panic in the job body is caught here and sent to the same cleanup as an ordinary
        // failure (#2626). If it were not caught, the whole thread would unwind, and both the
        // registry removal and the completion notification would be skipped — in the UI the
        // progress dialog, the processing count and `pending_*` would remain, and in the Exclusive
        // lane the completion would never reach the dispatcher, so no further file operation would
        // start until a restart. `AssertUnwindSafe` is because of the `RefCell` in `ctx`. What is
        // read after a panic is only the results the job finished writing, and a half-written
        // borrow has been released by the unwind. A panic that occurs in a COM / Win32 callback
        // (inside an `extern "system"` such as the progress sink) does not return this far and
        // aborts the whole process — what can be caught is limited to panics that come back through
        // plain Rust calls.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.execute(&ctx)))
            .unwrap_or_else(|payload| {
                let message = panic_message(payload.as_ref());
                log::error!(
                    "job {} (op_type={op_type}) panicked: {message}",
                    id.to_raw()
                );
                Err(AppError::InternalError(
                    crate::domain::error::ErrorDetail::key_with(
                        JOB_PANICKED_KEY,
                        vec![("message", message)],
                    ),
                ))
            });

        // Take out the "destinations actually created" that the copy/move job captured and put them
        // on the completion notification (#560).
        let transfer_undo = ctx.transfer_undo.borrow_mut().take();
        // Likewise the "items that were not transferred" (#1904). **If there is nothing to report,
        // it is not put on** — an empty report is dropped here so that the receiving side can be
        // written as "show the list if `Some`".
        let transfer_report = ctx
            .transfer_report
            .borrow_mut()
            .take()
            .filter(TransferReport::has_anything);
        // The declaration is the planned value from before the run, so if there are results, it is
        // checked again against the landing (#1449; a rename collision avoidance and the like can
        // make an item land in a place different from the plan).
        if let (Some(subjects), Some(landed)) = (subjects.as_mut(), transfer_undo.as_ref()) {
            job.land_subjects(subjects, landed);
        }

        // A completed job is removed from the registry (#450). The registry is dedicated to tracking
        // running jobs, so terminal states are not kept. By removing before notify_complete,
        // job_status reliably returns `None` at the moment the completion notification is observed
        // (success or failure is conveyed by the notification's `result`).
        Self::remove_status(registry, id);
        notifier.notify_complete(
            id,
            op_type,
            result,
            transfer_undo,
            transfer_report,
            subjects,
        );
        // The token is cleared automatically by the Drop of cancellation_guard
    }

    /// Replaces only the state of an existing entry (#2018). **It does not create an entry** — the
    /// lane, operation type and submission time can be obtained only in `submit()`, so creating one
    /// here would put a row with a missing descriptor in the list. No entry means it has already
    /// completed and disappeared (#450), so nothing is done.
    fn set_status(registry: &JobRegistry, id: JobId, status: JobStatus) {
        if let Ok(mut reg) = registry.lock()
            && let Some(entry) = reg.get_mut(&id)
        {
            entry.status = status;
        }
    }

    /// Removes the entry of a completed job from the registry (#450). This keeps the registry
    /// dedicated to tracking running jobs and prevents a gradual memory increase in long sessions.
    fn remove_status(registry: &JobRegistry, id: JobId) {
        if let Ok(mut reg) = registry.lock() {
            reg.remove(&id);
        }
    }
}

/// One submission to the Exclusive lane. The parallelism flag is bundled with **the value at the
/// moment of submission**.
struct Submission {
    id: JobId,
    job: Box<dyn FileJob>,
    /// Whether parallelism was chosen at the time of submission. The dispatcher looks at this alone
    /// to decide whether to resolve the keys.
    parallel: bool,
}

/// One job waiting in the Exclusive lane.
struct Pending {
    id: JobId,
    job: Box<dyn FileJob>,
    keys: Vec<ResourceKey>,
}

/// The message key of the `InternalError` that a panic in the job body is turned into (#2626). It
/// is also used by the test notifier to tell a "failure caused by a panic"
/// (`CapturingFileOperationNotifier`).
pub(crate) const JOB_PANICKED_KEY: &str = "error-detail-job-panicked";

/// Whether this failure is "a panic in the job body that `run_job` caught" (#2646).
///
/// A job of `CompletionRoute::Dedicated` carries its result in a dedicated message, so when it
/// panics the dedicated notification is not emitted. The UI side uses this to tell whether it
/// should release its wait.
pub(crate) fn is_job_panic(err: &AppError) -> bool {
    matches!(
        err,
        AppError::InternalError(crate::domain::error::ErrorDetail::Localized { key, .. })
            if *key == JOB_PANICKED_KEY
    )
}

/// Extracts the message from a panic payload (#2626). `panic!("…")` carries a `&str` or a
/// `String`, but `panic_any` can carry any type, so when it cannot be read it returns only the
/// note that the type is unknown.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}

/// Tells the dispatcher of completion when an Exclusive execution thread ends (#2626).
///
/// If `send` were simply written after `run_job`, it would not be sent when `run_job` itself
/// panics (a panic in the job body is caught by `run_job`, but a panic in the outer parts such as
/// the completion notification is not), and the job left in the dispatcher's `running` would block
/// all later Exclusive jobs. Drop also runs during an unwind, so it is always sent however the
/// thread ends.
struct DoneOnDrop {
    done: Sender<JobId>,
    id: JobId,
}

impl Drop for DoneOnDrop {
    fn drop(&mut self) {
        // The dispatcher stays until the running set is empty, so this is always received.
        let _ = self.done.send(self.id);
    }
}

/// The dispatcher of the Exclusive lane (#1475).
///
/// It holds one queue in submission order, and starts a thread to run the jobs that
/// [`scheduler::runnable`] chose. The job body is not run on the dispatcher — if a running job
/// blocked the queue, even jobs with non-intersecting keys could not be started.
///
/// **The resource keys are resolved here** ([`FileJob::resource_keys`]). Resolving a local path
/// calls Win32 and can involve real I/O on a mapped network drive, so it is done on this thread
/// rather than on the UI thread (`submit`). When parallelism is off, it does not resolve and gives
/// [`ResourceKey::All`] — it adds no Win32 calls and no thread parallelism at all for users who
/// have it off. **Whether it is on or off is decided by the value at the moment of submission**
/// ([`Submission::parallel`]), and settings are not re-read here.
///
/// # Submission and completion are separate channels
///
/// The sending end of the completion notification (`done_tx`) is held by the dispatcher itself in
/// order to hand it out to execution threads. If it were put on the same channel as submission,
/// **the receiving side would be holding a sending end itself**, so disconnection would never be
/// established, and even after `JobManager` is dropped the dispatcher thread would stay asleep in
/// `recv` (tests create `JobManager` over a hundred times, so that many threads would pile up).
/// The sending end for submission is held only by `JobManager`, and the termination condition of
/// this thread is its disconnection plus both the queue and the running set being empty.
struct Dispatcher {
    /// The receiving end of the submission port. Disconnected = `JobManager` was dropped.
    submissions: Receiver<Submission>,
    /// Completions from execution threads. Returns the keys that were held.
    done_rx: Receiver<JobId>,
    /// The sending port for completions, handed out to execution threads.
    done_tx: Sender<JobId>,
    notifier: Arc<dyn FileOperationNotifier>,
    cancellation_tokens: CancellationTokenStore,
    registry: JobRegistry,
    ui_delegate: Arc<dyn JobUiDelegate>,
    queue: VecDeque<Pending>,
    /// Running jobs, and the keys each of them holds.
    running: Vec<(JobId, Vec<ResourceKey>)>,
    /// The custodian of the keys of encrypted archives (#2187). Held to pass to `run_job`.
    archive_password: Arc<crate::application::archive_password::ArchivePassword>,
}

impl Dispatcher {
    /// Loops until `JobManager` is dropped and both the queue and the running jobs are empty.
    ///
    /// Jobs still in the queue after it is dropped are not discarded but run to the end (the same
    /// as the single worker of #445 processing everything left in the channel).
    fn run(mut self) {
        let mut submissions_closed = false;
        loop {
            select! {
                recv(self.submissions) -> message => match message {
                    Ok(submission) => self.enqueue(submission),
                    Err(_) => {
                        submissions_closed = true;
                        // A disconnected channel would keep being selected immediately by
                        // `select!`, so it is removed.
                        self.submissions = crossbeam_channel::never();
                    }
                },
                recv(self.done_rx) -> message => {
                    // `done_tx` is held by itself, so there is no disconnection.
                    if let Ok(id) = message {
                        log::debug!("dispatcher: finished job {}", id.to_raw());
                        self.running.retain(|(running_id, _)| *running_id != id);
                    }
                }
            }
            self.dispatch();
            if submissions_closed && self.queue.is_empty() && self.running.is_empty() {
                return;
            }
        }
    }

    /// Resolves the resource keys of a submitted job and pushes it to the end of the queue.
    fn enqueue(&mut self, submission: Submission) {
        let Submission { id, job, parallel } = submission;
        let keys = if parallel {
            let keys = job.resource_keys();
            // An empty set would become "conflicts with nothing". A forgotten declaration goes to
            // the safe side.
            if keys.is_empty() {
                vec![ResourceKey::All]
            } else {
                keys
            }
        } else {
            vec![ResourceKey::All]
        };
        log::debug!(
            "dispatcher: queued job {} keys={keys:?} queue={}",
            id.to_raw(),
            self.queue.len() + 1
        );
        self.queue.push_back(Pending { id, job, keys });
    }

    /// Starts all the jobs that can start running.
    fn dispatch(&mut self) {
        let queued: Vec<&[ResourceKey]> = self.queue.iter().map(|p| p.keys.as_slice()).collect();
        let held: Vec<&[ResourceKey]> = self.running.iter().map(|(_, k)| k.as_slice()).collect();
        let start = scheduler::runnable(&queued, &held);
        // Removing from the back keeps the earlier indices from shifting.
        for index in start.into_iter().rev() {
            let Some(pending) = self.queue.remove(index) else {
                continue;
            };
            // An observation point for in-app verification (`RUST_LOG=debug`). What ran in parallel
            // under which keys can be known only here.
            log::debug!(
                "dispatcher: start job {} keys={:?} running={}",
                pending.id.to_raw(),
                pending.keys,
                self.running.len() + 1
            );
            self.running.push((pending.id, pending.keys));
            let notifier = self.notifier.clone();
            let tokens = self.cancellation_tokens.clone();
            let registry = self.registry.clone();
            let ui = self.ui_delegate.clone();
            let archive_password = self.archive_password.clone();
            let done = self.done_tx.clone();
            let id = pending.id;
            let job = pending.job;
            thread::spawn(move || {
                // `_done` is declared after `_com` so that it is dropped first (the order of
                // reporting completion and then tearing down COM is the same as before).
                let _com = ComScope::new();
                let _done = DoneOnDrop { done, id };
                JobManager::run_job(
                    id,
                    job,
                    &notifier,
                    &tokens,
                    &registry,
                    &ui,
                    &archive_password,
                );
            });
        }
    }
}

/// The result of one copy/move item (a top-level item the user selected).
///
/// It is recorded as the foundation for history registration and Undo. `src` is the source path,
/// and `kind` expresses success or failure and the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemOutcome {
    /// The source path (on that item's `src_fs`).
    pub src: PathBuf,
    pub kind: ItemOutcomeKind,
    /// The landing of each item underneath (#2531). All pairs when the source or the destination is
    /// an ID-based file system or the item landed on an existing one; otherwise only the children
    /// that landed under another name (or below a renamed folder; #3451). Empty for failed,
    /// canceled and skipped items.
    pub descendants: Vec<DescendantLanding>,
}

/// The correspondence between source and landing for one item under a top-level item (#2531).
///
/// - `src`: the boundary path of the source (what `src_fs` returned in the enumeration)
/// - `dest`: the actual landing. The return value of `create_dir` / `create_file`: the real ID on
///   ID-based file systems, a synthetic path on path-based ones. On file systems where the
///   boundary path's segment is the identity (MEGA, #2763), for a file it is the boundary path of
///   the node that was written (`landed_identity`)
/// - `rel_dir`: the `rel_dir` of the scan queue (`CopyStop::queue`). The list of segments cut under
///   the job's destination directory, whose first element is the name the top-level item goes by
///   at the destination
///
/// The reader is tag following. On flat IDs (Google Drive / Box) a child's boundary path does not
/// lie under the parent's, so it cannot be derived from the path and has to be noted while
/// descending. A child carried to MEGA also becomes a new handle, so it is the same (#2763).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescendantLanding {
    pub src: PathBuf,
    pub dest: PathBuf,
    pub rel_dir: Vec<String>,
    /// Whether it was carried in one piece, so that what is below it arrived under its own names
    /// without being noted ([`crate::domain::file_system::ArrivedBelow::whole`], #3446).
    pub whole: bool,
}

/// The kind of the processing result of one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemOutcomeKind {
    /// Complete copy succeeded. `dest` is the real path / real ID of the destination (a synthetic
    /// path for native transfers). Everything underneath was duplicated without leftovers, so a
    /// Move may delete the source.
    Copied { dest: PathBuf },
    /// A partial copy where the directory was created / duplicated but items skipped because of
    /// conflicts remain underneath. To prevent the loss of uncopied items, a Move must not delete
    /// the source.
    ///
    /// `merged` is whether the folder was at the destination before (#2532). Then it can hold files
    /// of the user's own, so tag following trusts only what is in `descendants` (#3444). `paired` is
    /// whether all of the descendants were noted, or only the renamed ones.
    CopiedPartial {
        dest: PathBuf,
        merged: bool,
        paired: bool,
    },
    /// **Converted and written out** (#1874). Nothing is left untransferred, but what is at the
    /// destination is not the same as the source (turning a Google document into `.docx` loses
    /// comments, revision history and the co-editing state).
    ///
    /// **It is separate from `CopiedPartial` because there is only one thing to suppress** (PR#1884
    /// review P2). If they were folded together, two consequences would take effect at once:
    ///
    /// - A Move does not delete the source ← **this is wanted** (once deleted it cannot be
    ///   restored)
    /// - `dest` drops out of the Undo record ([`TransferUndoInfo::items`]) ← **this is not
    ///   wanted**. An undo that merely deletes the `.docx` created by Copy is safe, and dropping
    ///   it would make impossible what the Issue raised, "undoing a copy = deleting the converted
    ///   result"
    ///
    /// The intermediate state in a Move, "the destination was made but the source also remains", is
    /// expressed by [`TransferUndoInfo::move_source_retained`] — it is the same state as when the
    /// source deletion failed, so the same mark is set and only the reversible Move record is
    /// suppressed.
    Converted { dest: PathBuf },
    /// **Landed on an existing item at the destination** (#2532) — merged into a folder that
    /// already existed, or [overwrote] a file that already existed. Everything underneath was
    /// carried without leftovers, so a Move may delete the source (the same as `Copied`). However,
    /// `dest` is the user's existing item, and a merged folder may contain content other than what
    /// was carried — if it were put into the Undo record as an undoable item, the next undo would
    /// carry away the user's content along with it. It corresponds to `TransferDest::overwrote` of
    /// native transfers.
    ///
    /// **It is separate from `Copied` because only one consequence differs** (the same reason as
    /// `Converted`). The merge of a folder happens silently, continuing with the synthetic path as
    /// the parent even if `create_dir` of the destination file system fails ([`copy_one_item`]),
    /// and for the overwrite of a file [`ConflictResolver::overwrote`] has only a job-wide mark —
    /// folding into `Copied` would lose "which item". The ingesting side
    /// (`TransferUndoAccumulator::add_streaming`) pushes this into `TransferUndoInfo::overwritten`.
    Landed { dest: PathBuf },
    /// Skipped (a top-level item) because of a conflict.
    Skipped,
    /// Failed (including interruption).
    ///
    /// `wrote` is **whether what was created / written at the destination before the failure
    /// remains** (#2633). Streaming carries the items underneath one at a time, so a failure midway
    /// leaves the created folders and the children that were finished at the destination (#544:
    /// there is no automatic rollback). It is not put in an undoable record — a copy has no
    /// cross-file-system undo, and a move would collide on return because the source remains — but
    /// it is an actual change, so it is copied into `TransferUndoInfo::changed_any` as material for
    /// discarding the Redo series.
    ///
    /// `arrived` is what had arrived of a folder when it stopped (#3449).
    Failed {
        wrote: bool,
        arrived: Option<Box<StoppedArrival>>,
    },
}

impl ItemOutcomeKind {
    /// Failed, with nothing left at the destination.
    pub const NOTHING_ARRIVED: Self = Self::Failed {
        wrote: false,
        arrived: None,
    };
}

/// What had arrived of a top-level folder when its transfer failed or was canceled (#3449). Its
/// descendants are in [`ItemOutcome::descendants`]. The reader is tag following.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoppedArrival {
    pub dest: PathBuf,
    /// As in [`ItemOutcomeKind::CopiedPartial`].
    pub merged: bool,
    /// As in [`ItemOutcomeKind::CopiedPartial`].
    pub paired: bool,
    /// The sources of the items that did not arrive and have no row in the list: those that a
    /// cancellation left behind, and the folders that could not be created.
    pub missing: Vec<PathBuf>,
}

/// The immutable context used across items in the streaming copy of `cross_fs_copy_items`.
struct CrossFsCtx<'a> {
    src_fs: &'a Arc<dyn FileSystem>,
    dest_fs: &'a dyn FileSystem,
    w_dest_fs: &'a dyn crate::domain::file_system::WritableFileSystem,
    progress_callback: &'a (dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
    cancellation_token: Option<&'a std::sync::atomic::AtomicBool>,
    /// The total number of top-level items (for progress display).
    total_items: usize,
    /// Whether to align the modification time of created folders with the source (#1486). The job
    /// carries the value resolved from settings. If the destination file system does not accept
    /// rewriting times, nothing happens even if this is `true`.
    preserve_dir_timestamps: bool,
    /// Where to obtain the keys of encrypted archives (#2187). Routes with `None` do not ask
    /// (folder sync and the like). It is not touched unless the source is an archive
    /// (`ArchiveFileSystem`).
    password_source: crate::domain::file_system::PasswordSource<'a>,
    /// Items that were not transferred, **including those underneath** (#1904).
    ///
    /// [`ItemOutcome`] returns the outcome of the top level, but `CopiedPartial` only says "there is
    /// something underneath that could not be transferred" — **which** ones remain can be known
    /// only during the scan. The list at completion exists to name them, so they are noted while
    /// descending.
    unfinished: std::cell::RefCell<Vec<crate::domain::file_system::UnfinishedItem>>,
    /// Whether to note the `(source, landing, rel_dir)` of items underneath (#2531). `true` only
    /// when the source or the destination is an ID-based file system. Between path-based file
    /// systems the key of a child lies under the key of the parent and tags can be picked up by
    /// prefix, so it is not needed. It is computed only once, when the `CrossFsCtx` is built, so as
    /// not to accumulate unused pairs in a transfer of tens of thousands of items.
    record_descendants: bool,
    /// Where to note the pairs of files whose writing completed (#1387; material for the
    /// verification after copying). `None` means no verification. Items that were converted and
    /// written out (Google document → .docx and the like) are not pushed, because they cannot be
    /// compared by bytes.
    verify_pairs: Option<&'a std::cell::RefCell<Vec<crate::application::copy_verify::VerifyPair>>>,
}

impl CrossFsCtx<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancellation_token
            .is_some_and(|token| token.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Whether this is a transfer that reads the source fully into a temporary file and then opens
    /// the destination (#2796). When it is the same instance and the destination is a file system
    /// (WPD) that cannot write unless the read is closed.
    fn spools_source(&self) -> bool {
        crate::domain::file_system::is_same_filesystem(self.src_fs.as_ref(), self.dest_fs)
            && self.w_dest_fs.needs_source_closed_before_write()
    }

    /// Notes an item that was not transferred (#1904). Both top-level and underneath go through
    /// this same entrance.
    ///
    /// **The caller passes the display name.** Deriving it from `src` with `file_name()` would
    /// line up ids in the list on flat-id file systems (`gdrive://{id}` of Google Drive). What
    /// knows the name is the [`FileItem`](crate::domain::file_system::FileItem) that the
    /// enumeration returned.
    ///
    /// `top_src` / `rel_dir` are **material for the retry**. On flat-id file systems they cannot be
    /// derived from path containment (a child of `gdrive://PARENT` is `gdrive://CHILD`), so the
    /// side that is descending notes them and passes them in.
    fn note_skipped(
        &self,
        src: &std::path::Path,
        name: &str,
        top_src: &std::path::Path,
        rel_dir: &[String],
    ) {
        self.unfinished
            .borrow_mut()
            .push(crate::domain::file_system::UnfinishedItem {
                src: src.to_path_buf(),
                name: name.to_string(),
                top_src: top_src.to_path_buf(),
                rel_dir: rel_dir.to_vec(),
                kind: crate::domain::file_system::UnfinishedKind::Skipped,
                landed_name: None,
            });
    }

    /// Lists an item that stays at the source because another one of the transfer has its name
    /// (#3404).
    fn note_same_name(&self, row: crate::domain::file_system::UnfinishedItem) {
        log::info!(
            "not transferred because another item of the transfer has the same name: {:?}",
            row.src
        );
        self.unfinished.borrow_mut().push(row);
    }

    /// Notes an item that was **not carried because of something about the item itself**, with the
    /// reason, while the transfer goes on (#3211; a name that cannot be placed under the
    /// destination). A failure that stops the transfer is listed by the caller of `copy_one_item`
    /// instead.
    fn note_failed(
        &self,
        src: &std::path::Path,
        name: &str,
        top_src: &std::path::Path,
        rel_dir: &[String],
        error: &AppError,
    ) {
        self.note_failed_with(
            src,
            name,
            top_src,
            rel_dir,
            crate::domain::file_system::FailureDetail::of(error),
        );
    }

    /// [`note_failed`](Self::note_failed) with a reason that is not an error of its own.
    fn note_failed_with(
        &self,
        src: &std::path::Path,
        name: &str,
        top_src: &std::path::Path,
        rel_dir: &[String],
        detail: crate::domain::file_system::FailureDetail,
    ) {
        self.unfinished
            .borrow_mut()
            .push(crate::domain::file_system::UnfinishedItem {
                src: src.to_path_buf(),
                name: name.to_string(),
                top_src: top_src.to_path_buf(),
                rel_dir: rel_dir.to_vec(),
                kind: crate::domain::file_system::UnfinishedKind::Failed { detail },
                landed_name: None,
            });
    }
}

/// What is at the destination where [`copy_one_item`] is about to place a folder (#3423).
///
/// A failed lookup is an error, not "nothing there": the kind decides whether the item is carried.
/// A file comes before a folder of the same name. Costs one round trip, and one or two more if
/// something is there.
fn folder_spot(
    ctx: &CrossFsCtx,
    dest_dir: &std::path::Path,
    name: &str,
    target_path: &std::path::Path,
) -> Result<Option<crate::domain::file_system::FileItem>, AppError> {
    let existing = if ctx.w_dest_fs.requires_create_before_write() {
        // The synthetic path is not a valid id.
        ctx.w_dest_fs.resolve_existing(dest_dir, name)?
    } else {
        ctx.dest_fs
            .try_exists(target_path)?
            .then(|| target_path.to_path_buf())
    };
    let item = existing
        .map(|path| ctx.dest_fs.get_item(&path))
        .transpose()?;
    // Where a file and a folder can share a name, the lookup may have answered with the folder.
    if item.as_ref().is_some_and(|item| item.is_dir())
        && let Some(file) = ctx.w_dest_fs.resolve_existing_file(dest_dir, name)?
    {
        return ctx.dest_fs.get_item(&file).map(Some);
    }
    Ok(item)
}

/// Builds the comparison material passed to the conflict dialog (#801).
///
/// The metadata fetch of the destination side (`get_item`) runs **only when a conflict occurs**.
/// On cloud file systems it costs one round trip of synchronous HTTP, but it is a moment when the
/// user is asked right afterward and waited on, so it is not perceptible. For a file system where
/// the fetch fails, the destination side is passed empty, and the dialog omits that row.
///
/// The destination's **real name** is also taken from the same single round trip (#1186).
/// `existing` is a synthetic path found with case folded, so deriving `file_name()` from it would
/// revert to the spelling of the copy source — `get_item` of the local file system returns the
/// `cFileName` of `FindFirstFileW`, i.e. the actual spelling on disk, so even if looked up as
/// `Report.txt`, `report.txt` comes out.
///
/// `name` / `source` are received rather than derived from the
/// [`FileItem`](crate::domain::file_system::FileItem) because **for an item that is converted and
/// written out, both differ from the source** (#1874). The name is the destination's name with its
/// extension, and the size is "not known yet" (the list's value is not the amount of the body
/// bytes).
fn conflict_info(
    ctx: &CrossFsCtx,
    name: &str,
    source: ConflictSide,
    existing: &std::path::Path,
) -> ConflictInfo {
    let existing_item = ctx.dest_fs.get_item(existing).ok();
    let info = ConflictInfo::new(
        name,
        source,
        existing_item
            .as_ref()
            .map(ConflictSide::of)
            .unwrap_or_default(),
    );
    match existing_item {
        Some(item) => info.with_dest_name(item.name),
        None => info,
    }
}

/// The "write destination of one file" that [`copy_one_item`] decided, having finished conflict
/// resolution (#1878).
///
/// A type for **separating deciding from creating**. File systems with flat ids (Box / Google
/// Drive) need the real id for `open_write`, so the entity of the write destination has to be
/// created first, but if that is placed before `open_read`, then when the source could not be
/// read, only a 0-byte container is left. The decision stays above (the same place as conflict
/// resolution), and only the materialization is sent behind `open_read`.
enum PlannedWriteTarget {
    /// A destination that can already be pointed at. A synthetic path of a path-based file system,
    /// or an entity already resolved as an overwrite target (= nothing new is created, so even if
    /// it fails afterward, no container is added).
    Resolved(PathBuf),
    /// A destination for which `create_file` is to be called to obtain the real id. The name is the
    /// one after conflict resolution (for "keep both", the numbered alternative name).
    ToCreate(String),
}

/// **Which leaf it stopped at** when [`copy_one_item`] failed (#2632).
///
/// Even if it fails at a folder or file inside a top-level item, `Err` carries only the error, so
/// the caller had no choice but to name the top level. This type carries what the failed row of
/// the list points at. `src` is the real path / real id on the source side, `name` is **the
/// display name the enumeration returned** (not derived, because on flat-id file systems the
/// `file_name()` of `src` is an id), and `rel_dir` is the placement under the destination (the
/// list of names the container goes by at the destination).
///
/// In the same shape it also carries **untried items** (the items underneath that remained in the
/// queue when it stopped on failure).
struct FailedLeaf {
    src: PathBuf,
    name: String,
    rel_dir: Vec<String>,
}

/// The part of the scan of [`copy_one_item`] that the caller reads even after leaving with `Err`
/// (#2632).
///
/// When the failed leaf is named, a retry carries only that leaf. But the queue is LIFO, so at the
/// moment of failure **the siblings and the siblings of ancestors are still left pushed** (in
/// `dir\{a.txt, sub\}`, if `sub` is taken out first and fails, `a.txt` is never tried). When the
/// top level was named, a retry carried the whole tree again and picked them up, but with the leaf
/// named they would silently vanish from both the list and the retry. By **having the caller hold
/// the queue**, the remainder can be pushed as "untried" rows after leaving.
#[derive(Default)]
struct CopyStop {
    /// The failed leaf. `None` if the failure is the top-level item itself.
    failed: Option<FailedLeaf>,
    /// The scan queue `(source, destination parent, rel_dir, display name returned by the
    /// enumeration)`. The third is **the list of subfolder segments cut under the destination**
    /// (#1904): empty for the top-level item itself (directly under the destination), and for a
    /// child "the parent's part + the parent's name". It decides the landing point when an item
    /// shown in the list is retried — **on flat-id file systems it cannot be derived from the
    /// path** (a child of `gdrive://PARENT` is `gdrive://CHILD`, with no containment), so it has
    /// to be noted while descending. The fourth is `None` for the root and `child.name` for a
    /// child — used for the name column of the row, and not derived from the `file_name()` of `src`
    /// (it would be an id on flat-id file systems). Empty if it ran to completion; if it left with
    /// `Err`, the remainder is untried.
    queue: Vec<(PathBuf, PathBuf, Vec<String>, Option<String>)>,
    /// Whether anything was created / written at the destination (#2633; the `wrote` of
    /// [`ItemOutcomeKind::Failed`]). Set on the success of `create_dir` / `create_file` /
    /// `open_write`. The `create_dir` when a top-level folder landed on an existing one (#2532) is
    /// not counted (it is not something newly created). The merge of items underneath is not told
    /// apart, so it may be set, but that only tips toward discarding Redo = the safe side.
    wrote: bool,
    /// `(actual destination, source modification time)` of created folders (#1486). **The parent
    /// always comes before the child** (because a child is pushed on the queue after its parent is
    /// created). The caller holds it so that, even when leaving with `Err`, the times can be
    /// written back to the folders created up to that point (#2633).
    dir_times: Vec<(PathBuf, std::time::SystemTime)>,
    /// The destination of the top-level item, once it is created or written.
    root_dest: Option<PathBuf>,
    /// Whether the top-level item landed on an existing item at the destination (#2532). A merge
    /// into an existing folder, and [overwrite] of an existing file. Merges underneath are not
    /// looked at — if the top level is a newly created folder, what is underneath is new too, and
    /// if the top level merged, that item as a whole is excluded from the undo targets.
    landed: bool,
    /// The landing of the items underneath (#2531). The root itself is not included (the `dest` of
    /// `ItemOutcomeKind` carries it).
    descendants: Vec<DescendantLanding>,
    /// `destination -> sources` of the folders whose creation failed, as long as nothing arrived in
    /// them (#3449). The failure is ignored on path-based file systems, because it can mean that the
    /// folder exists, but when the connection is gone there is no such folder. Two folders of the
    /// transfer whose names differ only in case can share a destination.
    unconfirmed_dirs: std::collections::HashMap<PathBuf, Vec<PathBuf>>,
}

impl CopyStop {
    /// Something arrived in `dir`, so the folder and those above it are there.
    fn confirm_dir(&mut self, dir: &std::path::Path) {
        if self.unconfirmed_dirs.is_empty() {
            return;
        }
        for dir in dir.ancestors() {
            self.unconfirmed_dirs.remove(dir);
        }
    }

    /// Takes out what had arrived of the top-level folder after leaving with `Err` (#3449): `None` if
    /// it did not get as far as its contents. Call it before [`failed`](Self::failed) and the queue
    /// are taken. `is_cancelled`: the items left behind get no rows then, so they are named here.
    fn take_arrived(
        &mut self,
        record_descendants: bool,
        is_cancelled: bool,
    ) -> Option<(StoppedArrival, Vec<DescendantLanding>)> {
        let descendants = std::mem::take(&mut self.descendants);
        let dest = self.root_dest.take()?;
        let failed = self.failed.as_ref()?;
        if self.unconfirmed_dirs.contains_key(&dest) {
            return None;
        }
        let mut missing: Vec<PathBuf> = std::mem::take(&mut self.unconfirmed_dirs)
            .into_values()
            .flatten()
            .collect();
        // A folder that could not be enumerated is noted already, but it did not arrive as a whole.
        let absent: std::collections::HashSet<&PathBuf> =
            missing.iter().chain([&failed.src]).collect();
        let descendants = descendants
            .into_iter()
            .filter(|landing| !absent.contains(&landing.src))
            .collect();
        if is_cancelled {
            missing.push(failed.src.clone());
            missing.extend(self.queue.iter().map(|(src, ..)| src.clone()));
        }
        let arrival = StoppedArrival {
            dest,
            merged: self.landed,
            paired: record_descendants || self.landed,
            missing,
        };
        Some((arrival, descendants))
    }

    /// Takes out the items underneath that remain after leaving with `Err`, in **the order they
    /// would have been tried next** (from the end, since it is LIFO). The root is taken out first,
    /// so it does not remain.
    fn take_untried(&mut self) -> Vec<FailedLeaf> {
        std::mem::take(&mut self.queue)
            .into_iter()
            .rev()
            .filter_map(|(src, _, rel_dir, name)| {
                Some(FailedLeaf {
                    src,
                    name: name?,
                    rel_dir,
                })
            })
            .collect()
    }
}

/// Streaming-copies one top-level item (including the items underneath if it is a directory).
///
/// The return value is the result kind of that item. If even one thing **that could not be
/// transferred** remains underneath — a file skipped because of a conflict, a reparse point that
/// was not descended into (#1516), or **an item that was converted and written out** (#1874) — it
/// is recorded as `CopiedPartial` (a Move must not delete the source), preventing the loss of
/// uncopied items. If everything could be duplicated **as is** with nothing left, it is `Copied`,
/// but if the top-level item landed on an existing item at the destination (a merge into an
/// existing folder, [overwrite] of an existing file, #2532), it is `Landed`. `processed_items` is
/// added to per file.
///
/// If reading or writing a file underneath, or enumerating a folder, fails, it returns `Err`
/// (fail-fast). Silently skipping an enumeration failure would leave untransferred children and
/// still become `Copied`, and a Move would delete the source (#2625). In that case it leaves the
/// **failed leaf** (an item underneath) in `stop.failed`, and the items underneath not yet tried in
/// `stop.queue` (#2632). If the failure is the top-level item itself, `stop.failed` is `None`. The
/// caller reads them only when `Err` comes; on a cancellation it reads them only to tell what had
/// arrived (`CopyStop::take_arrived`, #3449). Whether what was created /
/// written at the destination remains is left in `stop.wrote`, and the modification times of the
/// folders created up to that point in `stop.dir_times` (#2633; for these, on an interruption only
/// `wrote` is read). Naming a leaf rests on the premise that "every `Err` inside the loop is a
/// failure of **the item taken out in that iteration**" — adding a round trip for a child inside
/// the iteration over a directory would name the parent folder rather than the failed child.
///
/// **Only the starting point the user explicitly chose (`top_src`) is descended into once, even if
/// it is itself a reparse point.** By the same convention as the folder size
/// (`application::folder_size`), creating an empty folder in answer to "I want to copy this
/// junction" is not an answer. It also lines up with local-to-local copy, where `IFileOperation`
/// duplicates the entity at the link target. A reparse point one level below the starting point is
/// rejected, so even if the starting point points at its own parent, this loop ends in finite
/// time.
fn copy_one_item(
    ctx: &CrossFsCtx,
    top_src: &std::path::Path,
    top_dest_name: Option<&str>,
    dest_dir: &std::path::Path,
    processed_items: &mut usize,
    conflict: &mut ConflictResolver,
    stop: &mut CopyStop,
) -> Result<(ItemOutcomeKind, Vec<DescendantLanding>), AppError> {
    // True if there is an item underneath that could not be transferred (skipped for a conflict /
    // a reparse point that was not descended into). The top level is not treated as a complete
    // copy = a Move does not delete the source.
    let mut skipped_descendant = false;
    // True if there is even one item that was converted and written out (#1874). **This too is
    // "not fully transferred"** — the written `.docx` is not the same as the native Drive document,
    // and comments, revision history and the co-editing state are lost. If a Move deleted the
    // source here, they could not be restored. It is handled the same as `skipped_descendant`
    // because the invariant to protect (a Move does not delete the source) is the same and the
    // MoveJob side already deletes only `Copied` — so no new mechanism is needed.
    let mut converted = false;
    // The scan queue (the meaning of the elements is in `CopyStop::queue`). The caller holds it, so
    // the remainder after leaving with `Err` can be read as untried (#2632).
    *stop = CopyStop::default();
    stop.queue.push((
        top_src.to_path_buf(),
        dest_dir.to_path_buf(),
        Vec::new(),
        None,
    ));
    // The first element of the queue is the top-level item itself. The rest are items underneath.
    let mut is_root = true;
    // The folders at the destination that were there before. Only in them (and where the top-level
    // item lands) can a folder underneath meet an existing item, so a tree that is created anew costs
    // no lookups (#3423).
    let mut merged_dirs: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    // The modification times of created folders are noted in `stop.dir_times` (#1486). They are
    // applied after leaving this loop — a folder's modification time advances when a child is
    // written, so setting it right after creating the folder would be lost. When leaving with
    // `Err`, the caller applies them (#2633).

    while let Some((src_path, current_dest_dir, rel_dir, listed_name)) = stop.queue.pop() {
        // Leave to the caller which item it stopped at when leaving through a later `?` (#2632).
        stop.failed = listed_name.map(|name| FailedLeaf {
            src: src_path.clone(),
            name,
            rel_dir: rel_dir.clone(),
        });
        if ctx.is_cancelled() {
            return Err(AppError::OperationCancelled);
        }

        let item = ctx.src_fs.get_item(&src_path)?;
        // The name this item goes by at the destination (#1479). The folded name takes effect for
        // **the top level only**, and children below keep the source's names — the container's name
        // changes, so the children just go in beneath it.
        let placed_name = match (is_root, top_dest_name) {
            (true, Some(name)) => name,
            _ => item.name.as_str(),
        };
        // **The name is data from the source** (#3211): an archive entry or a remote name can be
        // `..`, `x\..\..\y` or `C:x`, and joined as is it lands outside the destination (zip slip).
        // Every name that becomes a segment under the destination is decided here — the conversion
        // name and the "keep both" name below are built from `placed_name`, so they inherit the
        // check. A rejected item is listed as failed with the reason and the transfer goes on with
        // its siblings; under a folder it counts as "not fully transferred", so a Move keeps the
        // source.
        if let Err(e) = crate::domain::fs_boundary_path::check_transfer_child_name(
            placed_name,
            &current_dest_dir,
            !ctx.w_dest_fs.requires_create_before_write(),
        ) {
            log::warn!(
                "copy: not carrying {src_path:?}, because its name {placed_name:?} cannot be placed under {current_dest_dir:?}: {e}"
            );
            *processed_items += 1;
            ctx.note_failed(&src_path, &item.name, top_src, &rel_dir, &e);
            if is_root {
                return Ok((ItemOutcomeKind::NOTHING_ARRIVED, Vec::new()));
            }
            skipped_descendant = true;
            continue;
        }
        let target_path = join_child(&current_dest_dir, placed_name);
        // The row for an item that stays because another one of the transfer has its name (#3404).
        let same_name_row = || crate::domain::file_system::UnfinishedItem {
            src: src_path.clone(),
            name: item.name.clone(),
            top_src: top_src.to_path_buf(),
            rel_dir: rel_dir.clone(),
            kind: crate::domain::file_system::UnfinishedKind::SameNameInTransfer,
            landed_name: None,
        };

        if item.is_dir() {
            // Something else with the name, or a folder that was carried as a whole, is left alone.
            if conflict.protects_own_items()
                && let Some((_, OwnItem::Item(_))) =
                    same_name::own_match(conflict, ctx.dest_fs, &current_dest_dir, placed_name)
            {
                *processed_items += 1;
                ctx.note_same_name(same_name_row());
                if is_root {
                    return Ok((ItemOutcomeKind::Skipped, Vec::new()));
                }
                skipped_descendant = true;
                continue;
            }
            // Check whether the top-level folder already exists at the destination **before
            // creating it** (#2532). On path-based file systems, either the `create_dir` below
            // continues with the synthetic path as the parent even if it fails because the folder
            // exists (local `AlreadyExists` / WebDAV 405 / SFTP/FTP EEXIST / Graph `fail`), or it
            // succeeds in the first place (the marker PUT of S3 is idempotent) — either way it
            // silently merges into the user's folder, and the return value cannot tell. When it
            // cannot be confirmed, the transfer stops (#3423).
            //
            // On ID-based file systems (`requires_create_before_write`) no merge occurs: they either
            // create a new one of the same name (Google Drive) or propagate the creation failure
            // below (409 of Box).
            //
            // **An existing file with the name is left alone, and the folder is not carried** (#3423).
            // This holds on every destination, also where a file and a folder of one name can stand
            // side by side (Google Drive, S3): the owner's decision, the same as #3409. Nothing is
            // asked here, as for every folder of this route.
            let mut merges = false;
            if is_root || merged_dirs.contains(&current_dest_dir) {
                let spot = folder_spot(ctx, &current_dest_dir, placed_name, &target_path)?;
                // A link may lead to a folder (FTP lists it without following it), so it is not known
                // to be of the other kind: as before, the transfer goes on into it.
                if spot.as_ref().is_some_and(|existing| {
                    !existing.is_dir()
                        && existing.file_type != crate::domain::file_system::FileType::Symlink
                }) {
                    *processed_items += 1;
                    ctx.note_failed_with(
                        &src_path,
                        &item.name,
                        top_src,
                        &rel_dir,
                        crate::domain::file_system::FailureDetail::other_kind(),
                    );
                    if is_root {
                        return Ok((ItemOutcomeKind::NOTHING_ARRIVED, Vec::new()));
                    }
                    skipped_descendant = true;
                    continue;
                }
                merges = spot.is_some() && !ctx.w_dest_fs.requires_create_before_write();
                stop.landed |= is_root && merges;
            }
            // Create the directory, and use the "real path / real id" of the creation target as the
            // children's parent. On ID-based file systems (GD) the synthetic path becomes an invalid
            // id, so propagating the return value is mandatory.
            let mut is_created = true;
            let created_dir = match ctx
                .w_dest_fs
                .create_dir(&current_dest_dir, placed_name, None)
            {
                Ok(p) => {
                    // A folder that was there before is not something we created (#2532).
                    stop.wrote |= !merges;
                    p
                }
                // ID-based file systems cannot proceed without the parent id, so the failure is
                // propagated. File systems whose boundary-path segment is the identity (MEGA,
                // #2763) are the same — a synthetic path `parent/name` cannot be resolved as a
                // child's parent, and a folder with no content would become `Copied` although it
                // was not created.
                Err(e)
                    if ctx.w_dest_fs.requires_create_before_write()
                        || ctx.w_dest_fs.reports_landed_identity() =>
                {
                    return Err(e);
                }
                // Path-based file systems ignore the error as before and continue with the synthetic
                // path as the parent.
                //
                // It is not narrowed to `AlreadyExists` (#3211): "already exists" reaches here in a
                // different shape per FS (WebDAV 405, Graph's `fail`, SFTP / FTP EEXIST), and
                // narrowing would turn a merge into an existing remote folder into a failure. The
                // swallow can no longer lead outside the destination — `placed_name` was checked
                // above, so `target_path` is a direct child of `current_dest_dir`.
                Err(_) => {
                    is_created = false;
                    target_path.clone()
                }
            };
            // Whether an earlier folder of the transfer has this place (two names that differ only
            // in case, or two folders of Google Drive with one name).
            let meets_own = conflict.tracks_own_items()
                && matches!(
                    same_name::own_match(conflict, ctx.dest_fs, &current_dest_dir, placed_name),
                    Some((_, OwnItem::Dir(_)))
                );
            let created_dir = same_name::enter_child(
                conflict,
                ctx.dest_fs,
                &current_dest_dir,
                placed_name,
                created_dir,
            );
            if merges {
                merged_dirs.insert(created_dir.clone());
            }
            if is_created || merges {
                stop.confirm_dir(&created_dir);
            } else if !meets_own || stop.unconfirmed_dirs.contains_key(&created_dir) {
                // Where an earlier folder of the transfer was placed, that one decides whether the
                // folder is there: if it could not be created either, neither is there (PR#3455
                // review).
                stop.unconfirmed_dirs
                    .entry(created_dir.clone())
                    .or_default()
                    .push(src_path.clone());
            }

            if is_root {
                stop.root_dest = Some(created_dir.clone());
            } else if ctx.record_descendants
                || stop.landed
                || is_renamed(&src_path, &created_dir, &rel_dir)
            {
                stop.descendants.push(DescendantLanding {
                    whole: false,
                    src: src_path.clone(),
                    dest: created_dir.clone(),
                    rel_dir: rel_dir.clone(),
                });
            }

            // Note the source's modification time (#1486). The return value of `create_dir` = the
            // real path / real id, so it is the only value that can be pointed at again later, even
            // on ID-based file systems (`gdrive://{id}`).
            if ctx.preserve_dir_timestamps
                && let Some(modified) = item.last_modified
            {
                stop.dir_times.push((created_dir.clone(), modified));
            }

            // Enumerate the contents. **A failure is propagated** (#2625) — a folder that cannot be
            // enumerated may have children that cannot be carried, and silently skipping would make
            // this item `Copied` and a Move would delete the source along with it. It is aligned to
            // the same fail-fast as the failure of reading/writing a child file (the `?` below):
            // the top level becomes `Failed`, and this folder is listed as the failed leaf
            // (`cross_fs_copy_items`; #2632).
            // (The ".." item is skipped to avoid infinite recursion)
            let children =
                crate::domain::file_system::collect_directory(ctx.src_fs.as_ref(), &src_path)?;
            for child in children {
                if child.file_type == crate::domain::file_system::FileType::ParentDir {
                    continue;
                }
                // Do not descend into reparse points (junctions / symbolic links) (#1516). The local
                // file system returns a directory junction as `FileType::Directory` + attribute
                // bits, so `is_dir()` is true, and following a junction that points at its own
                // ancestor (e.g. `C:\Users\<user>\Application Data`) makes this queue grow
                // endlessly deep. Even where it could be followed to the end, the entity at the
                // link target would be transferred twice.
                //
                // The only brake is the accident of `MAX_PATH`. In the measurement (#1516; a
                // junction pointing at itself was placed directly under a `TempDir` as the starting
                // point), the enumeration returned `ERROR_PATH_NOT_FOUND` after descending 42
                // levels, and after creating 43 empty folders at the destination the whole job
                // failed by fail-fast. The queue is LIFO, so it descends from the link side, and
                // **not a single file that should have been carried is written**. If the
                // destination is a cloud, those 43 times become real API round trips as they are,
                // and all that remains is a failed job and junk folders.
                //
                // The decision is made before `get_item` — on the attributes the enumeration
                // returned — to line up with the other 5 places that recurse (folder size / sync /
                // duplicate search / search / bulk application of view properties), and on cloud
                // file systems it also saves the round trip for one link.
                //
                // A skipped item is treated as "something that could not be transferred". If a Move
                // deleted the source without carrying the link, the link itself would silently
                // vanish even though the entity at its target is untouched.
                //
                // Tags whose content can be read transparently (deduplication and the like) are
                // real entities, so they are carried rather than skipped (#2402). What is skipped
                // here is only the reparse points that cannot be read (links, AppExecLink, etc.).
                if child.is_opaque_reparse_point() {
                    skipped_descendant = true;
                    // A link that was not descended into is also listed (#1904). Not being
                    // transferred is the same as a conflict skip, and it remains true that it is
                    // **absent at the destination from the user's point of view**. The placement of
                    // a link that was not descended into is "this container's part + this
                    // container's name".
                    let mut link_rel = rel_dir.clone();
                    link_rel.push(placed_name.to_string());
                    ctx.note_skipped(&child.path, &child.name, top_src, &link_rel);
                    continue;
                }
                // A child's placement is "this container's part + this container's name". **The name
                // the container goes by at the destination** (#1479) — if the source's name were
                // pushed, the retry destination of a container folded by a flatten copy would point
                // at a folder that does not exist.
                let mut child_rel = rel_dir.clone();
                child_rel.push(placed_name.to_string());
                stop.queue
                    .push((child.path, created_dir.clone(), child_rel, Some(child.name)));
            }
        } else {
            // **Is this item converted and written out?** (#1874) The native formats of Google Drive
            // have no body bytes (#1868) and can be carried only after being converted to another
            // format with `export`.
            //
            // It is decided before calling `open_read` — **the destination's name changes**
            // (`メモ` → `メモ.docx`), so conflict detection, alternative-name numbering and
            // `create_file` all have to use this name. If decided by the original name, even when
            // `メモ.docx` already exists at the destination it would not be caught as a conflict,
            // and it would be overwritten without showing a confirmation.
            //
            // It is looked at by **this route and by D&D / paste to the outside only**. Hash
            // verification, file splitting and duplicate scanning call `open_read` directly, and
            // stopping at the diagnosis of #1868 is correct (even with the converted result as the
            // counterpart, neither the source's identity nor duplicates on Drive can be known).
            //
            // **The file system to write out with is carried along together with the plan.** If it
            // were looked up again later, we would have to write an unreachable arm for "there is a
            // plan but it cannot be written out", and an error placed there would never appear
            // while only diagnostics increased.
            //
            // **The conversion plan is also built from the folded name** (#1479). For a flatten
            // copy that places `メモ` as `2024_メモ`, the name to write out must be
            // `2024_メモ.docx`.
            let export = ctx.src_fs.as_exportable().and_then(|fs| {
                fs.export_plan(placed_name, item.subkind)
                    .map(|plan| (fs, plan))
            });
            converted |= export.is_some();
            let dest_name = export
                .as_ref()
                .map_or(placed_name, |(_, plan)| plan.file_name.as_str());
            let target_path = join_child(&current_dest_dir, dest_name);
            // The source-side material shown to the conflict dialog. **If converting, the size is
            // "unknown"** — the list's `size` is not the amount of body bytes (the order of
            // magnitude differs for Drive's native formats), and the actual number of bytes after
            // conversion is not known until the response of `open_export`. We do not take the form
            // of paying a round trip up front to find out (the download would start before asking).
            let source_side = match export {
                Some(_) => ConflictSide {
                    size: None,
                    // The source is shown as the converted file, whose name already carries an
                    // extension, so no Google-native icon extension applies (#3066).
                    subkind: None,
                    ..ConflictSide::of(&item)
                },
                None => ConflictSide::of(&item),
            };

            // Existing-item detection (conflict decision): ID-based file systems look for the entity
            // (real id) with resolve_existing. In the default case (None), it is treated as
            // path-based and the existence of the synthetic path is checked. A lookup that fails stops
            // the transfer (#3423): taken for "absent", the write would replace an item unasked.
            let existing = match ctx
                .w_dest_fs
                .resolve_existing(&current_dest_dir, dest_name)?
            {
                Some(handle) => Some(handle),
                None if !ctx.w_dest_fs.requires_create_before_write() => ctx
                    .dest_fs
                    .try_exists(&target_path)?
                    .then(|| target_path.clone()),
                None => None,
            };

            let is_source_itself = match &existing {
                // If the existing item is the source itself, it is skipped below (#2796 / #2801).
                Some(handle) => {
                    same_name::is_item_itself(ctx.src_fs.as_ref(), &src_path, ctx.dest_fs, handle)?
                }
                None => false,
            };
            // Whether an earlier item of this transfer was placed there (#3404). Then it is not the
            // user's item that the answer or the policy is about: the earlier one stays and this one
            // is listed. Only "Keep the newer one" replaces it, and only within one top-level item —
            // the source of another one may have been deleted already by a move.
            let mut replaces_own = false;
            // The row of the earlier one that this one replaces. It is still at the destination until
            // the write is opened, which truncates it, so its landing is kept until then (PR#3455
            // review).
            let mut replaced = None;
            let own = (!is_source_itself && conflict.protects_own_items())
                .then(|| same_name::own_match(conflict, ctx.dest_fs, &current_dest_dir, dest_name))
                .flatten()
                .map(|(_, own)| own);
            let in_carried_folder = !is_source_itself
                && conflict.protects_own_items()
                && existing.is_some()
                && conflict.own_items().is_whole(&current_dest_dir);
            if own.is_some() || in_carried_folder {
                let older = match own {
                    Some(OwnItem::Item(Some(placed)))
                        if placed.row.top_src == top_src
                            && item.last_modified > placed.modified =>
                    {
                        Some(placed.row.clone())
                    }
                    _ => None,
                };
                skipped_descendant = true;
                match older {
                    Some(older) => {
                        replaces_own = true;
                        replaced = Some(older);
                    }
                    None => {
                        *processed_items += 1;
                        ctx.note_same_name(same_name_row());
                        if is_root {
                            return Ok((ItemOutcomeKind::Skipped, Vec::new()));
                        }
                        continue;
                    }
                }
            }

            // If a file of the same name exists at the copy destination, ask the user and decide the
            // write destination. **What is decided here is only "where to write"; the entity is not
            // created yet** (#1878).
            //
            // The name actually used at the destination (the retry destination of a verification
            // row; #1387). Normal and overwrite use `dest_name`, and "keep both" uses the
            // alternative name. It is decided in one place together with `planned_target`.
            let mut landed_name = dest_name.to_string();
            // Whether this file's write replaces an existing destination file (#3213): the old
            // Mark of the Web survives a truncating overwrite and must be dropped below.
            let mut overwrote_existing = false;
            let planned_target = if let Some(existing_handle) = existing {
                // The comparison material is gathered **only when asking**. Gathering it even after
                // an "all ..." answer is fixed would waste the destination's `get_item` (one round
                // trip on clouds) for every item. If the existing item is the source itself (putting
                // it back into the same folder, a move that folds the items underneath where some
                // are already at the destination, a selection mixing in items of which only some are
                // at the destination, etc.), it is skipped without asking (#2796 / #2801). An
                // overwrite truncates the source at the moment the destination is opened (CREATE|
                // TRUNCATE of SFTP, STOR of FTP), and even on a file system that reads fully (WPD)
                // it merely writes the content back, and the move then deletes the same path as the
                // source — the only entity vanishes. The UI guard (`is_redundant_transfer`) rejects
                // only when every item is in place, so this is the last line of defense. If the
                // storage is different there is no identity, so it is not looked at. An alias via a
                // symbolic link is also treated as the same entity (on servers whose realpath
                // resolves links (OpenSSH etc.; what the SFTP v3 spec guarantees is only the
                // normalization of `.`/`..`), `canonicalize_path` resolves it; #2805). FTP has no
                // means of resolving, and a self-reference via an alias is missed. If the raw paths
                // match, it is settled without a round trip (even if only one side fails to
                // resolve, the same path is known to be the same. A round trip happens only when the
                // strings differ).
                //
                // **The answer for [keep both] is also made Skip before asking.** It does not
                // truncate the source, but that is not a transfer the user asked for, being "a
                // duplicate in place" — if every item is in place the UI discards the whole transfer
                // (`is_redundant_transfer`), so even for a selection where only some are in place the
                // result is aligned to the same (REST's `is_same_item` also Skips regardless of the
                // answer).
                //
                // Even with a different spelling it can be the same item (on a case-insensitive
                // SFTP / FTP server, when the destination was opened with a spelling that differs
                // only in case; #2804). Only when the path comparison misses is the file system made
                // to confirm — the round trip is paid only for conflicting items. It is limited to
                // the same instance because two paths are asked of a single file system.
                let resolution = if is_source_itself {
                    if conflict.tracks_own_items() {
                        // It comes before the other items of the transfer (#3404).
                        conflict.own_items_mut().note(
                            &current_dest_dir,
                            dest_name,
                            OwnItem::Item(None),
                        );
                    }
                    ConflictResolution::Skip
                } else if replaces_own {
                    ConflictResolution::Overwrite
                } else {
                    let info = if conflict.needs_conflict_info() {
                        conflict_info(ctx, dest_name, source_side, &existing_handle)
                    } else {
                        ConflictInfo::named(dest_name)
                    };
                    conflict.resolve(&info)
                };
                // **A file does not overwrite a folder** (#3423): both stay, and the item is listed. It
                // is decided before the source is opened. The kind is read once the answer is known,
                // so only an overwrite pays for it; a lookup that fails stops the transfer, because
                // it must not be taken for a file. An own item being replaced is known to be a file.
                if matches!(resolution, ConflictResolution::Overwrite)
                    && !replaces_own
                    && ctx.dest_fs.get_item(&existing_handle)?.is_dir()
                {
                    conflict.withdraw_overwrite();
                    *processed_items += 1;
                    ctx.note_failed_with(
                        &src_path,
                        &item.name,
                        top_src,
                        &rel_dir,
                        crate::domain::file_system::FailureDetail::other_kind(),
                    );
                    if is_root {
                        return Ok((ItemOutcomeKind::NOTHING_ARRIVED, Vec::new()));
                    }
                    skipped_descendant = true;
                    continue;
                }
                match resolution {
                    // Overwrite the existing handle (real id). No new id is created, so no duplicate
                    // arises. For the top level it is noted as a per-item landing (#2532) — with only
                    // the job-wide `ConflictResolver::overwrote`, the Undo / Redo split cannot tell
                    // which item to drop from the record.
                    ConflictResolution::Overwrite => {
                        stop.landed |= is_root;
                        overwrote_existing = true;
                        PlannedWriteTarget::Resolved(existing_handle)
                    }
                    // Leave the existing one as is, and write a new one under an alternative name such
                    // as `foo~1.txt` (#801). The name generation rule and the existing-item check
                    // according to file system capabilities are held as a single source by
                    // `application::unique_name` (for flat-ID file systems the `exists` of a
                    // synthetic path is always false, so `resolve_existing` is used; #774).
                    ConflictResolution::KeepBoth => {
                        let unique = crate::application::unique_name::resolve_duplicate_name(
                            dest_name,
                            |n| {
                                crate::application::unique_name::name_exists(
                                    ctx.dest_fs,
                                    &current_dest_dir,
                                    n,
                                )
                            },
                        );
                        landed_name = unique.clone();
                        if ctx.w_dest_fs.requires_create_before_write() {
                            PlannedWriteTarget::ToCreate(unique)
                        } else {
                            PlannedWriteTarget::Resolved(join_child(&current_dest_dir, &unique))
                        }
                    }
                    ConflictResolution::Skip => {
                        *processed_items += 1;
                        // **Note which item was left out** (#1904). The top level and the items
                        // underneath appear in the same list, so it is recorded in this one place —
                        // if not placed before the `is_root` branch, only the top-level skip would
                        // drop out of the list.
                        ctx.note_skipped(&src_path, &item.name, top_src, &rel_dir);
                        // The skip of a top-level file is recorded as a skip of the whole item.
                        if is_root {
                            return Ok((ItemOutcomeKind::Skipped, Vec::new()));
                        }
                        // The skip of a file underneath: by not treating the top level (directory) as
                        // a complete copy, prevent a Move from deleting the source directory and
                        // losing uncopied items.
                        skipped_descendant = true;
                        is_root = false;
                        continue;
                    }
                    ConflictResolution::Cancel => return Err(AppError::OperationCancelled),
                }
            } else if ctx.w_dest_fs.requires_create_before_write() {
                // ID-based file systems create the entity, obtain the real id, and then write.
                PlannedWriteTarget::ToCreate(dest_name.to_string())
            } else {
                PlannedWriteTarget::Resolved(target_path.clone())
            };

            // A file the destination cannot hold is refused **before the source is read** (#3375): a
            // zip entry or a cloud file would otherwise be decompressed / downloaded in full only to
            // be turned away by `open_write`. It comes after the conflict resolution (a skipped file
            // or a cancel is never asked) and before `create_file`, so nothing is created. The name
            // is the landing one (`landed_name`: the unique name of "keep both", else `dest_name`).
            // A converted item (`export`) has no known size, so it is left to `open_write`.
            if export.is_none() {
                ctx.w_dest_fs
                    .check_fits(&current_dest_dir, &landed_name, item.size)?;
            }

            // copy file content (per-file progress)
            // **The denominator for an item to be converted is not filled with the list's `size`**
            // (#1874). Drive returns a `size` even for native formats, but it is not the amount of
            // body bytes, and differs in order of magnitude from the actual bytes of `export`
            // (measured: 3,032,344 against 25,403 = about 119 times). If put in here, the bar
            // overshoots with the first chunk. The true total is announced by the response of
            // `open_export` (`Content-Length`), so until then it is 0 = "a notification without byte
            // progress" (the convention of `ByteProgressScope::Item`).
            let mut file_total_bytes = match export {
                Some(_) => 0,
                None => item.size,
            };
            let mut file_processed_bytes: u64 = 0;

            (ctx.progress_callback)(crate::domain::file_system::ProgressInfo {
                total_items: ctx.total_items,
                processed_items: *processed_items,
                total_bytes: file_total_bytes,
                processed_bytes: 0,
                current_item_name: item.name.clone(),
                byte_scope: crate::domain::file_system::ByteProgressScope::Item,
            });

            // An item to be converted is opened with `export` (#1874). The reason **the actual bytes
            // the response announced can be received here** is that `open_read` comes before
            // `open_write` (#1878) — in the reverse order, the true total would be known only after
            // the upload has started, too late for both the progress and the size hint. If it was
            // not announced (chunked transfer), it stays 0 = carried with an unknown total.
            let mut reader = match &export {
                Some((exportable, plan)) => {
                    let (reader, size) =
                        exportable.open_export(&src_path, plan, &|| ctx.is_cancelled())?;
                    // A cancellation that came while the export was being prepared (Google Vids
                    // can wait for minutes, #3079) must stop the item **before** the destination
                    // is touched: the answer may still have succeeded, and an overwrite opens the
                    // existing file with truncation, which the transfer loop would notice only
                    // after the old content is gone (PR#3189 review P2).
                    if ctx.is_cancelled() {
                        return Err(AppError::OperationCancelled);
                    }
                    file_total_bytes = size.unwrap_or(0);
                    reader
                }
                // If the source is an archive, `ArchiveFileSystem` asks for the key here (#2187).
                // Other file systems are the same as `open_read` by the default implementation.
                None => ctx
                    .src_fs
                    .open_read_with_password(&src_path, ctx.password_source)?,
            };
            // **A file system (WPD; #2796) that, within the same instance, cannot write unless the
            // read of the source is closed** reads the source fully into a temporary file, drops the
            // reader, and only then touches the destination. The set-aside rename of an overwrite,
            // `create_file` and `open_write` all run after this, so none of them steps into the
            // "download left open" state that is rejected with `ERROR_BUSY`.
            //
            // Progress is kept monotonic in a single bar: the denominator is "the length read fully
            // × 2", with 0..len while reading fully and len..2len for writing (`progress_offset`).
            // Before reading fully the length is not known, so it is shown as `item.size * 2` (for an
            // item to be converted with an unknown total it stays 0 = no byte progress).
            let mut spooled_len: Option<u64> = None;
            let mut progress_offset: u64 = 0;
            if ctx.spools_source() {
                let spool_total = file_total_bytes.saturating_mul(2);
                let (file, len) = crate::application::source_spool::spool_source(
                    &mut *reader,
                    &|| ctx.is_cancelled(),
                    &mut |read| {
                        (ctx.progress_callback)(crate::domain::file_system::ProgressInfo {
                            total_items: ctx.total_items,
                            processed_items: *processed_items,
                            total_bytes: spool_total,
                            processed_bytes: read,
                            current_item_name: item.name.clone(),
                            byte_scope: crate::domain::file_system::ByteProgressScope::Item,
                        });
                    },
                )?;
                drop(reader);
                reader = Box::new(file);
                spooled_len = Some(len);
                progress_offset = len;
                file_total_bytes = len.saturating_mul(2);
            }
            // **The destination's entity is created only after `open_read` has succeeded** (#1878).
            // Flat-id file systems need the real id to point at the write destination, so it has to
            // be created before `open_write`, but if that is placed before `open_read`, then when the
            // source could not be read, only **a 0-byte container whose name is even correct** is
            // left at the destination (Google Drive's native format #1868 / Box's web_link #1864 /
            // connection loss or quota exceeded). To the user it looks like "copied but the content
            // is empty", which is worse than the failure itself.
            //
            // We do not take the form of deleting after a failure — a transfer does not roll back
            // automatically; it leaves the partial result and records only the reversible part for
            // manual Undo (#544 / PR#575; following Explorer). **Not creating it in the first
            // place** fits the policy better. Even when the order is swapped, the conflict
            // resolution (including alternative-name numbering) was finished above, and what is
            // passed to `create_file` is the resolved name and `current_dest_dir` — neither changes
            // across `open_read`.
            let write_target = match planned_target {
                PlannedWriteTarget::Resolved(path) => path,
                PlannedWriteTarget::ToCreate(name) => {
                    let created = ctx.w_dest_fs.create_file(&current_dest_dir, &name, None)?;
                    stop.wrote = true;
                    created
                }
            };
            // The size hint is **that of the byte stream being carried**. Passing the list's `size`
            // for an item to be converted would build a `Content-Range` with a wrong total if the
            // destination is a cloud (#1874). When `Content-Length` could not be obtained it is
            // `None` = "unknown", and falls to the default route where the resumable session settles
            // the end with `is_last`.
            //
            // For an item whose source was read fully (#2796) the actual length is settled, so that
            // is passed. The denominator `file_total_bytes` is twice the length, so it is not used
            // for the hint.
            let write_size_hint = match (spooled_len, &export) {
                (Some(len), _) => Some(len),
                (None, Some(_)) => (file_total_bytes > 0).then_some(file_total_bytes),
                (None, None) => Some(item.size),
            };
            let mut writer =
                ctx.w_dest_fs
                    .open_write(&write_target, write_size_hint, None, None)?;
            if let Some(older) = replaced.take() {
                if let Some(cell) = ctx.verify_pairs {
                    cell.borrow_mut().retain(|pair| pair.src != older.src);
                }
                stop.descendants.retain(|landing| landing.src != older.src);
                ctx.note_same_name(older);
            }
            // Once opened, an entity can remain at the destination even if it fails from here on —
            // path-based ones get an empty entity at the moment of opening (truncated if it is an
            // overwrite), and upload-session ones are also finalized once the write handle is dropped
            // (`DropboxWriter::drop`; #1080).
            stop.wrote = true;

            let mut chunk = [0u8; 8192];
            loop {
                if ctx.is_cancelled() {
                    return Err(AppError::OperationCancelled);
                }
                let n = reader.read(&mut chunk).map_err(AppError::Io)?;
                if n == 0 {
                    break;
                }
                writer.write_all(&chunk[..n]).map_err(AppError::Io)?;
                file_processed_bytes += n as u64;

                (ctx.progress_callback)(crate::domain::file_system::ProgressInfo {
                    total_items: ctx.total_items,
                    processed_items: *processed_items,
                    total_bytes: file_total_bytes,
                    processed_bytes: progress_offset + file_processed_bytes,
                    current_item_name: item.name.clone(),
                    byte_scope: crate::domain::file_system::ByteProgressScope::Item,
                });
            }
            writer.flush().map_err(AppError::from_io)?;
            // **Drop the write handle first** (#1827). It is not necessarily `flush()` that settles the
            // destination's entity — `DropboxWriter::drop` finalizes the upload session here
            // (`finish(false)`; #1080). Writing the time before dropping would target an entity that
            // does not exist yet / is about to be replaced.
            drop(writer);
            // The landing to put in the results. On file systems whose boundary-path segment is the
            // identity (MEGA, #2763), the synthetic path `parent/name` built before writing does not
            // become the key of a list row (both a new file and an overwrite get a new handle). It is
            // re-resolved to the boundary path of the node that was written, so that tag following
            // can build the destination key from it. It is resolved **before the next write** (the
            // file system notes only the immediately preceding write per thread).
            let landed_at = landed_dest(ctx.w_dest_fs, &write_target);
            stop.confirm_dir(&current_dest_dir);
            // Mark the landed file with the source's zone (#3213). Without it, a program or macro
            // document carried out of an archive / remote / cloud FS would open without SmartScreen
            // or Office's block, as the Open fetch's copy (#2896) already does.
            //
            // **It must come before restoring the modification time**: writing a named stream
            // updates the file's LastWriteTime (measured on NTFS, 2026-11-23), which would undo the
            // restore below.
            //
            // Best effort: a failure (a FAT / non-ADS destination, a denied write) is only logged and
            // must not fail the copy, as in Explorer.
            //
            // A source with no mark landing on an overwritten file must also drop the replaced
            // file's mark (PR#3237 review): truncating the body leaves the named stream alone, so
            // the stale mark would otherwise keep describing content it never came with.
            match ctx.src_fs.fetched_copy_zone(&src_path) {
                Some(zone) => {
                    if let Err(e) = ctx.w_dest_fs.write_zone_identifier(&write_target, zone) {
                        log::warn!(
                            "copy: could not write the Mark of the Web on {write_target:?}: {e}"
                        );
                    }
                }
                None if overwrote_existing && ctx.w_dest_fs.supports_zone_identifier_removal() => {
                    if let Err(e) = ctx.w_dest_fs.remove_zone_identifier(&write_target) {
                        log::warn!(
                            "copy: could not remove the old Mark of the Web on {write_target:?}: {e}"
                        );
                    }
                }
                None => {}
            }
            // Restore the source's modification time to the destination (#1827). The value is what
            // `get_item` returned before carrying, so no round trip is added on the source side.
            //
            // **Unlike folders (`preserve_dir_timestamps`), there is no settings branch here.**
            // Native transfers already preserve the modification time without a setting, so
            // splitting by a setting would make the result of the same copy operation differ by
            // route. The decision of whether the destination accepts times goes through only the one
            // path inside `apply_file_modified` — looking it up first here would put the same rule in
            // 2 places, with only one of them getting fixed.
            //
            // Finish it **before reporting the completion progress**. If the destination is Google
            // Drive it is a one-round-trip PATCH, so placing it after would show "complete" while
            // communication continues.
            if let Some(modified) = item.last_modified {
                transfer_timestamps::apply_file_modified(ctx.dest_fs, &write_target, modified);
            }
            if conflict.tracks_own_items() {
                let details =
                    (conflict.unattended() == Some(UnattendedPolicy::KeepNewer)).then(|| {
                        Box::new(OwnFile {
                            modified: item.last_modified,
                            row: same_name_row(),
                        })
                    });
                conflict.own_items_mut().note(
                    &current_dest_dir,
                    &landed_name,
                    OwnItem::Item(details),
                );
            }
            *processed_items += 1;
            // Report progress after flush() completes (after the HTTP upload completes on cloud file
            // systems). When processed_items == total_items, is_complete = true and the throttle is
            // bypassed.
            (ctx.progress_callback)(crate::domain::file_system::ProgressInfo {
                total_items: ctx.total_items,
                processed_items: *processed_items,
                total_bytes: file_total_bytes,
                processed_bytes: progress_offset + file_processed_bytes,
                current_item_name: item.name.clone(),
                byte_scope: crate::domain::file_system::ByteProgressScope::Item,
            });

            // Push onto the targets of the post-copy verification (#1387). Only files whose writing
            // finished pass this point — skips (the `continue` / `return` above) and failures (`?`)
            // do not come here. Items that were converted and written out are not pushed, because
            // they cannot be compared with the source's bytes.
            if let Some(cell) = ctx.verify_pairs
                && export.is_none()
            {
                cell.borrow_mut()
                    .push(crate::application::copy_verify::VerifyPair {
                        src: src_path.clone(),
                        // The node that was written itself (#2763). MEGA can have nodes of the same
                        // name side by side, so looking up by the synthetic path's name could verify a
                        // different node. On other file systems it is the same as `write_target`.
                        dest: landed_at.clone(),
                        name: item.name.clone(),
                        dest_name: landed_name.clone(),
                        top_src: top_src.to_path_buf(),
                        rel_dir: rel_dir.clone(),
                    });
            }

            if is_root {
                stop.root_dest = Some(landed_at);
            } else if ctx.record_descendants
                || stop.landed
                || is_renamed(&src_path, &landed_at, &rel_dir)
            {
                stop.descendants.push(DescendantLanding {
                    whole: false,
                    src: src_path.clone(),
                    dest: landed_at,
                    rel_dir: rel_dir.clone(),
                });
            }
        }

        is_root = false;
    }
    stop.failed = None;

    // Restore the folders' modification times **after** everything underneath has been written
    // (#1486). The tree of one top-level item is complete here, so at this position later writes
    // cannot overwrite the times (the next top-level item writes into a different folder and does
    // not touch this tree that has already been carried).
    transfer_timestamps::apply_modified(ctx.dest_fs, &std::mem::take(&mut stop.dir_times));

    // If the loop ran to completion, the copy succeeded. root_dest is normally always set (unless
    // the input is empty, it is set by the first element). Fall back to a synthetic path on the
    // safe side.
    let dest = stop.root_dest.take().unwrap_or_else(|| {
        let name = top_src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        join_child(dest_dir, &name)
    });
    // **Leftovers take priority.** If converted items and conflict skips are mixed in the same
    // tree, it is `CopiedPartial` — "not fully transferred" is the stronger constraint, and it
    // should be dropped from the Undo record too (the destination's tree does not correspond to the
    // source's tree).
    //
    // A landing on an existing item (#2532) comes after conversion. Conversion is the mark that
    // protects "a Move does not delete the source", while a landing only means "do not put it in the
    // Undo record as an undoable item" — a converted item leaves its source, so the Move record
    // becomes one that cannot be undone anyway through `move_source_retained`.
    let landed = stop.landed;
    let descendants = std::mem::take(&mut stop.descendants);
    let paired = ctx.record_descendants || landed;
    // Without pairing, only the children that landed under another name are in the list (#3451).
    // It is handed over as it is also for a complete arrival: `add_streaming` files it apart from
    // the full pairs of an ID-based side (`renamed_below`), and `paired` of `CopiedPartial` tells
    // the reader which of the two a list is.
    let kind = if skipped_descendant {
        ItemOutcomeKind::CopiedPartial {
            dest,
            merged: landed,
            paired,
        }
    } else if converted {
        ItemOutcomeKind::Converted { dest }
    } else if landed {
        ItemOutcomeKind::Landed { dest }
    } else {
        ItemOutcomeKind::Copied { dest }
    };
    Ok((kind, descendants))
}

/// Whether an item below a top-level one landed under another name than that of the source, or in a
/// folder that did (#3444): it met another item of the same transfer.
fn is_renamed(src: &std::path::Path, landed: &std::path::Path, rel_dir: &[String]) -> bool {
    use crate::application::tag_follow::names_of;
    names_of(src, rel_dir.len()) != names_of(landed, rel_dir.len())
}

/// The landing, to put in the results, of `written`, whose writing has finished (#2763).
///
/// For file systems whose boundary-path segment is the identity ([`reports_landed_identity`]), the
/// boundary path of the node that was written is re-resolved with [`landed_identity`]. Other file
/// systems use `written` as is (behavior unchanged).
///
/// If it cannot be resolved, the synthetic path is recorded as is (the file system resolves it by
/// name in this form for Undo too). If the write succeeded, the handle is in the receptacle, and
/// the pick-up happens before the next write on the same thread, so this is not expected to
/// happen. If it does, tag following does not follow results whose tail is in the form of a name —
/// but a name of 8 alphanumeric characters (`Makefile`) cannot be told apart from a handle by form,
/// and could follow a key that does not exist. That is why it is left with `log::error!`.
///
/// [`reports_landed_identity`]: crate::domain::file_system::WritableFileSystem::reports_landed_identity
/// [`landed_identity`]: crate::domain::file_system::WritableFileSystem::landed_identity
fn landed_dest(
    w_dest_fs: &dyn crate::domain::file_system::WritableFileSystem,
    written: &std::path::Path,
) -> PathBuf {
    if !w_dest_fs.reports_landed_identity() {
        return written.to_path_buf();
    }
    w_dest_fs.landed_identity(written).unwrap_or_else(|| {
        log::error!(
            "cannot resolve the landing of the written item (the results keep the synthetic path): {}",
            written.display()
        );
        written.to_path_buf()
    })
}

/// Whether a cross-file-system transfer notes the landing of every item underneath
/// (`ItemOutcome::descendants` in full, and so `TransferUndoInfo::descendant_items`), rather than
/// only the children that landed under another name (`TransferUndoInfo::renamed_below`, #3451).
///
/// A destination whose boundary-path segment is the identity (MEGA, #2763) is also noted. A
/// child's key cannot be built by appending a name to the top's key (the child also gets a new
/// handle). It is also noted when the source is such a file system (#2764) — the segment of
/// the source children's keys is a handle, and cannot be swapped for the destination's name
/// segment by prefix. This is the single source of that decision.
pub(crate) fn records_descendants(
    src_fs: &dyn FileSystem,
    w_dest_fs: &dyn crate::domain::file_system::WritableFileSystem,
) -> bool {
    w_dest_fs.requires_create_before_write()
        || w_dest_fs.reports_landed_identity()
        || keys_go_by_identity(src_fs)
}

/// Whether the keys below an item of `fs` are identities (a flat ID, a MEGA handle) rather than
/// names below the item's path, so that a child's path cannot be built from the item's path and
/// the child's name (#2531 / #2764; the source side of [`records_descendants`], also read by the
/// Redo of a copy, #3461).
pub(crate) fn keys_go_by_identity(fs: &dyn FileSystem) -> bool {
    fs.as_writable()
        .is_some_and(|w| w.requires_create_before_write() || w.reports_landed_identity())
}

/// Streaming copy between different file systems (or when native transfer is not supported).
///
/// It records the result (`ItemOutcome`) for each top-level item into a `Vec` and returns it. Even
/// if an error occurs midway, it returns `Err` while keeping the results of the items that
/// succeeded / were skipped up to that point (fail-fast). The caller (`MoveJob`) uses these results
/// to delete "only the items whose copy succeeded".
///
/// `preserve_dir_timestamps` is whether to align the modification time of created folders with the
/// source (#1486). The job carries the value resolved from settings.
///
/// `password_source` is where to obtain the keys of encrypted archives (#2187). It is consulted
/// only when the source is an archive (`ArchiveFileSystem`) and an encrypted entry is hit — routes
/// that passed `None` (folder sync) do not ask.
///
/// `verify_pairs` is where to note the `(source, landing)` of files whose writing finished (#1387).
/// It is pushed to only when `Some`. Skipped, failed and converted-and-written items are not
/// pushed.
///
/// **Write batch (#1477).** The whole thing is sandwiched between [`begin_write_batch`] and
/// [`commit_write_batch`] of the destination file system (commit is done even when it ends by
/// cancellation or failure). Formats that rewrite the whole, like archives, hold the writes in
/// between provisionally and settle them in one go at commit, so if commit fails, **not a single
/// item at the destination has been settled** — items that had been treated as successful are put
/// back to `Failed { wrote: false }` so that a Move does not delete the source. If begin fails, it
/// returns without writing anything.
///
/// [`begin_write_batch`]: crate::domain::file_system::WritableFileSystem::begin_write_batch
/// [`commit_write_batch`]: crate::domain::file_system::WritableFileSystem::commit_write_batch
#[allow(clippy::too_many_arguments)]
pub(crate) fn cross_fs_copy_items(
    srcs: Vec<PathBuf>,
    src_names: Option<&[String]>,
    dest_names: Option<&[Option<String>]>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    progress_callback: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    conflict: &mut ConflictResolver,
    preserve_dir_timestamps: bool,
    password_source: crate::domain::file_system::PasswordSource<'_>,
    verify_pairs: Option<&std::cell::RefCell<Vec<crate::application::copy_verify::VerifyPair>>>,
) -> (
    Vec<ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
) {
    let Some(w_dest_fs) = dest_fs.as_writable() else {
        return (
            Vec::new(),
            Vec::new(),
            Err(AppError::Io(
                ErrorDetail::key("error-detail-fs-no-write")
                    .into_io(std::io::ErrorKind::Unsupported),
            )),
        );
    };
    // If begin fails, nothing was written (commit is not called either).
    if let Err(e) = w_dest_fs.begin_write_batch() {
        return (Vec::new(), Vec::new(), Err(e));
    }
    let srcs_for_names = srcs.clone();
    let (mut outcomes, mut unfinished, result) = cross_fs_copy_items_in_batch(
        srcs,
        src_names,
        dest_names,
        src_fs,
        dest_dir,
        dest_fs.clone(),
        progress_callback,
        cancellation_token,
        conflict,
        preserve_dir_timestamps,
        password_source,
        verify_pairs,
    );
    let Err(ce) = w_dest_fs.commit_write_batch() else {
        return (outcomes, unfinished, result);
    };
    // commit failed: not a single provisionally held write has been settled.
    for (index, outcome) in outcomes.iter_mut().enumerate() {
        let was_written = matches!(
            outcome.kind,
            ItemOutcomeKind::Copied { .. }
                | ItemOutcomeKind::CopiedPartial { .. }
                | ItemOutcomeKind::Converted { .. }
                | ItemOutcomeKind::Landed { .. }
        );
        match outcome.kind {
            ItemOutcomeKind::Failed { .. } => {
                outcome.kind = ItemOutcomeKind::NOTHING_ARRIVED;
                outcome.descendants.clear();
            }
            _ if was_written => {
                outcome.kind = ItemOutcomeKind::NOTHING_ARRIVED;
                outcome.descendants.clear();
                let top_src = outcome.src.clone();
                unfinished.push(crate::domain::file_system::UnfinishedItem {
                    top_src: top_src.clone(),
                    src: top_src.clone(),
                    name: top_level_name(
                        src_names,
                        index,
                        srcs_for_names.get(index).unwrap_or(&top_src),
                    ),
                    rel_dir: Vec::new(),
                    kind: crate::domain::file_system::UnfinishedKind::Failed {
                        detail: crate::domain::file_system::FailureDetail::of(&ce),
                    },
                    landed_name: None,
                });
            }
            _ => {}
        }
    }
    if let Some(pairs) = verify_pairs {
        pairs.borrow_mut().clear();
    }
    (outcomes, unfinished, Err(ce))
}

#[allow(clippy::too_many_arguments)]
fn cross_fs_copy_items_in_batch(
    srcs: Vec<PathBuf>,
    // The display names of the top-level items (same order as `srcs`). Used for the name column of
    // the list (#1904). **They cannot be derived from `srcs`** — on flat-id file systems
    // `file_name()` returns an id. Callers that have no names (folder sync) pass `None`.
    src_names: Option<&[String]>,
    // The names the top-level items **go by at the destination** (same order as `srcs`; #1479).
    // `None` keeps the source's name = the conventional placement. Only flatten copy / flatten move
    // fill it.
    dest_names: Option<&[Option<String>]>,
    src_fs: Arc<dyn FileSystem>,
    dest_dir: PathBuf,
    dest_fs: Arc<dyn FileSystem>,
    progress_callback: &(dyn Fn(crate::domain::file_system::ProgressInfo) + Send + Sync),
    cancellation_token: Option<&std::sync::atomic::AtomicBool>,
    conflict: &mut ConflictResolver,
    preserve_dir_timestamps: bool,
    password_source: crate::domain::file_system::PasswordSource<'_>,
    verify_pairs: Option<&std::cell::RefCell<Vec<crate::application::copy_verify::VerifyPair>>>,
) -> (
    Vec<ItemOutcome>,
    Vec<crate::domain::file_system::UnfinishedItem>,
    Result<(), AppError>,
) {
    let mut outcomes = Vec::with_capacity(srcs.len());

    let Some(w_dest_fs) = dest_fs.as_writable() else {
        return (
            outcomes,
            Vec::new(),
            Err(AppError::Io(
                ErrorDetail::key("error-detail-fs-no-write")
                    .into_io(std::io::ErrorKind::Unsupported),
            )),
        );
    };

    let ctx = CrossFsCtx {
        src_fs: &src_fs,
        dest_fs: dest_fs.as_ref(),
        w_dest_fs,
        progress_callback,
        cancellation_token,
        total_items: srcs.len(),
        preserve_dir_timestamps,
        password_source,
        unfinished: std::cell::RefCell::new(Vec::new()),
        record_descendants: records_descendants(&*src_fs, w_dest_fs),
        verify_pairs,
    };

    let mut processed_items = 0;
    // The failed leaf underneath and the untried items underneath, for when `copy_one_item`
    // returned `Err` (#2632).
    let mut stop = CopyStop::default();
    let mut rest = srcs.into_iter().enumerate();
    while let Some((index, top_src)) = rest.next() {
        let top_dest_name = dest_names
            .and_then(|names| names.get(index))
            .and_then(|name| name.as_deref());
        match copy_one_item(
            &ctx,
            &top_src,
            top_dest_name,
            &dest_dir,
            &mut processed_items,
            conflict,
            &mut stop,
        ) {
            Ok((kind, descendants)) => outcomes.push(ItemOutcome {
                src: top_src,
                kind,
                descendants,
            }),
            Err(e) => {
                let (arrived, descendants) = stop
                    .take_arrived(
                        ctx.record_descendants,
                        matches!(e, AppError::OperationCancelled),
                    )
                    .map_or_else(Default::default, |(arrival, descendants)| {
                        (Some(Box::new(arrival)), descendants)
                    });
                // **Failed items go into the list too** (#1904). The reason exists only in this `e` —
                // `ItemOutcomeKind::Failed` holds no reason, so if not picked up here, "what
                // happened" would be folded into the single error of the completion notification and
                // not tied to an item.
                //
                // The reason is carried as `(key, arguments)` **without flattening it to a string**.
                // The `Display` of `AppError` is an English-only string for developers, and showing it
                // as is would line up English even in ja (#1652).
                //
                // **Cancellation is not put in.** When the user stops at the conflict dialog,
                // `copy_one_item` also returns `Err`, but that is not "an item that could not be
                // carried" but "the user stopped the operation" — listing it as "failed" would show
                // something the user stopped themselves as a failure.
                //
                // On an interruption the folders' modification times are not written back either
                // (#2633) — the user stopped it, so no hand is added to the destination (a round trip
                // if it is a cloud) (the same convention as `remove_emptied_sources`). That what was
                // created / written remains is carried by `wrote` (material for discarding Redo).
                if matches!(e, AppError::OperationCancelled) {
                    outcomes.push(ItemOutcome {
                        src: top_src,
                        kind: ItemOutcomeKind::Failed {
                            wrote: stop.wrote,
                            arrived,
                        },
                        descendants,
                    });
                    return (outcomes, ctx.unfinished.into_inner(), Err(e));
                }
                // Write back the modification times of the folders created up to the failure (#1486 /
                // #2633). Writing into this tree ends here (fail-fast, so later items are not carried
                // either), so it has the same standing as when it ran to completion. The native route
                // also writes back to the results of a transfer that failed midway
                // (`restore_native_dir_times`).
                //
                // The write-back itself is also an actual change (PR#2659 review P2). If it fails right
                // after merging into an existing folder, nothing was created (`wrote` is not set), yet
                // the existing folder's time changes.
                stop.wrote |= transfer_timestamps::apply_modified(ctx.dest_fs, &stop.dir_times);
                // If the failure is underneath the top level, name that leaf (folder / file) (#2632).
                // A failure of the top level itself is the top-level row as before.
                let (src, name, rel_dir) = match stop.failed.take() {
                    Some(leaf) => (leaf.src, leaf.name, leaf.rel_dir),
                    None => (
                        top_src.clone(),
                        top_level_name(src_names, index, &top_src),
                        Vec::new(),
                    ),
                };
                ctx.unfinished
                    .borrow_mut()
                    .push(crate::domain::file_system::UnfinishedItem {
                        // `top_src` is always the top-level item — it does not change even when the
                        // failure is underneath. The consumers (`sources_cleared_by_verify` / the
                        // owner lookup for the retry) link by this.
                        top_src: top_src.clone(),
                        src,
                        name,
                        rel_dir,
                        kind: crate::domain::file_system::UnfinishedKind::Failed {
                            detail: crate::domain::file_system::FailureDetail::of(&e),
                        },
                        landed_name: None,
                    });
                // Also list the **items underneath that had not been tried yet** in the same top level
                // (#2632). The retry of a row that names a leaf carries only that leaf, so if dropped
                // here the untried siblings would vanish from both the list and the retry. Selecting
                // them all alongside the failed row completes the tree.
                ctx.unfinished
                    .borrow_mut()
                    .extend(stop.take_untried().into_iter().map(|leaf| {
                        crate::domain::file_system::UnfinishedItem {
                            top_src: top_src.clone(),
                            src: leaf.src,
                            name: leaf.name,
                            rel_dir: leaf.rel_dir,
                            kind: crate::domain::file_system::UnfinishedKind::NotAttempted,
                            landed_name: None,
                        }
                    }));
                // **Also list the subsequent top-level items** (#2638). Since it stopped by
                // fail-fast, they were never tried — if dropped, they would appear in neither the
                // list nor the retry. Cancellation has already returned above, so it does not come
                // here (the same convention as #2632).
                ctx.unfinished.borrow_mut().extend(rest.map(|(i, path)| {
                    crate::domain::file_system::UnfinishedItem {
                        top_src: path.clone(),
                        name: top_level_name(src_names, i, &path),
                        src: path,
                        rel_dir: Vec::new(),
                        kind: crate::domain::file_system::UnfinishedKind::NotAttempted,
                        landed_name: None,
                    }
                }));
                outcomes.push(ItemOutcome {
                    src: top_src,
                    kind: ItemOutcomeKind::Failed {
                        wrote: stop.wrote,
                        arrived,
                    },
                    descendants,
                });
                return (outcomes, ctx.unfinished.into_inner(), Err(e));
            }
        }
    }

    (outcomes, ctx.unfinished.into_inner(), Ok(()))
}

/// The display name of a top-level item for the list (#1904). `src_names` if there is one,
/// otherwise the tail of the path. **Deriving it from the path is the last resort** — on flat-id
/// file systems `file_name()` returns an id.
fn top_level_name(src_names: Option<&[String]>, index: usize, path: &std::path::Path) -> String {
    src_names
        .and_then(|names| names.get(index).cloned())
        .unwrap_or_else(|| {
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned()
        })
}

#[cfg(test)]
#[path = "job_manager_test.rs"]
mod tests;
