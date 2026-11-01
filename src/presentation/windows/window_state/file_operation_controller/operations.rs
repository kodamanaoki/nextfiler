use super::FileOperationController;
use super::context::OperationContext;
use super::copy_dir_tree::NoTarget;
use crate::application::batch_rename::{BatchRenameUndo, RenamedEntry};
use crate::application::job_manager::{DirTreeRoot, DuplicateNameResolveRequest, file_op};
use crate::application::tag_follow::TagSourceKeys;
use crate::domain::archive_format::{ArchiveFormat, CompressOptions};
use crate::domain::confirm_policy::ConfirmableOp;
use crate::domain::drop_target::{
    DropEligibility, all_same_filesystem, evaluate_drop, is_redundant_transfer,
};
use crate::domain::file_system::{
    Descend, SubtreeFilter, TransferPlacement, TransferSource, is_same_filesystem,
    is_same_shell_backend,
};
use crate::domain::fs_boundary_path::join_child;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::{
    DragStartPlan, DropDestination, DropEffectKind, DropMenuItems, PendingDrop,
};
use crate::presentation::dialogs::file_operation_dialog::{CompressChoice, TransferVerifyRow};
use crate::presentation::itemviews::clipboard::history::{HistoryPayload, VirtualHistorySource};
use crate::presentation::itemviews::clipboard::path_text::{
    PathFormat, PathFormatter, PathTextKind, SelectedEntry,
};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::FocusedPane;
use crate::presentation::windows::window_state::OpLabel;
use crate::presentation::windows::window_state::PendingInlineEdit;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::op_label::summarize_targets;
use crate::presentation::windows::window_state::popup_host;
use crate::presentation::windows::window_state::state::{
    FrozenDragSource, PendingEnterCreatedDir, PendingMoveIntoNewDir, PendingPasteMove,
    PinnedDragSource, WindowState,
};
use crate::presentation::windows::window_state::tree_controller::TreeController;
use crate::presentation::windows::window_state::undo_controller::{
    CreateKind, JobHistoryContext, OperationRecord, PendingCreateFile, PendingLink, UndoController,
    tree_node_parent_location,
};
use crate::presentation::windows::window_state::{
    NavigationController, RolesController, StatusUiController, TagController,
};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;

/// A pair of the **target** of an FS operation (a path in FS boundary form and a display name) and
/// the **FS** that holds that target (#1545).
/// The two are always decided as a pair — replacing only one of them brings back the inconsistency
/// of this Issue.
type SelectionTarget = (
    Vec<(PathBuf, String)>,
    std::sync::Arc<dyn crate::domain::FileSystem>,
);

/// A triple of the compression targets (a list of paths in FS boundary form and display names), the
/// FS, and the destination directory where the archive is placed (#2106).
/// Returned by [`FileOperationController::compress_target`] /
/// [`FileOperationController::cross_fs_listing_compress_target`].
type CompressTarget = (
    Vec<(PathBuf, String)>,
    std::sync::Arc<dyn crate::domain::FileSystem>,
    PathBuf,
);

/// A triple of the target of extracting a whole archive (the archive path in FS boundary form), the
/// FS that holds that archive, and the default value of the extraction-destination input field
/// (#2113). Returned by [`FileOperationController::extract_target`] /
/// [`FileOperationController::cross_fs_listing_extract_target`].
///
/// The FS is held as a pair with the target for the same reason as [`CompressTarget`] of
/// compression — `ExtractJob` does both reading and writing through the single `src_fs`, so
/// representing it by the pane's current FS would make a cross-FS aggregated listing see the
/// read-only section pseudo file system.
type ExtractTarget = (
    PathBuf,
    std::sync::Arc<dyn crate::domain::FileSystem>,
    String,
);

/// A triple of the rename targets (a list of paths in FS boundary form and display names), the FS,
/// and the table of source keys for rename following (#1319) (#2114).
/// Returned by [`FileOperationController::rename_target`] /
/// [`FileOperationController::cross_fs_listing_rename_target`].
///
/// The key table is a `HashMap<PathBuf, String>` (not the
/// [`crate::application::tag_follow::TagSourceKeys`] that
/// `selection_transfer_sources_with_tag_keys` on the transfer side returns) — the targets are
/// always on a single FS (a cross-FS aggregated listing is refused with `RenameRefusal::Scattered`
/// unless the FS of the rows is uniform), so there is no need to split the table per FS. The key is
/// a path in FS boundary form (the same form that [`TagFollowPlan::BatchRename`] /
/// [`TagFollowPlan::Rename`] use for matching).
///
/// [`TagFollowPlan::BatchRename`]: crate::application::tag_follow::TagFollowPlan::BatchRename
/// [`TagFollowPlan::Rename`]: crate::application::tag_follow::TagFollowPlan::Rename
type RenameTarget = (
    Vec<(PathBuf, String)>,
    std::sync::Arc<dyn crate::domain::FileSystem>,
    std::collections::HashMap<PathBuf, String>,
);

/// `(path in FS boundary form, display name, location the list carried, is a directory)` of one
/// selected item (#1645).
/// The location is [`FileItem::relative_dir`](crate::domain::FileItem::relative_dir) (#1303).
///
/// The fourth is **whether it is a directory** (#1984). A flatten copy / flatten move descends
/// through every level under a marked folder and collects what it finds, so this is where we tell
/// which entries get the descent instruction ([`TransferSource::descend`]). It is a **value the
/// list already holds**, so the FS is not queried again for the decision — submission runs on the
/// UI thread, and `get_item` is a round trip on the cloud (#881).
pub(super) type SelectionEntry = (
    PathBuf,
    String,
    Option<crate::domain::file_system::RelativeLocation>,
    bool,
);

/// By which condition the targets are narrowed when the transfer sources are resolved (#2229 /
/// #1451).
///
/// When to use which is summarized in the doc of
/// [`FileOperationController::selection_sources_inner`].
#[derive(Debug, Clone, Copy)]
enum SourceScope<'a> {
    /// No narrowing (entry points other than copy / move: delete, link, clipboard, etc.).
    Unscoped,
    /// If the setting makes the held filter (#1347) apply to the operation, narrows the folders of
    /// the listing route by its matching word (#2229).
    Held,
    /// Narrows by the condition of a saved filter the user chose on the spot (conditional copy /
    /// move, #1451).
    Explicit(&'a str),
    /// Drops targets by an exclude pattern the user typed on the spot (copy / move with exclusion,
    /// #1406).
    Exclude(&'a crate::domain::exclude_patterns::ExcludePatterns),
}

/// The material by which [`FileOperationController::transfer_paths_inner`] narrows the targets
/// (#1451 / #1406).
///
/// Its role is close to [`SourceScope`], but this one carries "the raw narrowing material that was
/// typed on the spot" — the conversion to [`SourceScope`] is done only inside
/// `transfer_paths_inner`.
enum TransferFilter<'a> {
    /// Conditional copy / move (#1451). The condition of a saved filter.
    Query(&'a str),
    /// Copy / move with exclusion (#1406). The exclude pattern typed on the spot.
    Exclude(&'a crate::domain::exclude_patterns::ExcludePatterns),
}

/// Why conditional copy / move (#1451) refuses the condition of a saved filter.
#[derive(Debug, PartialEq, Eq)]
enum FilteredTransferRefusal {
    /// A token with a known key whose value cannot be read (`after:tomorrow`, etc., in the spelling
    /// of the input).
    UnreadableToken(Vec<String>),
    /// Contains a token that drops out of matching (`content` / `empty` / `tag`).
    UnsupportedToken(Vec<&'static str>),
    /// There is not a single narrowing condition.
    NoCondition,
    /// A regular expression whose name part cannot be read.
    BadPattern(crate::domain::name_matcher::NamePatternError),
}

/// Decides whether `query` can be used for conditional copy / move. `None` if it can.
///
/// The reasons are in the doc of [`FileOperationController::handle_transfer_filtered`]. The order
/// of the decision is "unreadable value → dropped token → no condition → unreadable name" — each
/// refuses by naming the reason the condition would have silently disappeared (a registration with
/// only `content:foo` also names `content:` instead of saying "no condition").
fn filtered_transfer_refusal(query: &str) -> Option<FilteredTransferRefusal> {
    let unreadable = crate::domain::virtual_path::SearchQuery::unreadable_condition_tokens(query);
    if !unreadable.is_empty() {
        return Some(FilteredTransferRefusal::UnreadableToken(unreadable));
    }
    // Metadata conditions (#2572) are not dropped — the job's expansion (`SubtreeMask`) reads and
    // evaluates them one item at a time (#2577).
    let parsed = crate::application::item_condition::ItemCondition::parse_for_listing(query);
    if !parsed.dropped.is_empty() {
        return Some(FilteredTransferRefusal::UnsupportedToken(parsed.dropped));
    }
    if parsed.condition.is_empty() {
        return Some(FilteredTransferRefusal::NoCondition);
    }
    crate::domain::name_matcher::NameMatcher::try_parse(&parsed.query.term)
        .err()
        .map(FilteredTransferRefusal::BadPattern)
}

/// Turns the reason from [`filtered_transfer_refusal`] into the wording shown to the user. Shared
/// by conditional copy / move (#1451) and conditional delete (#2240) — because neither the reason
/// for refusing nor the wording depends on the verb.
pub(super) fn filtered_refusal_message(query: &str) -> Option<String> {
    filtered_transfer_refusal(query).map(|refusal| match refusal {
        FilteredTransferRefusal::UnreadableToken(tokens) => crate::fl!(
            "error-filtered-transfer-unreadable-token",
            tokens = tokens.join(" / ")
        ),
        FilteredTransferRefusal::UnsupportedToken(tokens) => crate::fl!(
            "error-filtered-transfer-unsupported-token",
            tokens = tokens
                .iter()
                .map(|key| format!("{key}:"))
                .collect::<Vec<_>>()
                .join(" / ")
        ),
        FilteredTransferRefusal::NoCondition => {
            crate::fl!("error-filtered-transfer-no-condition")
        }
        FilteredTransferRefusal::BadPattern(e) => {
            crate::presentation::windows::window_state::OmnibarController::name_pattern_error_message(&e)
        }
    })
}

/// Drops from `entries` the rows that match an exclude pattern (#1406).
///
/// `excludes(name, is_dir)` can apply to both files and folders — what drops is, whether the origin
/// is the tree or the listing route, the directly selected item itself when it matches (what is
/// under a folder is dropped after submission by the job layer's `flatten_descend::expand_excluded`
/// while it expands).
fn retain_not_excluded(
    entries: Vec<SelectionEntry>,
    patterns: &crate::domain::exclude_patterns::ExcludePatterns,
) -> Vec<SelectionEntry> {
    entries
        .into_iter()
        .filter(|(_, name, _, is_dir)| !patterns.excludes(name, *is_dir))
        .collect()
}

/// The material gathered before the New Folder dialog is opened (segment 1) (#1942).
///
/// Nothing that borrows `WindowState` goes in — only values that can be held across the modal loop
/// can be put here.
struct CreateDirRequest {
    ctx: OperationContext,
    /// The active pane at the moment of the press. "Enter the created folder" (#1483) should happen
    /// in this pane, so it is carried along instead of being looked up again after closing.
    active_idx: usize,
    /// Where to create (= the current folder of that pane).
    current: VirtualPath,
    /// Whether to offer "move the selected items into this folder".
    offer_move: bool,
    /// The initial value of that checkbox.
    prefer_move: bool,
    /// The initial value of "open this folder after creating" (the previous choice).
    entered_last_time: bool,
}

/// The material fixed before the compress dialog is opened (segment 0) (#1942).
///
/// **The targets, the parent of the destination and the FS are those at the moment of the press.**
/// Enumeration and watching are still delivered while the dialog is open, so re-reading the
/// selection after closing could pin down something different.
pub struct CompressRequest {
    /// The targets to bundle (FS boundary form).
    paths: Vec<PathBuf>,
    /// The display names of the targets (used for the default name and for resolving names in
    /// individual compression).
    selected_names: Vec<String>,
    /// The parent folder where the archive is placed (FS boundary form; on the same FS as the
    /// targets).
    dest_dir: PathBuf,
    /// The FS that holds the targets (the archive is created on this FS too).
    fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    /// The initial selection of format and compression level (the previous values). Also used to
    /// decide "did it change" after closing.
    initial_format: ArchiveFormat,
    initial_level: crate::domain::archive_format::CompressionLevel,
    /// The default value of the name field.
    default_name: String,
}

/// The material fixed before the extract dialog is opened (segment 0) (#1942).
///
/// Even with a single verb, the dialog shown and the submission destination change depending on
/// where the target is located (the comment of
/// [`FileOperationController::handle_extract_paths`]).
pub enum ExtractRequest {
    /// An archive file is selected (an ordinary folder). Hand the whole archive to [`ExtractJob`].
    ///
    /// [`ExtractJob`]: crate::application::job_manager::jobs::ExtractJob
    WholeArchive {
        /// The archive (FS boundary form).
        path: PathBuf,
        /// The FS that holds the archive. `ExtractJob` does both reading and writing through this
        /// single one. For a row of a cross-FS aggregated listing, it is the row's real FS, not
        /// the pane's current FS (#2113).
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        /// The pane that resolves the destination FS.
        active_idx: usize,
        /// The default value of the extraction-destination input field (the folder where the
        /// archive is located).
        initial_dest: String,
        /// The initial value of "do not create a hierarchy if there is a single folder" (the
        /// previous value). Also used to decide "did it change" after closing.
        initially_checked: bool,
    },
    /// The inside of an archive is open (`archive://`). Takes out only the selected items, as a
    /// copy (#1364).
    FromOpenArchive {
        sources: Vec<TransferSource>,
        active_idx: usize,
        initial_dest: String,
    },
}

/// The material fixed before the split dialog is opened (segment 0) (#868 / #1942).
pub struct SplitRequest {
    /// The one item to split. Its name and size are used for the default value and the progress.
    item: crate::domain::FileItem,
    /// The folder where the parts are written (FS boundary form).
    dest_dir: PathBuf,
    active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
}

/// The result of approving a duplicate (#1924 / #1942).
///
/// A distinction made so that, while keeping "there is one place that issues approval"
/// ([`FileOperationController::confirm_duplicate`]), **only the dialogs that run a modal loop are
/// routed to a post**.
enum DuplicateApproval {
    /// May be submitted as is (several items, and confirmation is off).
    Approved(Vec<crate::application::job_manager::DuplicateItem>),
    /// Several items and confirmation is needed. Post it and ask at the delivery destination
    /// (#1957).
    ///
    /// `MessageBoxW` also delivers already-posted `AppMessage`s while it is modal, so it came to be
    /// treated the same as [`AskName`](Self::AskName).
    AskConfirm(Vec<crate::application::job_manager::DuplicateItem>),
    /// One item — the name input dialog doubles as the approval. Post it and ask at the delivery
    /// destination.
    AskName(crate::application::job_manager::DuplicateItem),
    /// There is no target, or it was declined.
    Declined,
}

/// The material fixed before the transfer confirmation dialog is opened (segment 0) (#1484 /
/// #1957).
///
/// It carries the arguments of `submit_transfer_with_policy` as they are — they are **values after
/// passing the gatekeeper**, so there is nothing for the delivery destination to look up again.
pub struct TransferConfirmRequest {
    pub(super) is_move: bool,
    pub(super) sources: Vec<TransferSource>,
    pub(super) dest: VirtualPath,
    pub(super) dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    pub(super) undo_src_dir: Option<PathBuf>,
    pub(super) tag_keys: TagSourceKeys,
    pub(super) policy: super::TransferPolicy,
    /// The progress label ("Copy", "Move") to be set up again at submission. Take it down before
    /// the post — the only thing that consumes `current_op_label` is the `take()` in
    /// `with_job_manager_history`, so if it is left in place, the next submitted job that carries
    /// no label calls itself "Copy".
    pub(super) op_label: Option<OpLabel>,
    /// The cleanup of a paste (#873 / #874). **Carried across the confirmation** — at the moment of
    /// the post there is no `JobId` yet, so the caller cannot queue the notes (#1957).
    pub(super) paste_follow_up: PasteFollowUp,
}

/// The result of passing the external drop through the gatekeeper (#1957).
enum ExternalDropPlan {
    /// The answer came before the confirmation (reorder, shortcut creation, ineligible). The value
    /// becomes, as it is, the effect that `IDropTarget::Drop` returns.
    Handled(bool),
    /// Proceed to the confirmation (if needed) and the submission.
    Transfer(Box<ExternalDropTransfer>),
}

/// The material of the submission fixed by an external drop (#1957).
///
/// Values after passing the gatekeeper, so **there is nothing to look up again across the
/// confirmation**.
struct ExternalDropTransfer {
    is_move: bool,
    sources: Vec<TransferSource>,
    dest: VirtualPath,
    dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    undo_src_dir: Option<PathBuf>,
    policy: super::TransferPolicy,
    /// If the confirmation before the operation (#1484) is to be shown, its `DialogService`. `None`
    /// is the setting that does not ask.
    ///
    /// **It is carried as an `Arc` so that it can be used after the borrow is closed.** Only while
    /// this is `Some` does segment 2 run, and during it no borrow of `WindowState` is alive.
    confirm_with: Option<std::sync::Arc<dyn crate::presentation::dialogs::service::DialogService>>,
}

/// The cleanup that goes with the submission of a paste (#873 / #874).
///
/// Neither can be noted **until the `JobId` is decided**, yet when the confirmation before the
/// operation (#1484) is needed, we post and return = the caller cannot obtain the `JobId` (#1957).
/// So the notes are deposited at the merge point, and the side that managed to submit queues them /
/// discards them if it could not.
///
/// If this is turned back into the form where the caller sees the `JobId` and queues them without
/// depositing, **only the pastes of users who turned the confirmation on** break — the completion
/// declaration of a cut silently drops (`declare_move`), and the materialized temporary directory
/// is wrongly judged "could not be submitted" and **disappears before the confirmation is
/// answered** (`temp_dir`).
#[derive(Default)]
pub struct PasteFollowUp {
    /// The move completion declaration of cut → paste (#873). Set only for a move.
    pub(super) declare_move: Option<PendingPasteMove>,
    /// The temporary directory in which virtual files of another app were materialized (#874). If
    /// submitted, it is deleted when the job completes (`pending_paste_temp`); if not, it is
    /// removed on the spot.
    pub(super) temp_dir: Option<PathBuf>,
}

impl PasteFollowUp {
    /// Submitted, so keep the notes (= release the cleanup of [`Drop`]).
    fn keep(&mut self, state: &mut WindowState, job_id: crate::application::job_manager::JobId) {
        if let Some(pending) = self.declare_move.take() {
            state.ui.pending_paste_move.insert(job_id, pending);
        }
        if let Some(dir) = self.temp_dir.take() {
            state.ui.pending_paste_temp.insert(job_id, dir);
        }
    }
}

/// **Notes that were not submitted are cleaned up when dropped.**
///
/// If even one route does not go through [`keep`](PasteFollowUp::keep), the materialized temporary
/// directory (#874; it can reach several GB) stays forever. And **those routes cannot be
/// enumerated** — there are forms where "the whole request is thrown away", such as the post
/// failing on a `PostMessageW` failure, or the delivery destination returning early because it
/// cannot get `state_of` (PR#1963 review P3).
///
/// If explicit `discard()` calls were placed in various spots, keeping that list complete would be
/// a human's job. The place where ownership drops is always exactly one, so it is gathered there.
/// The state of the cut-source app is not touched (nothing has happened, so there is nothing to
/// declare).
impl Drop for PasteFollowUp {
    fn drop(&mut self) {
        if let Some(dir) = self.temp_dir.take()
            && let Err(e) = std::fs::remove_dir_all(&dir)
        {
            log::warn!("failed to remove paste temp dir {}: {e}", dir.display());
        }
    }
}

/// A reorder drop within the Pinned section (#1899).
///
/// `slot` is the insertion position counted in the **current order** of
/// `PinnedFolderManager::get()` (insert before the `slot`-th; the end if it equals the count). The
/// adjustment to the index after removal is held by
/// [`PinnedFolderManager::reorder`](crate::application::pinned_folder_manager::PinnedFolderManager::reorder).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PinnedReorder {
    /// The canonical URL of the pin being moved.
    pub source_url: String,
    /// The insertion position.
    pub slot: usize,
}

/// **What the destination of a drop means** (the transfer of #1730 / the reorder of #1899 / the tag
/// assignment of #1770).
///
/// The return value of [`FileOperationController::resolve_drop_target`]. The four places — the
/// allowed/not-allowed cursor and the submission — all pass through this one value, so even when a
/// meaning is added, **the compiler enforces an exhaustive match** — with four leading guards, the
/// next time an entry point is added, one of them would be left behind.
enum ResolvedDrop {
    /// A transfer (copy / move / shortcut creation). The destination location and its FS.
    Transfer(VirtualPath, std::sync::Arc<dyn crate::domain::FileSystem>),
    /// A reorder within the Pinned section (#1899). An edit of the config that involves no FS
    /// operation.
    PinnedReorder(PinnedReorder),
    /// A drop onto a tag node of the tree (`tag://{id}`) = assign that tag to the dropped items
    /// (#1770). It is an edit of `tags.toml` that involves no FS operation and is neither a copy
    /// nor a move, so the modifier keys are not looked at. The allowed/not-allowed cursor is
    /// [`DropEffectKind::Link`] (the link picture, as in Files).
    TagAssign(crate::domain::tag::TagId),
}

/// Decides the insertion position of a reorder from the hovered pin and the upper/lower half of the
/// row (#1899).
///
/// `order` is the current order of the pins (canonical URLs). `below` is whether the cursor is in
/// the lower half of the row. **No "transfer to that folder" zone is made in the middle of a pin
/// row** — a pin is a registration record (the same vocabulary as #1755, where `Delete` is the
/// removal of the pin), so within the section only the upper/lower parts of a row are used for
/// meaning, and moving the real entity is done from the list pane. If the middle were a transfer,
/// the accident of a drop meant as a reorder turning into a **move of a real folder** would remain
/// structurally.
///
/// It returns `Some` even for positions that do not move (right before itself, right after itself).
/// The insertion line is shown, and then `PinnedFolderManager::reorder` returns `false` and skips
/// the whole cleanup — the same look as Explorer's Quick access, and more natural than showing a
/// not-allowed cursor only there.
///
/// `None` if either the source or the hover target is not in the current pin list (it is not a
/// reorder).
fn pinned_reorder_from(
    order: &[String],
    source_url: &str,
    hovered_url: &str,
    below: bool,
) -> Option<PinnedReorder> {
    order.iter().position(|p| p == source_url)?;
    let hovered = order.iter().position(|p| p == hovered_url)?;
    Some(PinnedReorder {
        source_url: source_url.to_string(),
        slot: if below { hovered + 1 } else { hovered },
    })
}

/// The **destination** of a clipboard paste (#873 / #1501).
///
/// For the same reason as [`SelectionTarget`], the location and the FS are bundled into one value —
/// when pasting into the active pane's current folder, both come from the pane, but when pasting
/// into a subfolder selected in the list, the path comes from the row and the FS from the router.
/// With separate arguments, a pair with only one of them replaced could be built (passing a real
/// path to a pseudo file system, etc., #1545).
struct PasteDest {
    /// The destination location. The FS boundary form is always derived from here
    /// (`fs_boundary_path`).
    dest: VirtualPath,
    /// The FS that holds [`dest`](Self::dest).
    fs: std::sync::Arc<dyn crate::domain::FileSystem>,
}

/// Why the selected subfolder cannot be made the paste destination (#1501).
///
/// It is split in two because **the wording of the guidance differs**. Whether "it will go through
/// if you select again" or "it will not go through in that place" changes what the user does, and
/// lumping them into one wording gives a warning with a wrong reason (the pattern of #1274).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PasteDestRefusal {
    /// The target of the list is not fixed to a single folder (tree operation in progress, multiple
    /// selection, a file, `..`). It will go through if selected again.
    NoSingleFolder,
    /// A folder is selected, but the destination cannot be derived from that row. Either a place
    /// where a child location cannot be built, such as the Recycle Bin or a section heading
    /// (`drives://`, etc.), or the FS resolution failed (sign-out, connection loss). It will not go
    /// through even if selected again.
    Unresolvable,
}

/// Why the source could not be built from the selection (#2115).
///
/// The reasons fall into two groups of different nature.
///
/// - **The FS cannot be looked up** ([`Self::TreeNode`] / [`Self::CrossListingRows`]) — the FS that
///   should have been the source could not be identified (no selected node in the tree, sign-out,
///   connection loss, etc.). It can go through if the user selects again or the connection comes
///   back.
/// - **A place that cannot be a source** ([`Self::RecycleBinItems`] / [`Self::NotFileSystemRows`],
///   #2408) — the FS can be looked up (the pane's `ShellFileSystem` and the local FS both exist),
///   but the row does not point to a real entity that may be the source of a duplicate or move, so
///   it is refused. It will not go through however many times it is retried.
///
/// Returned as `Err` by the [`FileOperationController::selection_transfer_sources`] family (and by
/// the target resolution of rename, compress and extract in Shell listings and cross-FS aggregated
/// listings, and by the lift in Shell listings). The one outlet that tells the user is
/// [`FileOperationController::notify_source_resolve_failure`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum SourceResolveFailure {
    /// (The FS cannot be looked up) There is no selected node in the tree / the node's FS cannot be
    /// looked up (sign-out, connection loss, #1545).
    TreeNode,
    /// (The FS cannot be looked up) The FS cannot be resolved for rows of a cross-FS aggregated
    /// listing (`pinned://` / `tag://{id}` / `sync://`) (#1644). `count` is the number of rows that
    /// could not be resolved, `first_name` is the display name of the first of them.
    CrossListingRows { count: usize, first_name: String },
    /// (A place that cannot be a source) A selection in a Recycle Bin context (the Recycle Bin
    /// itself, or a search based on the Recycle Bin) (#2408). The row's
    /// `C:\$Recycle.Bin\{SID}\$R…` is the internal representation of a deleted item; looking it up
    /// again on the local FS does not find it under the original name, and it is not a real entity
    /// that may be the source of a duplicate or move either.
    ///
    /// There are two origins. A transfer from a listing whose current folder is judged to be the
    /// Recycle Bin (`selection_sources_inner`), and the case where, in a Shell listing of a
    /// spelling that is not judged to be the Recycle Bin (`shell:RecycleBinFolder` that remained
    /// without going through normalization, #2416), a row is this internal representation
    /// ([`FileOperationController::shell_listing_sources`] judges on the row side). Only the latter
    /// reaches rename, compress, extract and lift in Shell listings.
    RecycleBinItems,
    /// (A place that cannot be a source) Among the rows of a Shell listing (`shell:Desktop`, etc.),
    /// the rows whose parsing name is not a path of the real file system (Control Panel items of
    /// `::{GUID}`, etc., #2408). `count` is the number of those rows, `first_name` is the display
    /// name of the first.
    NotFileSystemRows { count: usize, first_name: String },
}

impl SourceResolveFailure {
    /// The wording that tells the user.
    fn message(&self) -> String {
        match self {
            Self::TreeNode => crate::fl!("error-source-fs-unavailable"),
            Self::CrossListingRows { count, first_name } => {
                let count = *count;
                crate::fl!(
                    "error-source-rows-unresolvable",
                    name = first_name.clone(),
                    count = count
                )
            }
            Self::RecycleBinItems => crate::fl!("error-source-recycle-bin-items"),
            Self::NotFileSystemRows { count, first_name } => {
                let count = *count;
                crate::fl!(
                    "error-source-rows-not-filesystem",
                    name = first_name.clone(),
                    count = count
                )
            }
        }
    }
}

/// Why the compression targets cannot be decided (#2106).
///
/// Returned by [`FileOperationController::compress_target`]. Because how the toast is shown differs
/// per reason (return silently / tell with wording), this is an enum rather than an `Option`, so
/// that the caller's exhaustive `match` checks for a missing notice.
#[derive(Clone, PartialEq, Eq, Debug)]
enum CompressRefusal {
    /// There is no target (the cursor is only on `..`, etc.). Keeps the existing behavior of
    /// returning silently.
    Empty,
    /// The source could not be built — the target / FS cannot be resolved (sign-out, connection
    /// loss, FS resolution failure of an item of a cross-FS aggregated listing, etc.), or a place
    /// that cannot be a source (a Recycle Bin row of a Shell listing, a non-file-system row,
    /// #2408). The breakdown is [`SourceResolveFailure`].
    Unresolvable(SourceResolveFailure),
    /// The target's FS does not support compression.
    Unsupported,
    /// There is no parent folder to place the archive in (a root-level node of the tree = a section
    /// pseudo root).
    NoParent,
    /// The selected rows of a cross-FS aggregated listing span several folders, so the destination
    /// cannot be decided as one.
    Scattered,
}

impl CompressRefusal {
    /// The wording that tells the user. `None` is a reason that returns silently.
    ///
    /// Only "there is no target" is silent — it is the normal state right after opening a folder
    /// (the cursor is only on `..`) and not something to sound every time. An unresolvable FS is
    /// routed by `handle_compress_paths` first to
    /// [`FileOperationController::notify_source_resolve_failure`] (#2115), so it does not reach
    /// here. Everything else tells the reason instead of returning quietly — a silent no-op becomes
    /// "I pressed it and nothing happens" when an entry point is added.
    fn toast_message(&self) -> Option<String> {
        match self {
            Self::Empty => None,
            Self::Unresolvable(_) => None,
            // The target's FS has no compression capability (cloud, etc.). Tell before showing the
            // dialog, avoiding a raw I/O error at job execution (#468).
            Self::Unsupported => Some(crate::fl!("toast-compress-unsupported")),
            // The root of a drive or a service has no parent to place the archive in (the section
            // pseudo root of #656).
            Self::NoParent => Some(crate::fl!("toast-compress-no-parent")),
            // The rows of a cross-FS aggregated listing are in separate folders, so the place to
            // put the archive cannot be decided as one.
            Self::Scattered => Some(crate::fl!("toast-compress-scattered")),
        }
    }
}

/// Why the targets for extracting a whole archive cannot be decided (#2113).
///
/// Returned by [`FileOperationController::extract_target`]. The shape is the same as
/// [`CompressRefusal`]: the reasons that return silently and the reasons that tell with wording are
/// enumerated, so that the caller's exhaustive `match` checks for a missing notice. The destination
/// is asked in the extract dialog, so there is no reason corresponding to the `NoParent` /
/// `Scattered` of compression.
#[derive(Clone, PartialEq, Eq, Debug)]
enum ExtractRefusal {
    /// The target is not exactly one (the cursor is only on `..`, multiple selection). Keeps the
    /// existing behavior of returning silently.
    Empty,
    /// The source could not be built — the FS of a row of a cross-FS aggregated listing cannot be
    /// resolved (sign-out, connection loss, etc.), or a place that cannot be a source (a Recycle
    /// Bin row of a Shell listing, a non-file-system row, #2408). The breakdown is
    /// [`SourceResolveFailure`].
    Unresolvable(SourceResolveFailure),
    /// The FS that holds the archive does not support extraction (compression capability).
    Unsupported,
}

impl ExtractRefusal {
    /// The wording that tells the user. `None` is a reason that returns silently.
    ///
    /// An unresolvable FS is routed by `handle_extract_paths` first to
    /// [`FileOperationController::notify_source_resolve_failure`] (#2115), so it does not reach
    /// here.
    fn toast_message(&self) -> Option<String> {
        match self {
            Self::Empty => None,
            Self::Unresolvable(_) => None,
            // For extraction, ExtractJob requires the compression capability of the FS on the
            // source (archive) side. If it is unsupported (cloud, etc.), gracefully tell that it is
            // not possible before showing the destination input dialog (#468).
            Self::Unsupported => Some(crate::fl!("toast-extract-unsupported")),
        }
    }
}

/// Why the rename targets cannot be decided (#2114).
///
/// Returned by [`FileOperationController::rename_target`]. The shape is the same as
/// [`CompressRefusal`]; because how the toast is shown differs per reason, the caller's exhaustive
/// `match` checks for a missing notice.
#[derive(Clone, PartialEq, Eq, Debug)]
enum RenameRefusal {
    /// There is no target (the cursor is only on `..`, etc.). Keeps the existing behavior of
    /// returning silently.
    Empty,
    /// The source could not be built — the target / FS cannot be resolved (sign-out, connection
    /// loss, FS resolution failure of an item of a cross-FS aggregated listing, etc.), or a place
    /// that cannot be a source (a Recycle Bin row of a Shell listing, a non-file-system row,
    /// #2408). The breakdown is [`SourceResolveFailure`].
    Unresolvable(SourceResolveFailure),
    /// A `pinned://` row is a registration record called a pin, and the meaning of renaming the
    /// real entity is undefined (refused, as with the pinned node of the tree, #1050).
    PinnedRow,
    /// A `sync://` row is the root of a sync client itself, and renaming from here would affect
    /// even the cloud side (#2440). The sync node of the tree is already refused by
    /// [`Self::PseudoTreeNode`].
    SyncedRow,
    /// The selected rows of a cross-FS aggregated listing span several connection destinations and
    /// cannot be gathered into one rename.
    Scattered,
    /// The tree's selected node is a pseudo node (section heading, drive, cloud root, pinned) and
    /// does not become a rename target (#1050 / #2129). Like the edit in place of `F2`, it idles
    /// silently.
    PseudoTreeNode,
    /// A row of a Shell listing ("This PC" `::{20D04FE0-…}`, etc.) is a **root** such as a drive (a
    /// real path with no trailing path component), and does not become a rename target (#2414).
    /// Like the drive node of the tree ([`Self::PseudoTreeNode`]), it idles silently — if let
    /// through, `C:\` would be thrown at a rename on the local FS, leaving an irreversible record
    /// that carries the display name (`ローカル ディスク (C:)`) as the old name.
    RootRow,
}

impl RenameRefusal {
    /// The wording that tells the user. `None` is a reason that returns silently.
    ///
    /// An unresolvable FS is routed by `handle_rename_path` / `handle_batch_rename` first to
    /// [`FileOperationController::notify_source_resolve_failure`] (#2115), so it does not reach
    /// here.
    fn toast_message(&self) -> Option<String> {
        match self {
            Self::Empty => None,
            Self::Unresolvable(_) => None,
            Self::PinnedRow => Some(crate::fl!("toast-rename-pinned")),
            Self::SyncedRow => Some(crate::fl!("toast-rename-synced-root")),
            Self::Scattered => Some(crate::fl!("toast-rename-scattered")),
            Self::PseudoTreeNode => None,
            Self::RootRow => None,
        }
    }
}

/// The start decision of inline rename (#899).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum InlineRenameStart {
    /// The edit in place has started.
    Started,
    /// The target is not one that may be renamed, so nothing is done (`..`). It is not dropped to
    /// the dialog either.
    Ignored,
    /// The edit in place is not possible, so go to the conventional dialog route.
    Fallback,
}

impl FileOperationController {
    /// Posts a request to open a modal dialog (#1942).
    ///
    /// Every entry point of file operations is called from a context that holds `&mut WindowState`
    /// (an arm of `dispatch_commands!`, the completion notification handler). Opening directly
    /// there makes `wnd_proc` re-enter on a message that `run_modal_loop` delivers, and an
    /// exclusive reference overlaps with another `&mut WindowState` built from `GWLP_USERDATA`.
    /// Entry points go **only as far as posting the request**, and leave the opening to the
    /// delivery destination (`tests/modal_dialog_borrow_test.rs` binds this without naming the
    /// places).
    pub(super) fn post_modal(window: HWND, kind: ModalDialogKind) {
        post_app_message(window, AppMessage::ShowModalDialog(kind));
    }

    pub(super) fn with_job_manager<F>(state: &mut WindowState, f: F)
    where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        Self::with_job_manager_recorded(state, None, f);
    }

    /// A version that, in addition to `with_job_manager`, registers a forward record in the Undo
    /// history for a reversible operation (#541).
    /// When `record` is `Some`, it is tied to the assigned `JobId` in the `Forward` context and
    /// promoted to `undo_stack` on successful completion.
    ///
    /// Bulk change of attributes/timestamps (#939) is also registered through the same Forward
    /// route, so the visibility is widened to allow calls from other controllers under
    /// `window_state` (`FilePropertiesController`).
    pub(in crate::presentation::windows::window_state) fn with_job_manager_recorded<F>(
        state: &mut WindowState,
        record: Option<OperationRecord>,
        f: F,
    ) where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        let _ = Self::with_job_manager_history(state, record.map(JobHistoryContext::Forward), f);
    }

    /// A generalized version of `with_job_manager_recorded`. Registers the forward record as
    /// pending under an arbitrary [`JobHistoryContext`] instead of fixing it to `Forward` (the bulk
    /// change of
    /// #939 "records only the subset that could actually be applied", so it needs the dedicated
    /// context `ForwardBulkChange`).
    ///
    /// The merge point of bookkeeping is [`Self::record_job_submission`] (#2018). What is held here
    /// is the two registrations that cannot be gathered there — the tree's parent reload
    /// (`pending_parent_reloads`) and the history context (`UndoController::register_pending`) —
    /// and since the correct behavior is for neither to be queued by the other submission routes
    /// (applying view settings to a subtree, the rollback of Undo/Redo), they have not been moved
    /// to the common part of bookkeeping.
    pub(in crate::presentation::windows::window_state) fn with_job_manager_history<F>(
        state: &mut WindowState,
        ctx: Option<JobHistoryContext>,
        f: F,
    ) -> Option<crate::application::job_manager::JobId>
    where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        // Take out the operation label set just before submission and tie it to the assigned JobId.
        let label = state.ui.current_op_label.take();
        // The origin of the operation is **known only at submission** (#1306). An operation that
        // targets the tree's selected node can remove/replace that node itself, and unless the
        // parent is fetched again after completion, the node remains. Deciding by the focus at
        // completion misses it just because the user moved the focus to the list after submission
        // (conversely, it could also misread a list operation as coming from the tree).
        let tree_parent = TreeController::tree_selected_parent_vpath(state);
        let job_id = state.services.job_manager.as_ref().and_then(f);
        if let Some(id) = job_id {
            // Do not erase the notes of other unfinished operations (they run concurrently).
            if let Some(vpath) = tree_parent {
                state
                    .ui
                    .tree_view_state
                    .pending_parent_reloads
                    .insert(id, vpath);
            }
            if let Some(ctx) = ctx {
                UndoController::register_pending(state, id, ctx);
            }
            Self::record_job_submission(state, id, label);
        }
        job_id
    }

    /// The **only place** that books a job submission to the UI (#2018). The processing count, the
    /// operation label, the status bar, and the remaining-count display of the progress dialog —
    /// the cleanup common regardless of the submission route — are gathered here. That this is a
    /// single place is bound by `tests/job_bookkeeping_convergence_test.rs`.
    ///
    /// The reason it was folded together is to avoid a recurrence of #1306. These four lines were
    /// originally copied independently by three submission routes
    /// ([`Self::with_job_manager_history`] / `start_apply_view_props` /
    /// `UndoController::finish_submit`), and the latter two had missed the bookkeeping that the job
    /// list (#2019) reads. The registrations specific to each route (parent reload, history
    /// context, the collection destination of subtree application, the pending of Undo) are not
    /// moved here and stay with each caller.
    pub(in crate::presentation::windows::window_state) fn record_job_submission(
        state: &mut WindowState,
        id: crate::application::job_manager::JobId,
        label: Option<OpLabel>,
    ) {
        state.ui.processing_tasks_count += 1;
        // A sequence of built-in commands (#1536) waits for the completion of the job that a step
        // submitted. Every job of the generic route passes through here (the only place that adds 1
        // to the processing count), so noting it here means there is no need to add it per entry
        // point.
        super::super::CommandSequenceController::on_job_submitted(state, id);
        // Write into the ledger of the completion action (#1460) that this window has become busy.
        crate::presentation::windows::finish_action::sync_window(state);
        if let Some(label) = label {
            state.ui.pending_op_labels.insert(id, label);
        }
        StatusUiController::update_status_bar(state);
        // If a dialog is being shown, reflect the increased remaining count.
        Self::refresh_progress_dialog_labels(state);
    }

    /// Decides, from the current selection route, the "copy-source directory" that becomes the
    /// restore destination of the Undo of a move (#542).
    /// For a ListView selection it is the current directory; for a TreeView selection the node
    /// itself is the target and its parent becomes the restore destination.
    /// Returned in FS boundary form (for GD, the real folder ID). Used by menu operations and the
    /// internal D&D (#587).
    ///
    /// **`None` for synthetic listings (`pinned://` / `search://`)** (#1644). The items of a
    /// synthetic listing each point to a real entity in a different place, so the "restore
    /// destination directory" is not fixed to one. If the current folder were returned as is, the
    /// **string that points nowhere**, `pinned://`, would become the destination of the return
    /// transfer (the tree side excluded pseudo roots, but the list side lacked that exclusion).
    /// `submit_transfer`, having received `None`, records that move as irreversible — exactly the
    /// same handling as when several parents are mixed in an external drop (`common_parent` is
    /// `None`).
    ///
    /// **For Shell listings (`shell:Desktop`, etc., excluding the Recycle Bin), the physical parent
    /// of the row** (#2408). The parsing name of the current folder (`::{GUID}`) does not become a
    /// restore destination, so it is returned only when the parents of the whole selection agree
    /// for every item. The parent is obtained from the selection before rows are dropped by
    /// conditional copy / move or copy / move with exclusion, so if only a dropped row has a
    /// different parent it falls to `None` (the side that cannot be undone) — it does not go wrong
    /// on the side that returns to a wrong place.
    pub(super) fn selection_src_parent(state: &WindowState) -> Option<PathBuf> {
        Self::selection_src_parent_for(state, state.ui.layout_state.last_focused_pane)
    }

    /// Looks up [`selection_src_parent`](Self::selection_src_parent) **with the location of the
    /// source made explicit**.
    ///
    /// A route that takes its targets only from the list (taking out from inside an archive, #1364)
    /// also fixes the source to the list. If the items to carry and the restore destination of Undo
    /// are looked up from separate places (the targets from the list, the restore destination from
    /// the location of the focus), a combination in which the two point to different places remains
    /// **structurally** — it becomes an accident the moment an entry point appears that is called
    /// with `last_focused_pane` still `TreeView`.
    ///
    /// Note that the current UI has no such entry point (#2087). The command palette collapses the
    /// palette before executing and returns the focus to the list
    /// ([`OmnibarController::execute_selected_command`] → `deactivate_command` →
    /// `restore_path_mode` → `lv.set_focus()`. `SetFocus` synchronously raises `ILVN_GOT_FOCUS` and
    /// sets `last_focused_pane = ListView`, and only then does `CommandHandler::handle` run), so
    /// the state of "executing from the palette with the focus still moved to the tree" cannot be
    /// created (confirmed on a real machine in #2079). What is made explicit here is not a fix of a
    /// reachable defect but the **statement of a convention** that the targets and the source are
    /// looked up from the same side.
    ///
    /// [`OmnibarController::execute_selected_command`]: crate::presentation::windows::window_state::OmnibarController::execute_selected_command
    pub(super) fn selection_src_parent_for(
        state: &WindowState,
        focused: FocusedPane,
    ) -> Option<PathBuf> {
        let active_index = state.ui.pane_manager.active_pane_index();
        let current_path = state.ui.pane_manager.panes[active_index]
            .get_current_path()
            .clone();
        if focused == FocusedPane::ListView
            && crate::application::navigator::is_synthetic_listing(&current_path)
        {
            return None;
        }
        // The rows of a Shell listing (`shell:Desktop`, etc., excluding the Recycle Bin) are real
        // paths, and the restore destination is the **parent of the row** (#2408). The parsing name
        // of the current folder (`::{GUID}`) does not become the destination of the return
        // transfer. `shell:Desktop` mixes the user's and the public desktop, so it is returned only
        // when the parents agree for every item, and if they split it is not fixed to one (`None` =
        // an irreversible record).
        if focused == FocusedPane::ListView && Self::is_shell_listing(&current_path) {
            return shell_listing_common_parent(&Self::pane_selection_entries(state));
        }
        let tree_selected = TreeController::get_tree_selected_vpath(state);
        Some(
            crate::presentation::windows::window_state::undo_controller::source_parent_dir(
                focused,
                &current_path,
                tree_selected.as_ref(),
            ),
        )
    }

    /// Looks up the **location of the list** (#1319) in which the selected items were lined up,
    /// **with the location of the source made explicit** (`focused`; the reason is the same as
    /// [`selection_src_parent_for`](Self::selection_src_parent_for), #1364). Used for key
    /// derivation in a list whose row values have not been dropped (`source_keys(Some(..))`). The
    /// route that drops to boundary form is `TagController::transfer_tag_keys` (#2069).
    ///
    /// The way of deciding the targets follows the same rule as
    /// [`selection_src_parent`](Self::selection_src_parent) (`source_parent_location`), but it
    /// **does not reject synthetic listings**. The other one rejects them because the restore
    /// destination of a move cannot be fixed uniquely, which is no obstacle to deriving keys — the
    /// `item.path` of an item of a synthetic listing is itself a complete location, so
    /// `identity_key_of` can interpret it as is.
    ///
    /// The version that looks up by the surrounding focus (`selection_listing`) was removed in
    /// #2114 — the keys of single / batch rename were aligned to the form where they are fixed at
    /// post time and carried along (#2069), and its only caller disappeared.
    pub(super) fn selection_listing_for(state: &WindowState, focused: FocusedPane) -> VirtualPath {
        let active_index = state.ui.pane_manager.active_pane_index();
        let current_path = state.ui.pane_manager.panes[active_index]
            .get_current_path()
            .clone();
        let tree_selected = TreeController::get_tree_selected_vpath(state);
        crate::presentation::windows::window_state::undo_controller::source_parent_location(
            focused,
            &current_path,
            tree_selected.as_ref(),
        )
    }

    /// Submits a copy/move and registers the `ForwardTransfer` context with the Undo foundation
    /// (#560). It is matched against the actual destination of the completion notification
    /// (`TransferUndoInfo`) and, if reversible, a Copy/Move is recorded.
    ///
    /// `dest` is the **location** of the destination. The FS boundary form is derived only once,
    /// here — a tag's identity key (#1319) cannot be built from the boundary path (the boundary
    /// form of a connection file system is `/home/alice`, which is different from the canonical URL
    /// `sftp://host/home/alice`), so the value before deriving is needed.
    ///
    /// `tag_keys` is the table of source keys fixed before dropping to boundary form
    /// (`TagController::transfer_tag_keys`). For a source that does not go through the app's list
    /// (external drop, `CF_HDROP`), they are built from the local path itself with
    /// `tag_follow::source_keys(None, …)`.
    ///
    /// `undo_src_dir` is the restore destination of the Undo of a move (FS boundary form). `None`
    /// means that the restore destination cannot be fixed uniquely, and that move is recorded as
    /// irreversible (`Opaque`). `None` is passed when the `CF_HDROP` of an external drop (#588)
    /// contains several parents, and for a transfer from a synthetic listing (#1644; each item has
    /// a different parent). It is not used for copy.
    ///
    /// When `sources` **spans several FSs**, the restore-destination FS is not fixed to one either,
    /// so `None` is put in `PendingTransfer::src_fs` (#1644). If one representative were put there,
    /// the reverse operation would throw a path of another FS at that FS (the accident form of
    /// #1545). The job side also records a transfer of several groups as irreversible
    /// (`TransferUndoAccumulator::note_group_count`), so the judgment is doubled, but the role here
    /// is to **not even hold the material of the reverse operation**.
    ///
    /// `paste_follow_up` is the cleanup of a paste (#873 / #874). **It cannot be made a form where
    /// the caller receives the `JobId` and queues it** — when the confirmation before the operation
    /// (#1484) is needed, we post and return, so at that point there is no `JobId` yet (#1957). So
    /// it holds on to the notes, and the side that managed to submit queues them / discards
    /// them if it could not. For anything other than a paste, [`PasteFollowUp::default`].
    ///
    /// Returns the assigned `JobId` (`None` if it could not be submitted, or if it was routed to
    /// the confirmation). **`None` means "was not submitted", not "was declined"** — it is also
    /// `None` at the moment it is routed to the confirmation, so a caller that wants to know
    /// whether it was accepted cannot measure it with this return value.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_transfer(
        state: &mut WindowState,
        is_move: bool,
        sources: Vec<TransferSource>,
        dest: VirtualPath,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        window: HWND,
        undo_src_dir: Option<PathBuf>,
        tag_keys: TagSourceKeys,
        paste_follow_up: PasteFollowUp,
    ) -> Option<crate::application::job_manager::JobId> {
        // Submit as is with the policy resolved from the settings. The policy is replaced only by a
        // retry (#1904; turns off unattended mode) and the destination input dialog (#2017; the
        // conflict policy for that one transfer only), so the substance is placed in
        // [`submit_transfer_with_policy`].
        let policy = super::transfer_policy(state);
        Self::submit_transfer_with_policy(
            state,
            is_move,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            policy,
            paste_follow_up,
        )
    }

    /// The body of [`submit_transfer`]. The difference is that it **receives the policy as an
    /// argument** (#1904).
    ///
    /// A retry from the list submits with unattended mode turned off — because submitting an item
    /// that was skipped according to the policy with the same policy would just be skipped again
    /// for the same reason. A transfer that goes through the destination input dialog (#2017)
    /// arrives after overwriting `unattended` with the conflict policy chosen there. So as not to
    /// increase the places that read the settings, the only readers are [`submit_transfer`] and the
    /// two routes above that call [`super::transfer_policy`] directly.
    ///
    /// **This function holds the confirmation before the operation (#1484).** If it were placed on
    /// the thin wrapper's side, only a retry from the list would bypass the confirmation — a
    /// transfer would start without confirmation for a user who explicitly set `before_copy = true`
    /// (the second P2 of the PR#1915 review).
    ///
    /// **Selecting a row in the list is "selection of the target", not the disabling of a
    /// setting.** The only users for whom "list → confirmation before the operation → overwrite
    /// confirmation" overlap are those who enabled the confirmation themselves, and such a person
    /// is precisely saying "ask me before starting". The aim of #1484 in narrowing the merge point
    /// to one (preventing misses every time an entry point is added; the same pattern as #1672) is
    /// also satisfied only by placing it here.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::presentation::windows::window_state) fn submit_transfer_with_policy(
        state: &mut WindowState,
        is_move: bool,
        sources: Vec<TransferSource>,
        dest: VirtualPath,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        window: HWND,
        undo_src_dir: Option<PathBuf>,
        tag_keys: TagSourceKeys,
        policy: super::TransferPolicy,
        paste_follow_up: PasteFollowUp,
    ) -> Option<crate::application::job_manager::JobId> {
        // A transfer in which an item with a mask (held filter, #2229) heads into itself or a
        // folder under it is refused before the confirmation. Without a mask, the shell/FS side
        // refuses "the destination is a subfolder of the source", but with a mask the items are
        // broken down into files and carried without creating the folder, so that protection does
        // not work, and if let through it would silently create `A\A\…` (the same decision as
        // `IntoSelfOrChild` of `evaluate_drop` is shared).
        if crate::domain::drop_target::masked_into_self(
            &sources,
            &dest.fs_boundary_path(),
            dest_fs.as_ref(),
        ) {
            // An exclude pattern (#1406) is refused for the same reason, but the "mask" is not
            // something the user attached, so the wording is separated.
            let excluded = sources
                .iter()
                .any(|s| matches!(s.subtree, Some(SubtreeFilter::Exclude(_))));
            let message = if excluded {
                crate::fl!("toast-transfer-excluded-into-self")
            } else {
                crate::fl!("toast-transfer-masked-into-self")
            };
            Self::warn_and_restore(state, message);
            return None;
        }
        // The confirmation before the operation (#1484). **The merge point of the copies / moves
        // the user starts is here** — menu / key copy and move, internal / external D&D, clipboard
        // paste, transfer to a bookmark, moving the selection into a new folder (#1412), and a
        // retry from the completion list (#1904) all come here. If it were placed per entry point,
        // misses would recur every time an entry point is added (the same pattern as #1672).
        //
        // **But it is not "one merge point".** There are three other routes that submit a transfer
        // job directly (recounted in #1916). Whoever adds a gatekeeper here must judge whether it
        // is enough for each of those three — if increased while not enough, the same setting would
        // have a different meaning per route.
        //
        // 1. **The return transfer of Undo / Redo** (`UndoController::submit_reverse` /
        //    `submit_forward`). This setting never stops an Undo — for the same reason that #1448
        //    does not make unattended mode apply to the return transfer, an Undo is the rollback of
        //    an operation the user has already answered once.
        // 2. **Folder sync** (`FolderSyncController::open_preview`). What is executed does not
        //    reduce to `(sources, dest)`, so it cannot be gathered. **Decided to be a permanent
        //    exception** (#1916).
        // 3. **Duplicate** (`Self::submit_duplicate`). A separate command whose destination is
        //    fixed to the current folder, and it carries "a new name per item" rather than
        //    `(sources, dest)`, so it cannot be gathered. **Only the confirmation before the
        //    operation was added to the submission source** (#1924) — approval is in the single
        //    place `Self::confirm_duplicate`, where for one item the name input doubles as it and
        //    for several items it consults `before_copy`.
        //
        // The submissions of 2 and 3 both live in `open_*` / `submit_*` because dialogs came to be
        // posted and opened (#1942). The decisions (approval, gatekeeper) are left before the post.
        //
        // The full reasons for 2 and 3 are in the comments at their submission points.
        //
        // This list is bound by `tests/transfer_convergence_test.rs`, which counts it by AST. When
        // a fourth appears the test turns red, so **it will not pass until it is decided whether to
        // add it to the list or gather it into the merge point**.
        //
        // `None` if declined. The caller handles it the same as "could not be submitted" (the move
        // declaration of the clipboard paste #873 also cannot get a JobId, so it declares nothing).
        //
        // **If the confirmation is to be shown, post** (#1957). This is a context that holds
        // `&mut WindowState`, and `MessageBoxW` too delivers the already-posted `AppMessage`s
        // inside the OS to the `wnd_proc` of the same thread. With the setting that needs no
        // confirmation (the default) it is submitted as is, so a post is interposed only when
        // actually asking (the same manner as the delete confirmation, #1942).
        //
        // **A lift (#1439) is confirmed regardless of the setting** — an operation in which a move
        // is followed by the deletion of an empty folder, treated as a destructive operation like
        // Files' Flatten. Even if `before_move` is on, the wording is the lift-specific one only
        // once (`transfer_confirm_text` looks at `lifts_contents` first).
        //
        // **A transfer with a held-filter mask (#2229) is also confirmed regardless of the setting,
        // like a lift.** It is an operation that silently carries only part of what is under a
        // folder, so the user is made to start it only after knowing that (if only part is copied
        // without their noticing, it could be mistaken for data loss).
        if Self::transfer_needs_confirm(state, is_move)
            || Self::lifts_contents(&sources)
            || Self::masks_scope(&sources).is_some()
        {
            // **Take the label down too.** The only thing that consumes `current_op_label` is the
            // `take()` in [`with_job_manager_history`](Self::with_job_manager_history), and every
            // caller sets "Copy" or "Move" just before coming here. This is **an early return
            // placed, for the first time, after the label was set**, so if it is not taken down it
            // lingers, and the progress of the next submitted job that carries no label (new
            // folder, new file) calls itself "Copy". The submission is continued by the delivery
            // destination, so the label is put on the request and carried along.
            let op_label = state.ui.current_op_label.take();
            Self::post_modal(
                window,
                ModalDialogKind::TransferConfirm {
                    request: Box::new(TransferConfirmRequest {
                        is_move,
                        sources,
                        dest,
                        dest_fs,
                        undo_src_dir,
                        tag_keys,
                        policy,
                        op_label,
                        paste_follow_up,
                    }),
                },
            );
            return None;
        }
        Self::submit_confirmed_transfer(
            state,
            is_move,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            policy,
            paste_follow_up,
        )
    }

    /// Submits an approved transfer (the split of #1957, which turned the confirmation of #1484
    /// into a post).
    ///
    /// **It holds no gatekeeper at all.** What comes here is either "the setting that needs no
    /// confirmation" or "the confirmation was answered", and the decisions are left in
    /// [`Self::submit_transfer_with_policy`] and [`Self::confirm_transfer_and_submit`].
    #[allow(clippy::too_many_arguments)]
    fn submit_confirmed_transfer(
        state: &mut WindowState,
        is_move: bool,
        sources: Vec<TransferSource>,
        dest: VirtualPath,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        window: HWND,
        undo_src_dir: Option<PathBuf>,
        tag_keys: TagSourceKeys,
        policy: super::TransferPolicy,
        mut paste_follow_up: PasteFollowUp,
    ) -> Option<crate::application::job_manager::JobId> {
        // The summary of the targets (#2018). The merge point per verb is this single place — there
        // are several routes that submit a transfer, counted in the leading comment of
        // `submit_transfer_with_policy`, but all of them merge here regardless of whether a
        // confirmation is interposed. The destination is `address_bar_path()` (the same convention
        // as [`Self::transfer_confirm_text`]; `fs_boundary_path()` becomes a bare ID on ID-based
        // clouds and is unreadable to the user).
        if let Some(label) = state.ui.current_op_label.as_mut() {
            let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();
            label.target = Some(summarize_targets(&names, Some(&dest.address_bar_path())));
            // A transfer with a held-filter mask (#2229) rewrites the verb. The progress dialog
            // shows only `operation` (the doc of [`OpLabel`]), so this is the only place that can
            // tell that a mask is attached.
            if let Some(mask) = Self::masks_scope(&sources) {
                let mask_label = crate::domain::suspicious_name::display_safe(mask).into_owned();
                label.operation = crate::fl!(
                    "progress-operation-masked",
                    operation = label.operation.clone(),
                    mask = mask_label.as_str()
                );
            }
        }
        let target_dir = dest.fs_boundary_path();
        // Note the identity used by the list at completion (#1904). **The completion notification
        // does not carry "where the transfer was heading"**, so the material needed for
        // resubmission can be taken only here. The verification flag this transfer actually uses
        // (`verify_move` for a move, `verify` for a copy). The same value as the `behavior` handed
        // to the job is noted for the list's retry and the Undo record (Redo) (#2621).
        let verify = if is_move {
            policy.verify_move
        } else {
            policy.verify
        };
        let report_pending =
            crate::presentation::windows::window_state::transfer_report_controller::PendingTransferReport {
                is_move,
                sources: sources.clone(),
                dest: dest.clone(),
                dest_fs: dest_fs.clone(),
                verify,
            };
        // Both the source FS and the placement at the destination are derived from **the same item
        // list as is handed to the job** (#1644 / #1645).
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingTransfer::from_sources(
                is_move,
                &sources,
                dest_fs.clone(),
                target_dir.clone(),
                undo_src_dir,
            )
            .with_verify(verify);
        // Tag following (#1319) also comes from the same item list. The source keys come from the
        // table fixed before dropping to boundary form (`tag_keys`) (what the completion
        // notification returns is an FS boundary path, and the canonical URL cannot be restored
        // from it, #2069).
        let follow = Self::transfer_tag_follow(state, is_move, &sources, &dest, &dest_fs, tag_keys);
        // The behavior of the transfer (access rights #1583 / folder modification time #1486 /
        // unattended mode #1448) is resolved from the settings just before submission. It is handed
        // over **after the borrow is closed** — re-reading the config inside the closure of
        // `with_job_manager_history` would make two places that read the settings in the middle of
        // the same operation.
        let job_id = Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardTransfer(pending)),
            |jm| {
                if is_move {
                    jm.request_move_items(
                        sources,
                        target_dir,
                        dest_fs,
                        Some(window.into()),
                        policy.behavior(policy.move_acl.clone(), true),
                    )
                } else {
                    jm.request_copy_items(
                        sources,
                        target_dir,
                        dest_fs,
                        Some(window.into()),
                        policy.behavior(policy.copy_acl.clone(), false),
                    )
                }
            },
        );
        if let (Some(id), Some(plan)) = (job_id, follow) {
            UndoController::register_tag_follow(state, id, plan);
        }
        if let Some(id) = job_id {
            state.ui.pending_transfer_report.insert(id, report_pending);
        }
        // Tie the cleanup of a paste (#873 / #874) to the `JobId`. Discarding it when it could not
        // be submitted is the job of `PasteFollowUp`'s `Drop`, so only the keeping side is written
        // here.
        if let Some(id) = job_id {
            paste_follow_up.keep(state, id);
        }
        job_id
    }

    /// Confirms before starting a transfer and, if approved, submits it (#1484; the post goes to
    /// the delivery destination of [`ModalDialogKind::TransferConfirm`], #1957).
    ///
    /// The borrow is in 3 segments (the same shape as `popup_host`). All gatekeepers are already
    /// done in [`Self::submit_transfer_with_policy`], and what remains here is only "ask, and
    /// connect the answer to the submission". **The material is not looked up again** — navigation
    /// and watch events are still delivered while modal, so re-taking the selection or the
    /// destination after closing would make a transfer different from what was answered.
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn confirm_transfer_and_submit(
        window: HWND,
        request: TransferConfirmRequest,
    ) {
        let TransferConfirmRequest {
            is_move,
            sources,
            dest,
            dest_fs,
            undo_src_dir,
            tag_keys,
            policy,
            op_label,
            paste_follow_up,
        } = request;
        // --- 1. Before opening ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. While modal: zero borrows ---
        let (title, message) = Self::transfer_confirm_text(is_move, &sources, &dest);
        let confirmed = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if !confirmed {
            // Declined = not submitted. The materialized items (#874) are cleaned up when
            // `paste_follow_up` is dropped.
            LayoutController::restore_focus(state);
            return;
        }
        // Set up again the label that was taken down (consumed by the `take()` of
        // `with_job_manager_history`).
        state.ui.current_op_label = op_label;
        Self::submit_confirmed_transfer(
            state,
            is_move,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            policy,
            paste_follow_up,
        );
    }

    /// Whether to confirm before starting a transfer (the gatekeeper predicate of #1484).
    ///
    /// It is consulted in two places — the merge point ([`Self::submit_transfer_with_policy`]) and
    /// the external drop ([`Self::handle_external_drop`]). **Since the predicate and the wording
    /// ([`Self::transfer_confirm_text`]) are shared, the way of reading the setting never diverges
    /// between routes.** Only the way of asking differs: the merge point posts, while the external
    /// drop closes the borrow and waits on the spot (#1957; the reason is in the doc of
    /// `handle_external_drop`).
    pub(super) fn transfer_needs_confirm(state: &WindowState, is_move: bool) -> bool {
        state.confirmation_policy().before_transfer(is_move)
    }

    /// The wording of the transfer confirmation dialog.
    ///
    /// It is built only after it has been decided to show it — a user who is not using the setting
    /// is not made to bear the building of strings on every transfer (the decision is held by
    /// [`Self::submit_transfer_with_policy`]).
    ///
    /// Showing the name only for a single item is the same manner as the delete confirmation
    /// ([`Self::delete_paths_inner`]). With "Copy 1 item to …", it is unclear what is about to be
    /// carried.
    ///
    /// The destination is `address_bar_path()` (the form people read). `fs_boundary_path()` is the
    /// form handed to the FS and becomes a bare ID on ID-based clouds, which the user cannot read.
    ///
    /// **A lift (#1439) returns dedicated wording first** (`confirm-lift*`) — with the same wording
    /// as a plain move, "the emptied folder is deleted" would not get across.
    fn transfer_confirm_text(
        is_move: bool,
        sources: &[TransferSource],
        dest: &VirtualPath,
    ) -> (String, String) {
        // Both the name and the destination are inserted after the bidirectional control characters
        // are opened up (#1987). `fl!` uses `set_use_isolating(false)` and does not enclose
        // inserted values in FSI/PDI, so a `U+202E` left in a name **reverses even the order of the
        // destination path that follows** — it would make the user press "Yes" on a sentence in
        // which both the name and the destination are fake, such as "Move `photoexe.png` to
        // `…\pmeT\`?". The destination gets the same treatment (PR#2070 review) — a Windows folder
        // name can contain a Bidi control character, so the spelling of the current folder could
        // disguise how the text after "will be deleted" looks.
        let dest_label =
            crate::domain::suspicious_name::display_safe(&dest.address_bar_path()).into_owned();
        let safe_name =
            |s: &TransferSource| crate::domain::suspicious_name::display_safe(&s.name).into_owned();
        if Self::lifts_contents(sources) {
            return (
                crate::fl!("confirm-lift-title"),
                match sources {
                    [only] => crate::fl!(
                        "confirm-lift-one",
                        name = safe_name(only),
                        dest = dest_label.as_str()
                    ),
                    many => crate::fl!(
                        "confirm-lift",
                        count = many.len().to_string(),
                        dest = dest_label.as_str()
                    ),
                },
            );
        }
        let (title, mut message) = if is_move {
            (
                crate::fl!("confirm-transfer-move-title"),
                match sources {
                    [only] => crate::fl!(
                        "confirm-transfer-move-one",
                        name = safe_name(only),
                        dest = dest_label.as_str()
                    ),
                    many => crate::fl!(
                        "confirm-transfer-move",
                        count = many.len().to_string(),
                        dest = dest_label.as_str()
                    ),
                },
            )
        } else {
            (
                crate::fl!("confirm-transfer-copy-title"),
                match sources {
                    [only] => crate::fl!(
                        "confirm-transfer-copy-one",
                        name = safe_name(only),
                        dest = dest_label.as_str()
                    ),
                    many => crate::fl!(
                        "confirm-transfer-copy",
                        count = many.len().to_string(),
                        dest = dest_label.as_str()
                    ),
                },
            )
        };
        // If a held-filter mask (#2229) is attached, add a note at the end of the body (a lift does
        // not look at `mask` even when combined, so it has already returned in the branch above).
        if let Some(mask) = Self::masks_scope(sources) {
            let mask_label = crate::domain::suspicious_name::display_safe(mask).into_owned();
            message.push_str("\n\n");
            message.push_str(&crate::fl!(
                "confirm-transfer-mask-note",
                mask = mask_label.as_str()
            ));
        }
        (title, message)
    }

    /// The tag-following plan of a transfer (#1319). Not built if not a single tag is attached.
    ///
    /// The source keys are derived from **the same item list as is handed to the job**. Looking up
    /// the list's `FileItem` again would derive twice from the same material, and one of them would
    /// become stale (#1645).
    fn transfer_tag_follow(
        state: &WindowState,
        is_move: bool,
        sources: &[TransferSource],
        dest: &VirtualPath,
        dest_fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
        tag_keys: TagSourceKeys,
    ) -> Option<crate::application::tag_follow::TagFollowPlan> {
        let store = state.ui.tags.store()?;
        // A user who is not using tags is not charged the cost of deriving keys either (the same
        // entry as the `is_empty` of #1317).
        if store.is_empty() {
            return None;
        }
        Some(
            crate::application::tag_follow::TagFollowPlan::from_transfer_sources(
                is_move,
                sources,
                dest.clone(),
                dest_fs.clone(),
                tag_keys,
            ),
        )
    }

    /// Submits a delete and registers the `ForwardDelete` context with the Undo foundation (#563).
    /// It is matched against the in-Recycle-Bin path of the completion notification
    /// (`TransferUndoInfo`), and only a deletion that could be captured records a reversible
    /// Delete.
    ///
    /// A permanent deletion with `permanent` true (#862) produces no in-Recycle-Bin path and cannot
    /// be restored, so the `ForwardDelete` context is not registered. **But it does go into the
    /// history** — if the completion notification arrives with no context,
    /// `UndoController::handle_completion` queues it as `Opaque` (cannot be undone) (#1758).
    /// Registering a context here again would queue it twice together with that `Opaque`.
    ///
    /// When `sources` **spans several FSs** (deletion from a cross-FS aggregated listing, #1757),
    /// neither the restore-destination FS nor the re-delete-destination FS of the reverse operation
    /// is fixed to one, so `None` is put in `PendingDelete::fs` and that deletion is recorded as
    /// `Opaque` ([`PendingDelete::from_sources`]).
    ///
    /// The keys for the tag following of a permanent deletion (#1319) are `tag_keys` (the table
    /// fixed by `TagController::transfer_tag_keys` before dropping to boundary form, #2069). If a
    /// route that calls with `permanent = true` is added, the side that gathers the targets must
    /// gather the keys too and pass them.
    ///
    /// `virtual_trash` is whether to set aside the items of a location without a Recycle Bin into
    /// the Virtual Trash (#1434). Only the route the user chose as a deletion makes it true — the
    /// source deletion of a move to the outside ([`Self::submit_virtual_move_delete`]) has already
    /// finished carrying the contents, so setting aside would double the transfer volume, and at
    /// the limit the move would end as "only a copy".
    ///
    /// [`PendingDelete::from_sources`]:
    ///     crate::presentation::windows::window_state::undo_controller::PendingDelete::from_sources
    pub(in crate::presentation::windows::window_state) fn submit_delete(
        state: &mut WindowState,
        sources: Vec<TransferSource>,
        tag_keys: TagSourceKeys,
        window: HWND,
        permanent: bool,
        virtual_trash: bool,
    ) {
        // The summary of the targets (#2018). The merge point per verb is this single place — both
        // permanent deletion and sending to the Recycle Bin, as well as the source deletion of a
        // tree-originated virtual move (`submit_virtual_move_delete`), merge here.
        if let Some(label) = state.ui.current_op_label.as_mut() {
            let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();
            label.target = Some(summarize_targets(&names, None));
        }
        // Both the target FS and the paths/names are derived from **the same item list as is handed
        // to the job** (#1757).
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingDelete::from_sources(
                &sources,
            );
        // A permanent deletion (#862) produces no in-Recycle-Bin path and cannot be restored, so no
        // context is registered. It is queued as `Opaque` on completion (#1758), so the history
        // cannot be skipped over.
        let ctx = (!permanent).then(|| JobHistoryContext::ForwardDelete(pending));
        // Tag following (#1319) is **for permanent deletion only**. Sending to the Recycle Bin is
        // "set aside" and can be restored by Undo or from Explorer, so it is right to leave the
        // assignments in place.
        let follow = permanent
            .then(|| Self::permanent_delete_tag_follow(state, &tag_keys))
            .flatten();
        let job_id = Self::with_job_manager_history(state, ctx, |jm| {
            if permanent {
                jm.request_delete_items_permanently(sources, Some(window.into()))
            } else if virtual_trash {
                // Only a deletion the user chose uses the Virtual Trash (#1434). The policy is the
                // current setting.
                jm.request_delete_items_to_virtual_trash(
                    sources,
                    Some(window.into()),
                    jm.virtual_trash(),
                )
            } else {
                jm.request_delete_items(sources, Some(window.into()))
            }
        });
        if let (Some(id), Some(plan)) = (job_id, follow) {
            UndoController::register_tag_follow(state, id, plan);
        }
    }

    /// The tag-following plan of a permanent deletion (#1319). Not built if not a single tag is
    /// attached.
    ///
    /// What is removed is the assignments of the target **and what is under it**
    /// (`TagFollowPlan::Forget` picks them up by prefix). It is applied to **only the items that
    /// were actually removed** — if even the tags of files that remained after a partial failure
    /// were dropped, only the tag would silently disappear although the real entity exists.
    ///
    /// The matching material is [`TransferUndoInfo::deleted_paths`] (#1764). The
    /// [`TransferUndoInfo::changed_any`] of #1757 says only that "**something** was removed", so it
    /// cannot serve as the judgment material, and previously the success of the whole job was the
    /// condition — in that case, on a partial failure **the tags of the side that was removed
    /// remained**, and the only recourse was to hand them to the
    /// [sweep](super::super::TagController::handle_sweep_missing).
    ///
    /// [`TransferUndoInfo::changed_any`]:
    ///     crate::application::job_manager::TransferUndoInfo::changed_any
    /// [`TransferUndoInfo::deleted_paths`]:
    ///     crate::application::job_manager::TransferUndoInfo::deleted_paths
    ///
    /// The keys are the table fixed by the submitting side before dropping to boundary form
    /// (`selection_transfer_sources_with_tag_keys`). The rows of a connection file system / flat ID
    /// in a cross-FS aggregated listing (`tag://{id}`) cannot be restored from the boundary path
    /// (#2069).
    fn permanent_delete_tag_follow(
        state: &WindowState,
        tag_keys: &TagSourceKeys,
    ) -> Option<crate::application::tag_follow::TagFollowPlan> {
        let store = state.ui.tags.store()?;
        if store.is_empty() {
            return None;
        }
        Some(crate::application::tag_follow::TagFollowPlan::Forget {
            sources: tag_keys.clone(),
        })
    }

    pub(super) fn get_selected_paths(state: &WindowState) -> Vec<PathBuf> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(path) = TreeController::get_tree_selected_path(state) {
                    vec![path]
                } else {
                    vec![]
                }
            }
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index()]
            .get_selected_paths(),
        }
    }

    /// Returns the (path, display name) pairs of the selected items. The display name holds the
    /// real name (`FileItem.name` / the tree node's text) rather than one derived from the path, so
    /// even on an FS where the path and the display name do not match, such as `gdrive://{id}`, the
    /// real name can be shown in confirmation dialogs and the like.
    ///
    /// **The path on the tree side is a lossy form for display and logs** (the canonical URL for
    /// connection file systems, a bare ID for flat-ID clouds). To make it the target of an FS
    /// operation, use [`Self::selection_operation_target`] (#1545; compression was aligned in
    /// #2086). **This form must not be restored with `VirtualPath::from_string`** — only `Physical`
    /// and FSs that return a canonical URL round-trip, and Google Drive / Box do not come back
    /// (#1880). If the meaning as a path is needed, take the node's `VirtualPath` directly with
    /// [`TreeController::get_tree_selected_vpath_with_name`].
    pub(super) fn get_selected_items(state: &WindowState) -> Vec<(PathBuf, String)> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                if let Some(item) = TreeController::get_tree_selected_path_with_name(state) {
                    vec![item]
                } else {
                    vec![]
                }
            }
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index()]
            .get_selected_items(),
        }
    }

    /// Returns the **target** of an FS operation and the **FS** that holds that target as a pair
    /// (#1545).
    ///
    /// The side that decides the target also decides the FS. Previously only the target switched on
    /// `last_focused_pane`, and the FS was unconditionally the active pane's current folder, so
    /// when the tree pointed to a place different from the active pane, it was submitted as a
    /// combination such as "a local path to the cloud FS" or "a raw cloud ID to the local FS". The
    /// latter becomes a **relative path** locally; for a delete, the failure of
    /// `SHCreateItemFromParsingName` was swallowed and nothing happened silently, and for a
    /// transfer `create_dir_all` created a real directory under the process's current directory.
    ///
    /// The returned path is in **FS boundary form**. Even if the FS is looked up from the tree
    /// node, leaving the path handed over as `to_path_buf()` (the canonical URL for connection file
    /// systems) turns into the mix-up of #870, so the FS and the path form are always decided
    /// together.
    ///
    /// `None` when the FS resolution fails (no provider corresponds to the scheme / the archive
    /// cannot be opened, etc.). `Navigator::resolve_fs` needs `&mut`, so this takes
    /// `&mut WindowState`.
    ///
    /// A row of a cross-FS aggregated listing points to a real entity on another FS, so compress
    /// and rename are resolved per row on the caller's side
    /// ([`Self::cross_fs_listing_compress_target`]
    /// #2106 / [`Self::cross_fs_listing_rename_target`] #2114).
    fn selection_operation_target(state: &mut WindowState) -> Option<SelectionTarget> {
        let items = Self::selection_operation_items(state);
        let fs = match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => {
                let vpath = TreeController::get_tree_selected_vpath(state)?;
                Self::resolve_node_fs(state, &vpath)?
            }
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index()]
            .get_current_fs(),
        };
        Some((items, fs))
    }

    /// Returns only the **target** of an FS operation (a path in FS boundary form and a display
    /// name).
    ///
    /// The only difference from [`Self::get_selected_items`] is the path form on the tree side;
    /// this one is a form that can be handed to the FS (#1545 / #963). The FS must always be
    /// decided as a pair with [`Self::selection_operation_target`] or [`Self::transfer_source_fs`]
    /// — using it alone brings back the inconsistency of this Issue.
    pub(super) fn selection_operation_items(state: &WindowState) -> Vec<(PathBuf, String)> {
        Self::selection_operation_entries(state)
            .into_iter()
            .map(|(path, name, _, _)| (path, name))
            .collect()
    }

    /// Returns [`Self::selection_operation_items`] with the **location the list carried** attached
    /// (#1645).
    ///
    /// The third is [`FileItem::relative_dir`](crate::domain::FileItem::relative_dir) — the folder
    /// where the item is located, seen from the origin of the recursive enumeration (#1303). Only a
    /// hierarchy-preserving copy reads it.
    ///
    /// **The way of deciding the targets is in this single place.** If the side that needs the
    /// location and the side that does not walked the selection separately, rules such as the
    /// exclusion of `..` and the fallback to the focused row would be scattered over two places,
    /// and when one is fixed the other is left behind (the same pattern as #1753).
    ///
    /// A tree node has no location (`None`). The tree's selection is a single item and is the place
    /// itself, so there is no subfolder to cut under the destination.
    fn selection_operation_entries(state: &WindowState) -> Vec<SelectionEntry> {
        match state.ui.layout_state.last_focused_pane {
            // A tree node is always a folder (#1984).
            FocusedPane::TreeView => TreeController::get_tree_selected_boundary_item(state)
                .into_iter()
                .map(|(path, name)| (path, name, None, true))
                .collect(),
            FocusedPane::ListView => Self::pane_selection_entries(state),
        }
    }

    /// Turns the selection of the active pane's list into an item list (does not look at where the
    /// focus is).
    ///
    /// The list-side branch of [`Self::selection_operation_entries`] cut out. It lets the routes
    /// that do not look at the tree (taking out from inside an archive, #1364) avoid copying the
    /// same derivation — written in two places, one would be left behind when the material the list
    /// carries grows.
    fn pane_selection_entries(state: &WindowState) -> Vec<SelectionEntry> {
        state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .get_selected_file_items()
            .into_iter()
            .map(|item| {
                // Evaluate `is_dir()` before moving `path` / `name` (#1984).
                let is_dir = item.is_dir();
                (item.path, item.name, item.relative_dir, is_dir)
            })
            .collect()
    }

    /// Resolves, from a `VirtualPath`, the FS that holds that location (#1545). It resolves with
    /// the **active pane**.
    ///
    /// The resolution that [`Self::commit_inline_rename_tree`] (#1050) held, moved out into a
    /// helper. The router picks the FS by the path's scheme, so the result does not change wherever
    /// the active pane is open (only for archives is the current location used to decide whether to
    /// reuse the opened entity).
    ///
    /// It is not limited to tree nodes — it is always this one when the target is a **place that
    /// cannot be substituted by the active pane's current FS**. A paste whose destination is a row
    /// of the list (#1501) is treated the same way too, because the rows of a cross-FS aggregated
    /// listing (`pinned://` / `tag://{id}`) point to real entities on other FSs.
    ///
    /// A caller whose notifying pane is not necessarily the active pane
    /// ([`Self::commit_inline_rename`], #2114) should use [`Self::resolve_fs_in_pane`] directly
    /// instead of this.
    fn resolve_node_fs(
        state: &mut WindowState,
        vpath: &VirtualPath,
    ) -> Option<std::sync::Arc<dyn crate::domain::FileSystem>> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        Self::resolve_fs_in_pane(state, active_idx, vpath)
    }

    /// Resolves, from a `VirtualPath`, the FS that holds that location with the **navigator of the
    /// specified pane** (#1545 / #2114).
    ///
    /// The body of [`Self::resolve_node_fs`] (originally fixed to `active_pane_index()`) moved out
    /// here. As with [`Self::commit_inline_rename`], where the notifying pane (`pane_index`) is not
    /// necessarily the active pane, the caller needs to be able to choose the navigator used for
    /// the resolution.
    fn resolve_fs_in_pane(
        state: &mut WindowState,
        pane_index: usize,
        vpath: &VirtualPath,
    ) -> Option<std::sync::Arc<dyn crate::domain::FileSystem>> {
        match state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .navigator
            .resolve_fs(vpath)
        {
            Ok(fs) => Some(fs),
            Err(e) => {
                log::error!("Failed to resolve filesystem for tree node: {}", e);
                None
            }
        }
    }

    /// Creates a new folder (`K` / `IDM_DIR_NEW`).
    ///
    /// The dialog is posted and opened (#1942). Opening it here would bring `&mut WindowState` into
    /// `run_modal_loop`.
    pub fn handle_create_dir(window: HWND) {
        Self::post_modal(window, ModalDialogKind::CreateDir { prefer_move: false });
    }

    /// Creates a new folder and moves the selected items into it all at once
    /// (`IDM_DIR_NEW_WITH_SELECTION`, #1412).
    ///
    /// The dialog that opens is the same as for `K`; the only difference is that "move the selected
    /// items into this folder" is checked from the start. The outcome is the same as Shift+Enter on
    /// the dialog side — it is meant to put an entry point that is not hidden behind a modifier key
    /// into the menu and the palette (a proposal from Dolphin, #1340).
    pub fn handle_create_dir_with_selection(window: HWND) {
        Self::post_modal(window, ModalDialogKind::CreateDir { prefer_move: true });
    }

    /// The **before-opening** part of creating a new folder (segment 1). Gathers the dialog's
    /// material as values.
    ///
    /// Nothing can be created in a read-only place (an archive, etc.) or a synthetic view such as
    /// search results (#1328 / #2256). The menu and the palette are grayed out by
    /// `needs_writable_real_dest`, but a `[keybindings]` key does not pass through there.
    fn create_dir_request(state: &mut WindowState, prefer_move: bool) -> Option<CreateDirRequest> {
        let ctx = OperationContext::from_state(state);
        let active_idx = state.ui.pane_manager.active_pane_index();
        if !Self::real_dest_or_warn(state, active_idx, &ctx.active_fs) {
            return None;
        }
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();
        // Whether to show the checkbox is decided by **only a cheap judgment** (#1412). Per-item FS
        // resolution goes through the router (a confirmation for a cloud that is not signed in,
        // opening the real entity for an archive), so it is not something to trigger on every plain
        // creation. The actual resolution comes after the dialog.
        let offer_move = Self::can_offer_move_into_new_dir(state);
        // The initial value of "open this folder after creating" is the previous choice (#1483).
        // Reading and writing the settings is done from the UI thread by convention (the same
        // manner as `last_extract_skip_single_root` of extraction).
        let entered_last_time = state
            .services
            .config_repository
            .as_ref()
            .is_some_and(|repo| repo.load().last_create_dir_enter_created());
        Some(CreateDirRequest {
            ctx,
            active_idx,
            current,
            offer_move,
            prefer_move,
            entered_last_time,
        })
    }

    /// Submits a bulk folder creation (#1365). `parent` is the FS boundary path of the **parent**
    /// of the creation destination, and each item of `entries` is a sequence of segments from the
    /// parent (the result of `parse_bulk_dir_input`).
    ///
    /// The history (`ForwardCreateDirs`) and the receptacle for the result (`pending_create_dirs`)
    /// are registered under the same `JobId`. The result is turned into a toast by
    /// `handle_file_op_complete` when the completion notification is received.
    pub(crate) fn submit_create_dirs(
        state: &mut WindowState,
        window: HWND,
        parent: PathBuf,
        entries: Vec<Vec<String>>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> Option<crate::application::job_manager::JobId> {
        let outcome = std::sync::Arc::new(std::sync::Mutex::new(
            crate::application::job_manager::CreateDirsOutcome::default(),
        ));
        let targets: Vec<String> = entries.iter().map(|e| e.join("\\")).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-create-dir"))
                .with_target(summarize_targets(&targets, None)),
        );
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingCreateDirs {
                fs: active_fs.clone(),
                parent: parent.clone(),
                entries: entries.clone(),
            };
        let outcome_for_job = outcome.clone();
        let job_id = Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardCreateDirs(pending)),
            |jm| {
                jm.request_create_dirs(
                    parent,
                    entries,
                    active_fs,
                    Some(window.into()),
                    outcome_for_job,
                )
            },
        );
        if let Some(id) = job_id {
            state.ui.pending_create_dirs.insert(id, outcome);
        }
        job_id
    }

    /// Turns the reason the bulk-creation input (#1365) could not be interpreted into toast
    /// wording.
    fn bulk_dir_input_error_message(e: &crate::domain::bulk_dir_spec::BulkDirInputError) -> String {
        use crate::domain::bulk_dir_spec::BulkDirInputError;
        match e {
            BulkDirInputError::Empty => crate::fl!("toast-create-dirs-empty"),
            BulkDirInputError::AbsolutePath(item) | BulkDirInputError::InvalidSegment(item) => {
                crate::fl!("toast-create-dirs-invalid", item = item.as_str())
            }
        }
    }

    /// The body of creating a new folder (the delivery destination of
    /// [`ModalDialogKind::CreateDir`], #1942).
    ///
    /// Splits the borrow into 3 segments, "before opening / while modal / after closing" (the same
    /// shape as `popup_host`). **Only `prefer_move` is put on the post** — the place to create is
    /// the active pane's current folder and can be taken again from `WindowState`. The material for
    /// the move (the selection) is by design gathered **after the dialog** (the comment of
    /// [`Self::plan_move_into_new_dir`]), so there is no need to turn it into a value at the moment
    /// of the press and carry it along.
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_create_dir(window: HWND, prefer_move: bool) {
        // --- 1. Before opening: take out the needed values and close the borrow ---
        let Some(request) = (unsafe { popup_host::state_of(window) })
            .and_then(|state| Self::create_dir_request(state, prefer_move))
        else {
            return;
        };
        let CreateDirRequest {
            ctx,
            active_idx,
            current,
            offer_move,
            prefer_move,
            entered_last_time,
        } = request;
        let OperationContext {
            active_fs,
            history,
            font,
            history_manager,
            dialog_service,
            registered_folder_manager,
        } = ctx;

        // --- 2. While modal: zero borrows of `WindowState` ---
        let outcome = dialog_service
            .show_create_dir_dialog(
                window,
                &crate::fl!("toolbar-mkdir"),
                history,
                font,
                history_manager,
                registered_folder_manager,
                offer_move,
                prefer_move && offer_move,
                entered_last_time,
            )
            .unwrap_or_else(|e| {
                log::error!("show_create_dir_dialog failed: {}", e);
                None
            });

        // --- 3. After closing: take it again, then continue ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some((new_name, move_selection, enter_created)) = outcome else {
            LayoutController::restore_focus(state);
            return;
        };

        // Remember it as the next initial value (#1483). It is written only when it changed, so as
        // not to rewrite the settings file every time `K` is pressed (the same as extraction).
        if enter_created != entered_last_time
            && let Some(repo) = state.services.config_repository.as_ref()
        {
            let mut config = repo.load();
            config.last_create_dir_enter_created = Some(enter_created);
            if let Err(e) = repo.save(&config) {
                log::warn!("Failed to save the new folder creation options: {e}");
            }
        }

        // The dispatch of bulk creation (#1365). Input that contains no separator (`|`, newline,
        // `\`, `/`) is not interpreted and is handed to the conventional single creation — deciding
        // which names can be created has been left to the FS (clouds allow `?` and the like), so
        // applying a new check to a name with no separator would be a regression that rejects names
        // that could be created.
        //
        // Input that contains a separator is created by the bulk-creation job in every case
        // **except when it folds into one item with no hierarchy**. A one-item hierarchy (`a\b\c`)
        // is not sent to the conventional single creation either — `CreateDirJob` does not split
        // the name and passes it to the FS as is, so on Google Drive, which allows `\` in a name,
        // one folder named `a\b` would be created, and on SFTP and the like it would fail for lack
        // of a parent. The bulk-creation job creates level by level.
        let (new_name, bulk) = if new_name.contains(['|', '\n', '\r', '\\', '/']) {
            let entries = match crate::domain::bulk_dir_spec::parse_bulk_dir_input(&new_name) {
                Ok(entries) => entries,
                Err(e) => {
                    Self::warn_and_restore(state, Self::bulk_dir_input_error_message(&e));
                    return;
                }
            };
            if crate::domain::bulk_dir_spec::is_single_plain(&entries) {
                (entries[0][0].clone(), None)
            } else if entries.len() > 1 && move_selection {
                // The move destination is not fixed to one. Refuse without creating anything (if we
                // created and then dropped only the move, the selection the user wanted to gather
                // would stay scattered while only the creation happened).
                Self::warn_and_restore(state, crate::fl!("toast-create-dirs-move-needs-single"));
                return;
            } else {
                // For one item, the destination of the move / entry is the real path of each level
                // that the result carries (`CreateDirsOutcome::chain`). The name put in the notes
                // is for the display and the synthetic path of the gatekeeper, with the hierarchy
                // joined by `\`.
                (entries[0].join("\\"), Some(entries))
            }
        } else {
            (new_name, None)
        };
        // Do not enter on a multiple creation (which one to enter is not decided). Remembering the
        // setting was already done above.
        let enter_created = enter_created && bulk.as_ref().is_none_or(|e| e.len() == 1);

        // Gather the material for the move here. **The creation is always performed** — returning
        // without creating the folder just because the material is not complete would throw away
        // even the name the user typed (the existing policy of not rolling back a partial failure
        // automatically, the same as #543 / #544). The reason it is not complete is told by a
        // toast.
        let pending = move_selection
            .then(|| Self::plan_move_into_new_dir(state, &current, &new_name))
            .flatten();

        // What is handed to the FS is the "FS boundary path" (`fs_boundary_path` of #778).
        // `to_path_buf()` returns the **canonical URL** for connection file systems
        // (sftp/ftp/webdav), so passing it as is gives an invalid path such as
        // `MKCOL /webdav://user@host:port/new` and fails with 409. For URL/ID-based clouds
        // `fs_boundary_path()` delegates to `to_path_buf()`, so the behavior does not change.
        let current_path = current.fs_boundary_path();
        let job_id = match bulk {
            Some(entries) => {
                Self::submit_create_dirs(state, window, current_path, entries, active_fs)
            }
            None => {
                let record = Self::create_dir_record(active_fs.clone(), &current_path, &new_name);
                let (parent, name) = (current_path.clone(), new_name.clone());
                state.ui.current_op_label = Some(
                    OpLabel::new(crate::fl!("progress-operation-create-dir"))
                        .with_target(summarize_targets(std::slice::from_ref(&new_name), None)),
                );
                Self::with_job_manager_history(
                    state,
                    Some(JobHistoryContext::Forward(record)),
                    |fs| fs.request_create_dir(parent, name, active_fs, Some(window.into())),
                )
            }
        };
        if let (Some(job_id), Some(pending)) = (job_id, pending) {
            state.ui.pending_move_into_new_dir.insert(job_id, pending);
        }
        // Unlike the move, the entry **needs no material gathered** (no gatekeeper either — a
        // folder that was just created can always be opened). All that is noted is "in which pane,
        // and where it was created", and the actual transition destination is built from the real
        // path the completion notification carries (#1483).
        if let (Some(job_id), true) = (job_id, enter_created) {
            state.ui.pending_enter_created_dir.insert(
                job_id,
                PendingEnterCreatedDir {
                    pane_index: active_idx,
                    parent: current,
                    name: new_name,
                },
            );
        }
        LayoutController::restore_focus(state);
    }

    /// Opens the created folder as is (#1483).
    ///
    /// What is opened is **the place actually created, which the completion notification carries**.
    /// The synthetic `{parent}/{name}` is not used for the same reason as
    /// [`move_into_created_dir`](Self::move_into_created_dir): locally it would be the path before
    /// normalization, and on id-based clouds (Google Drive / Box) an id that does not exist.
    ///
    /// **It opens only when the pane's active tab is still at the creation destination.** Creation
    /// is a job, so on the cloud it takes hundreds of ms to several seconds until completion. If
    /// the user moved to another folder or switched tabs in the meantime, it would send a tab they
    /// do not remember pressing `K` in to another folder. What is checked is **the location, not
    /// the identity of the tab**, so if the user switched to another tab that has the same location
    /// open, that tab is the one that opens.
    pub(super) fn enter_created_dir(
        state: &mut WindowState,
        window: HWND,
        pending: PendingEnterCreatedDir,
        created: Option<Vec<PathBuf>>,
    ) {
        let Some(created) = created.filter(|c| !c.is_empty()) else {
            // The creation succeeded but the real path is not carried. Substituting a synthetic
            // path would try to open a place that does not exist on id-based clouds, so we do not
            // enter.
            log::error!(
                "The creation succeeded but the path of the created item is missing from the completion notification (entry aborted)"
            );
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pending.pane_index) else {
            return;
        };
        if pane.get_current_path().to_canonical_url() != pending.parent.to_canonical_url() {
            // The folder or the tab moved after the creation was submitted. Stay silently — "did
            // not enter" is conveyed by the screen staying as it is, so no toast is shown.
            return;
        }
        let target = created_dir_location(&pending.parent, &created, &pending.name);
        NavigationController::navigate_to_path(state, window, pending.pane_index, target, None);
    }

    /// Whether "move the selected items into this folder" may be offered (#1412).
    ///
    /// **Only when the list has the focus and the selection is not empty.** The tree is excluded
    /// because the tree's selection is "the place itself" — it could end up putting the current
    /// folder itself (or its ancestor) into the folder created directly under it. Moving a single
    /// place is the job of the move command, and it also departs from the meaning of this feature,
    /// "gather a scattered selection".
    ///
    /// No FS is looked up here (see the comment of [`Self::create_dir`]).
    pub(super) fn can_offer_move_into_new_dir(state: &WindowState) -> bool {
        state.ui.layout_state.last_focused_pane == FocusedPane::ListView
            && !Self::selection_operation_items(state).is_empty()
    }

    /// Builds the material of the move to be submitted following the creation (#1412). If it cannot
    /// be built, shows a toast and returns `None`.
    ///
    /// The gatekeeper is gathered into [`evaluate_drop`] — self / descendant, redundant, and
    /// read-only source or destination should be judged by the same rules as D&D, and rewriting
    /// them here would split them into two places (the pattern of #1753). The destination itself
    /// does not exist yet, so **the synthetic path of the place about to be created is used for the
    /// judgment**. The destination actually handed to the transfer is rebuilt from the real path
    /// the completion notification carries ([`PendingMoveIntoNewDir`]).
    ///
    /// **On an FS whose synthetic path does not match the real one, only the judgments that look at
    /// path containment (self / descendant, redundant) become approximate** — because the `join` of
    /// id-based clouds (Google Drive / Box) does not know the new id and stacks up the folder name.
    /// The approximation errs in the direction of "letting it through", and beyond that the job
    /// handles it correctly with the real id. The read-only judgment looks at the FS itself, so it
    /// is exact here too.
    fn plan_move_into_new_dir(
        state: &mut WindowState,
        parent: &VirtualPath,
        name: &str,
    ) -> Option<PendingMoveIntoNewDir> {
        // A root (the root of a drive / cloud service) cannot be a transfer source (#1164).
        if Self::selection_contains_root(state) {
            Self::warn_and_restore(state, crate::fl!("toast-move-into-new-folder-failed"));
            return None;
        }
        // The root of a synced folder cannot be moved (#2440). A defense not reachable from the
        // current UI — the offer is limited to list focus (`can_offer_move_into_new_dir`), and in a
        // `sync://` listing the current folder is read-only and the creation itself is refused. It
        // is placed so that the sync root is not moved even if the offer conditions or the rules
        // for the creation destination change.
        if Self::synced_root_selection(state) {
            Self::warn_and_restore(state, crate::fl!("toast-synced-root-not-movable"));
            return None;
        }
        // A resolution failure (#2115) is not routed through the merge point here — this entry
        // point already has the dedicated toast `toast-move-into-new-folder-failed`, and the same
        // notice is fine whatever the reason.
        let sources =
            Self::selection_transfer_sources_with_tag_keys(state, TransferPlacement::Flat)
                .ok()
                .filter(|(s, _)| !s.is_empty());
        let Some((sources, tag_keys)) = sources else {
            // The source FS could not be looked up (sign-out, connection loss #1545 / synthetic
            // listing #1644), or the selection disappeared after the offer. The same notice is
            // right for both.
            Self::warn_and_restore(state, crate::fl!("toast-move-into-new-folder-failed"));
            return None;
        };
        let dest_fs =
            state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()].get_current_fs();
        // A place with nothing under it (an opaque sharing link, #1808) cannot have a folder
        // created in the first place = the synthetic path of the destination cannot be built
        // either. If it were not dropped here, the result of `join` would become "another sharing
        // URL", and the gatekeeper would decide on **a completely different place**.
        let Some(planned) = parent.join(name) else {
            Self::warn_and_restore(state, crate::fl!("toast-move-into-new-folder-failed"));
            return None;
        };
        if evaluate_drop(
            true,
            &sources,
            &planned.fs_boundary_path(),
            dest_fs.as_ref(),
        ) != DropEligibility::Eligible
        {
            Self::warn_and_restore(state, crate::fl!("toast-move-into-new-folder-failed"));
            return None;
        }
        Some(PendingMoveIntoNewDir {
            sources,
            parent: parent.clone(),
            name: name.to_string(),
            dest_fs,
            undo_src_dir: Self::selection_src_parent(state),
            tag_keys,
        })
    }

    /// Moves the noted selected items into the folder whose creation has finished (#1412).
    ///
    /// `created` is **the place actually created, which the completion notification carries** (FS
    /// boundary form; a sequence of the real path of each level whose last element is the created
    /// folder — see [`created_dir_location`]). The synthetic `{parent}/{name}` is not used, in line
    /// with the convention of [`WritableFileSystem::create_dir`] — locally it is the path after
    /// normalization, and on id-based clouds the newly assigned id, neither of which is known at
    /// submission.
    ///
    /// [`WritableFileSystem::create_dir`]: crate::domain::file_system::WritableFileSystem::create_dir
    pub(super) fn move_into_created_dir(
        state: &mut WindowState,
        window: HWND,
        pending: PendingMoveIntoNewDir,
        created: Option<Vec<PathBuf>>,
    ) {
        let Some(created) = created.filter(|c| !c.is_empty()) else {
            // The creation succeeded but the real path is not carried. Substituting a synthetic
            // path would throw it at another place (a nonexistent id) on id-based clouds, so we do
            // not move.
            log::error!(
                "The creation succeeded but the path of the created item is missing from the completion notification (move aborted)"
            );
            Self::warn_and_restore(state, crate::fl!("toast-move-into-new-folder-failed"));
            return;
        };
        let dest = created_dir_location(&pending.parent, &created, &pending.name);
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-move")));
        Self::submit_transfer(
            state,
            true,
            pending.sources,
            dest,
            pending.dest_fs,
            window,
            pending.undo_src_dir,
            pending.tag_keys,
            PasteFollowUp::default(),
        );
    }

    /// Builds the Undo record of creating a new folder (#1086).
    ///
    /// `dir` is the FS boundary directory path. Using `dir.join(name)` here would also insert
    /// Windows' `\` into a URL / server absolute path / ID chain (the convention of [`join_child`],
    /// #1079). The dangerous part is **the side where a path containing `\` is recorded as
    /// `OperationRecord::Create.created` and becomes the input of a later operation**:
    /// `graph_api_utils::encode_item_path_for_api` splits only on `/`, so a segment containing `\`
    /// becomes `%5C`, and Graph cannot find an item of that name.
    ///
    /// However, **that later operation does not currently occur on the cloud** (real-machine
    /// verification of #1086). Only Undo / Redo use `created`, and the `is_undoable()` of
    /// `OperationRecord::Create` is `fs.as_shell_actionable().is_some()` (local / shell FS only),
    /// so on the cloud it stops at "The last operation cannot be undone". The reason for fixing
    /// this is not to remove actual harm but to fully uphold the FS boundary path convention (#963
    /// / #970 /
    /// #1079) on the building side — so that it does not break silently when an FS that does not
    /// absorb `\` increases, or when Undo is made possible on the cloud.
    ///
    /// **What is handed to the job is not this synthetic path but the `(parent, name)` pair**
    /// (#1855). What is built here is only the spelling of the created item that goes into the
    /// history; the place actually created is the real path the completion notification carries.
    fn create_dir_record(
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        dir: &std::path::Path,
        name: &str,
    ) -> OperationRecord {
        OperationRecord::Create {
            fs,
            created: join_child(dir, name),
            name: name.to_string(),
            kind: CreateKind::Dir {
                parent: dir.to_path_buf(),
            },
        }
    }

    /// Creates an empty file (`New File`) in the current folder (`N` / `IDM_FILE_NEW`).
    ///
    /// **The resolution of a unique name is not done here** (#1079). The judgment is calls to
    /// `exists` / `resolve_existing`, which on cloud FSs become synchronous HTTP via
    /// `block_on_async`. SharePoint takes several round trips per judgment including site/drive
    /// resolution, and loops more as same-named items increase, so running it on the UI thread
    /// froze it for hundreds of ms to several seconds before the job was submitted. The resolution
    /// is entrusted to the job (worker thread), and here we only pass the base name and submit.
    ///
    /// The "Undo can identify the created item" of #541 is satisfied by registering the
    /// `ForwardCreateFile` context and finalizing the record with **the path actually created**,
    /// which the completion notification carries (the same form as copy/move #560, delete #563 and
    /// batch rename #935).
    pub fn handle_create_file(state: &mut WindowState, active_idx: usize, window: HWND) {
        use crate::application::unique_name::NEW_FILE_BASE_NAME;

        let pane = &state.ui.pane_manager.panes[active_idx];
        // Pass the FS boundary path (to avoid it becoming the canonical URL for connection file
        // systems; see `handle_create_dir`).
        let current_path = pane.get_current_path().fs_boundary_path();
        let active_fs = pane.get_current_fs();
        // Nothing can be created in a read-only place or a synthetic view such as search results
        // (#1328 / #2256; the same reason as `handle_create_dir`).
        if !Self::real_dest_or_warn(state, active_idx, &active_fs) {
            return;
        }
        let pending = PendingCreateFile {
            fs: active_fs.clone(),
            parent: current_path.clone(),
            base_name: NEW_FILE_BASE_NAME.to_string(),
        };
        // The target name is assigned by the job after submission (moved on to `(2)` etc. to avoid
        // a collision), so only the verb is set up here.
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("progress-operation-create-file")));
        Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardCreateFile(pending)),
            |fs| {
                fs.request_create_file(
                    current_path,
                    NEW_FILE_BASE_NAME.to_string(),
                    active_fs,
                    Some(window.into()),
                )
            },
        );
    }

    /// Creates a file in the current folder from the shell's "New" templates (#884).
    ///
    /// `menu_index` is the position in
    /// [`shell_new::templates`](crate::infrastructure::shell_new::templates) (the submenu carries
    /// the first n entries of the same order, so it matches the position on the menu). The
    /// generated name follows Explorer, and on a collision moves on to `(2)`, `(3)` …
    /// ([`Self::unique_template_name`]).
    ///
    /// The template's entity is written directly to the local file system, so it cannot be created
    /// unless the current folder is a local physical folder. The menu does not list templates for
    /// non-local locations, but the pane can also change after the menu is opened, so it is judged
    /// here too (the same handling as `.lnk` creation #882).
    pub fn handle_create_from_template(state: &mut WindowState, menu_index: usize) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_idx = state.ui.pane_manager.active_pane_index();
        let Some(template) = crate::infrastructure::shell_new::templates()
            .get(menu_index)
            .cloned()
        else {
            return;
        };
        if !Self::local_physical_dest_ok(state, active_idx) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-new-local-only")));
            }
            return;
        }

        let pane = &state.ui.pane_manager.panes[active_idx];
        let active_fs = pane.get_current_fs();
        let current_path = pane.get_current_path().fs_boundary_path();
        // Fix the unique name before submission (making the generated path deterministic so that
        // Undo can identify the target; #541). Template creation is already limited to a local real
        // folder by the preceding `local_physical_dest_ok`, and `exists` is a local syscall, so it
        // may be resolved on the UI thread (new file creation, which becomes synchronous HTTP on
        // the cloud, was moved to the job side; #1079).
        let name = {
            let fs = active_fs.clone();
            let parent = current_path.clone();
            Self::unique_template_name(&template, move |n| {
                crate::application::unique_name::name_exists(fs.as_ref(), &parent, n)
            })
        };
        let created = current_path.join(&name);
        let record = Self::template_create_record(
            active_fs.clone(),
            &current_path,
            &created,
            &name,
            &template,
        );
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-create-from-template"))
                .with_target(summarize_targets(std::slice::from_ref(&name), None)),
        );
        Self::with_job_manager_recorded(state, Some(record), |jm| {
            jm.request_create_from_template(template, created)
        });
        // Enter the edit in place as soon as it appears in the list (via #899). With the same feel
        // as Explorer's "New", the name can be retyped right after creation.
        state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_name(name));
    }

    /// Builds the Undo/Redo record of template creation (#884).
    ///
    /// **It must not be made `CreateKind::File`.** The Redo of that one creates an empty file, so a
    /// `.zip` (`Data`) or an Office template (`FileName`) would turn into 0 bytes on Undo → Redo
    /// (PR
    /// #1067 review P1). The template is a value, so it can be held in the record as is.
    fn template_create_record(
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        parent: &std::path::Path,
        created: &std::path::Path,
        name: &str,
        template: &crate::domain::shell_new::ShellNewTemplate,
    ) -> OperationRecord {
        OperationRecord::Create {
            fs,
            created: created.to_path_buf(),
            name: name.to_string(),
            kind: CreateKind::FromTemplate {
                parent: parent.to_path_buf(),
                template: template.clone(),
            },
        }
    }

    /// Decides the unique name of a file created from a template (#884).
    ///
    /// The base name gives priority to the registry's `ShellNew\ItemName` (for `.zip`,
    /// `新しい圧縮された (ZIP) フォルダー` and the like), and if there is none, builds
    /// "New &lt;kind&gt;" from the kind name with i18n. How the sequence number is attached is
    /// [`Self::unique_name_with_stem`].
    fn unique_template_name<F>(
        template: &crate::domain::shell_new::ShellNewTemplate,
        exists: F,
    ) -> String
    where
        F: Fn(&str) -> bool,
    {
        Self::unique_name_with_stem(&Self::template_stem(template), &template.extension, exists)
    }

    /// The base name (without extension) of a file created from a template. Gives priority to the
    /// registry's `ShellNew\ItemName`, and if there is none, builds "New &lt;kind&gt;" from the
    /// kind name. The default prefix of bulk file creation (#2678) is decided by the same rule.
    pub(crate) fn template_stem(template: &crate::domain::shell_new::ShellNewTemplate) -> String {
        template.item_name.clone().unwrap_or_else(|| {
            crate::fl!("shellnew-item-name", kind = template.display_name.clone())
        })
    }

    /// Taking `<stem><ext>` as the base, if it collides, puts a sequence number **before the
    /// extension**, as "... (2)", "... (3)", like Explorer (attaching it at the end would change
    /// the extension and break the association).
    ///
    /// It is cut out as a pure function that does not touch i18n ([`Self::unique_template_name`]
    /// holds only how the base name is decided). This is so that the test of the numbering rule is
    /// not affected by the initialization order of the global translation loader — `fl!` returns
    /// the key string when the loader is uninitialized, and only a standalone run fails.
    fn unique_name_with_stem<F>(stem: &str, ext: &str, exists: F) -> String
    where
        F: Fn(&str) -> bool,
    {
        let mut name = format!("{stem}{ext}");
        let mut counter = 2;
        while exists(&name) {
            name = format!("{stem} ({counter}){ext}");
            counter += 1;
        }
        name
    }

    /// When the list is updated, starts the edit in place if the row that was held pending (a newly
    /// created item #884 / the destination of `Tab` #1453) has appeared.
    ///
    /// It is called only at the **end** of the enumeration-completion handling
    /// (`handle_list_dir_complete`). There are other routes by which the list moves, but starting
    /// from any of them gets trampled right after and the edit disappears — confirmed on a real
    /// machine:
    ///
    /// - The differential of the file watch (`apply_fs_events`) inserts the row earliest, but the
    ///   re-enumeration after the following creation job completes rebuilds the whole model with
    ///   `set_model`.
    /// - Right after that re-enumeration is reflected (`apply_items_to_pane`) is also too early.
    ///   The watch events held pending during the enumeration are applied by `apply_fs_events`
    ///   right after, and the differential touches the model and folds the edit.
    ///
    /// The re-enumeration always runs when the creation job completes (`refresh_ui_after_op`). If
    /// the row is not there yet, the pending value is not consumed and is carried over to the next
    /// re-enumeration (because the order of the creation's completion and the list update is not
    /// guaranteed).
    ///
    /// It also waits while the stat of the watch events is running in the background (#1206). When
    /// that result returns, the differential touches the model, so starting here would also get
    /// trampled. The stat-completion side (`handle_fs_events_statted`) calls it again **after** the
    /// differential is applied.
    pub(in crate::presentation::windows::window_state) fn try_begin_pending_inline_rename(
        state: &mut WindowState,
        pane_index: usize,
    ) {
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};
        if fs_event_stat::is_in_flight(&state.ui.fs_event_stat, StatKey::List(pane_index)) {
            return;
        }
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let tab = pane.active_tab();
        let Some(pending) = tab.pending_inline_rename.clone() else {
            return;
        };
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };
        let mut found: Option<i32> = None;
        lv.for_each_item(&mut |index, _stable_id, item| {
            if found.is_none() && pending.matches(item) {
                found = Some(index as i32);
            }
        });
        let Some(index) = found else {
            return;
        };
        lv.set_selected_item(index);
        lv.ensure_visible(index);
        // A pending that only places the cursor (smart paste #1367) does not start an edit.
        let started = pending.edit.then(|| {
            let rows_named_by_path = Self::is_shell_listing(pane.get_current_path());
            Self::start_inline_rename_at(lv.as_ref(), index as usize, rows_named_by_path)
        });
        // The row was found, so the pending is used up whether or not the start succeeded. If it
        // were left, the edit would start over and over at the next re-enumerations.
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.active_tab_mut().pending_inline_rename = None;
        }
        // When a newly created item lines up near the end of the list, `ensure_visible` jumps a
        // long way. The view does not notify its parent of this programmatic scroll, so the role
        // resolution of the row that appeared is submitted here (#1116). The seed at the previous
        // enumeration completion was submitted for the visible range before the scroll.
        RolesController::update_roles_viewport_for_active_tab(state, pane_index);
        if started.is_some_and(|s| s != InlineRenameStart::Started) {
            log::debug!(
                "Could not start the edit in place for {} (selection only)",
                pending.name
            );
        }
    }

    pub fn handle_delete_paths(state: &mut WindowState, window: HWND) {
        Self::handle_delete_selection(state, window, false);
    }

    /// Permanent deletion that does not go through the Recycle Bin (#862, `Shift+Delete` /
    /// `Ctrl+D`). On an FS that cannot guarantee permanent deletion (`supports_permanent_delete` is
    /// false), it is treated as a normal delete.
    pub fn handle_delete_paths_permanently(state: &mut WindowState, window: HWND) {
        Self::handle_delete_selection(state, window, true);
    }

    /// Deletes the **selection** on the side that currently has the focus.
    ///
    /// The target and the FS are returned by [`Self::selection_transfer_sources`] **as a pair per
    /// item** (#1545 / #1757). Previously only the target switched with the focus and the FS was
    /// fixed to the active pane's current folder, so a tree node was thrown at another FS. Since
    /// the target FS is always determined, the read-only guard (#1328) can also be applied
    /// regardless of the focus.
    ///
    /// **The collection is the same single place as for transfers.** The rows of a cross-FS
    /// aggregated listing (`tag://{id}`, #1318) have local and cloud items living together, so the
    /// FS must be resolved per item — writing that separately here would scatter rules such as the
    /// exclusion of `..` and the fallback to the focused row over two places, and when one is fixed
    /// the other is left behind (the same pattern as #1753). A deletion has no destination, so the
    /// placement is always [`TransferPlacement::Flat`].
    fn handle_delete_selection(state: &mut WindowState, window: HWND, permanent: bool) {
        // Only the shell's `delete` verb can remove an item in the Recycle Bin (#1600). The
        // `WritableFileSystem` route (below) always returns with a warning because
        // `ShellFileSystem` has no `as_writable()`. **Both normal deletion and permanent deletion
        // come here** — there is no point in sending an item already in the Recycle Bin to the
        // Recycle Bin, and Explorer too shows only a single "Delete".
        if Self::is_recycle_bin_list_selection(state) {
            Self::delete_recycle_bin_selection(state, window);
            return;
        }
        // A pin is a **registration record**, not the folder it refers to (#1755). Deleting a row
        // of the `pinned://` listing or a pin node of the tree is deleting that record — the real
        // entity is not touched. **Both normal deletion and permanent deletion come here** (a
        // record has no "permanent" stage).
        if Self::unpin_selection_if_pin_record(state) {
            LayoutController::restore_focus(state);
            return;
        }
        // If the selection is empty, return silently. Put this **before the root check** — so that
        // "Drives and cloud service roots cannot be deleted" is not shown for an empty selection
        // (the same order as `handle_transfer_paths`).
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        // Directly under the "synced folder" section (a tree node, a row of the `sync://` listing)
        // is the root of the sync client itself. Deleting it deletes everything on the cloud side
        // too (#1508 / #2440). It is expected to be pressed by users accustomed to "Delete = remove
        // pin" in the Pinned section, and the same folder in the real hierarchy is as before (it
        // can be told apart because the judgment is structural).
        if Self::synced_root_selection(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-synced-root-not-deletable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        // A root itself cannot be deleted (#1759). Besides drives (`C:\`), the roots of cloud
        // services (the "Dropbox" node of the tree, etc.) and section headings are also covered.
        // **The same gatekeeper put into transfers (#1164) is placed on deletion too** — without
        // stopping here, a "path with no parent" would be passed to the FS as is and become a raw
        // API error.
        //
        // The reason it had not surfaced on the list side is that the current FS of a pseudo root
        // listing (`drives://`, etc.) is read-only and `writable_or_warn` stopped it, **not because
        // the target is a root** (= a coincidence). The rows of a cross-FS aggregated listing
        // (`tag://{id}`) look up the real FS per item, so that coincidence does not apply, and if
        // there is a key that points to a root it reaches the real FS's delete API.
        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-deletable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        let (sources, tag_keys) =
            match Self::selection_transfer_sources_with_tag_keys(state, TransferPlacement::Flat) {
                Ok(sources_and_keys) => sources_and_keys,
                Err(failure) => {
                    Self::notify_source_resolve_failure(state, window, &failure);
                    return;
                }
            };
        Self::delete_paths_inner(state, sources, tag_keys, window, permanent);
    }

    /// Whether the target of the deletion is **a selection in the Recycle Bin listing** (#1600).
    ///
    /// True only when the list has the focus and the current folder is a Recycle Bin context. The
    /// judgment rides on the single [`VirtualPath::is_recycle_bin`], so the Recycle Bin listing and
    /// search results based on the Recycle Bin (#1586) behave the same — what the rows of search
    /// results hold is a local physical path of `C:\$Recycle.Bin\…`, and **from the item side it
    /// cannot be told to be the Recycle Bin** (only the base can be looked at).
    ///
    /// False when the tree has the focus. The target then is the tree node (the Recycle Bin node
    /// itself), not an item inside the Recycle Bin. It falls to the normal route and is left to the
    /// runtime guard.
    pub(super) fn is_recycle_bin_list_selection(state: &WindowState) -> bool {
        state.ui.layout_state.last_focused_pane == FocusedPane::ListView
            && state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
                .get_current_path()
                .is_recycle_bin()
    }

    /// If the target of the deletion is "a record called a pin", removes it and returns true
    /// (#1755).
    ///
    /// When it returns true, **it is not allowed to proceed to deleting the real entity**. The
    /// number that could be removed is not looked at — when a pin that has already disappeared was
    /// selected (the list is stale), it must not fall through to deleting the real folder, so the
    /// branch is decided only by "is the target a record".
    ///
    /// It does not touch the referent, so it passes through neither the read-only guard, nor the
    /// confirmation dialog, nor the Undo history. Removal can be reversed at once, like `^` (the
    /// toggle), and Explorer's Quick access too shows no confirmation when removing a pin.
    fn unpin_selection_if_pin_record(state: &mut WindowState) -> bool {
        let Some(paths) = Self::pin_record_selection(state) else {
            return false;
        };
        Self::unpin_paths(state, &paths);
        true
    }

    /// Whether the tree has the focus and the selected node is a **pseudo node that cannot be
    /// renamed** (#2461).
    ///
    /// The judgment of a pseudo node (section heading, drive, cloud root, pinned, synced-folder
    /// item) is exactly [`TreeController::renamable_selected_tree_node`]. It is the single
    /// predicate shared by the refusal at the merge point of rename ([`Self::rename_target`]) and
    /// the graying of the menu and palette (`CommandContext::unrenamable_tree_target`), so the rule
    /// is not held in two places. It looks only at the structure and the shape of the path, so it
    /// does not look up the FS (a hot path that is passed every time the selection moves, #1266).
    /// It is also true when there is no selection, but then `has_target` is false and it is already
    /// grayed.
    pub(crate) fn unrenamable_tree_selection(state: &WindowState) -> bool {
        state.ui.layout_state.last_focused_pane == FocusedPane::TreeView
            && TreeController::renamable_selected_tree_node(state).is_none()
    }

    /// Whether the selection is the root of a "synced folder" itself (#1508 / #2440). Either of the
    /// following two.
    ///
    /// - The tree has the focus and the selected node is a row directly under the "synced folder"
    ///   section (the same structural judgment as `is_pinned_section_node`)
    /// - The list has the focus and the active pane's current folder is `sync://` (the rows are
    ///   roots of the sync client. Because it was put into `is_cross_fs_listing`, rename, move and
    ///   delete would reach them)
    ///
    /// A predicate shared by the entry points of delete, conditional delete, move and D&D. Deleting
    /// or moving affects even the cloud side.
    pub(crate) fn synced_root_selection(state: &WindowState) -> bool {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node())
                .is_some_and(|node| TreeController::is_synced_section_node(state, node)),
            FocusedPane::ListView => crate::presentation::utils::is_synced_root(
                state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
                    .get_current_path(),
            ),
        }
    }

    /// If the selection is "a record called a pin", returns its canonical URLs (#1755).
    ///
    /// There are two targets — the selection of the `pinned://` listing (multiple allowed) and the
    /// node directly under the tree's "Pinned" section. **The same folder that appears in the real
    /// hierarchy is out of scope**, and that is, as before, deletion of the real entity. The
    /// tree-side judgment shares the same predicate as the right-click "Remove Pin" (#1753).
    ///
    /// An empty `Vec` means "a record, but no target" (no selection), which differs in meaning from
    /// `None` (not a record).
    ///
    /// The list-side judgment is `is_pinned_root`, **not** [`is_cross_fs_listing`]. If a predicate
    /// that handles synthetic listings together were brought in here, on the day `tag://` (#1318)
    /// is added **deleting from a tag listing would silently turn into removing the tag** — the
    /// rows there are real file entities, so deleting the real entity is correct, and what is
    /// needed is the container for cross-FS deletion (#1757).
    ///
    /// [`is_cross_fs_listing`]: crate::application::navigator::is_cross_fs_listing
    pub(super) fn pin_record_selection(state: &WindowState) -> Option<Vec<String>> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::ListView => {
                let idx = state.ui.pane_manager.active_pane_index();
                let current = state.ui.pane_manager.panes[idx].get_current_path();
                if !crate::presentation::utils::is_pinned_root(current) {
                    return None;
                }
                // The derivation of the canonical URL rides on the same [`item_canonical_url`] as
                // the menu's label judgment (`focused_dir_canonical_url`) — the display (whether it
                // says "Remove Pin") and the behavior are decided from the same source.
                Some(
                    state.ui.pane_manager.panes[idx]
                        .get_selected_file_items()
                        .iter()
                        .filter_map(|item| {
                            crate::application::navigator::item_canonical_url(current, item)
                        })
                        .collect(),
                )
            }
            FocusedPane::TreeView => {
                let node = state
                    .ui
                    .tree_view_state
                    .view
                    .as_ref()
                    .and_then(|tv| tv.selected_node())?;
                if !TreeController::is_pinned_section_node(state, node) {
                    return None;
                }
                let vpath = state.ui.tree_view_state.item_map.get(&node)?;
                Some(vec![vpath.to_canonical_url()])
            }
        }
    }

    /// Permanently deletes the selected items in the Recycle Bin (#1600).
    ///
    /// **It does not show a confirmation dialog of its own.** The shell's `delete` verb shows a
    /// confirmation with the count (it is not suppressed even by setting `CMIC_MASK_FLAG_NO_UI`,
    /// measured), so stacking one would ask the same question twice. The same handling as
    /// [`Self::handle_empty_recycle_bin`].
    ///
    /// It runs synchronously for the same reason as [`Self::handle_restore_items`] — while the
    /// shell's confirmation is shown modally, the user does no other operation.
    ///
    /// Into the [Undo](Self::submit_delete) history it **pushes only a record** (it is a permanent
    /// deletion and cannot be reverted, #1765). It is pushed only when it has been confirmed that
    /// the real entity was deleted, and not when the shell's confirmation was canceled — even on a
    /// cancel `InvokeCommand` returns `Ok`, so it is decided by the results
    /// ([`DeleteOutcome::deleted_any`]) rather than the return value. If it is not pushed, the `Z`
    /// right after would undo the previous unrelated operation, and if pushed too much, `Z` would
    /// be blocked by an operation that did nothing.
    ///
    /// [`DeleteOutcome::deleted_any`]: crate::domain::file_system::DeleteOutcome::deleted_any
    fn delete_recycle_bin_selection(state: &mut WindowState, window: HWND) {
        let paths = Self::get_selected_paths(state);
        if paths.is_empty() {
            // The state where the cursor is only on `..` comes here (the same as
            // [`Self::handle_restore_items`]).
            LayoutController::restore_focus(state);
            return;
        }

        let active_idx = state.ui.pane_manager.active_pane_index();
        let active_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();

        if let Some(shell_fs) = active_fs.as_shell_actionable() {
            let (outcome, result) =
                shell_fs.delete_recycle_bin_items(&paths, Some(window.0 as isize));
            // **Record before the error notification.** The notification can become modal, so the
            // results are fixed first (even if some were not found and it is `Err`, what was
            // deleted goes into the history; the same reason as #1764).
            if outcome.deleted_any {
                UndoController::record_forward_opaque(state, file_op::DELETE_ITEMS);
            }
            if let Err(e) = result {
                let title = crate::fl!("error-title-with-op", opname = "delete-permanent");
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window, &title, &e,
                );
            }
        }

        // Cleanup of the synchronous run (a route with no completion notification). The same as
        // [`Self::handle_restore_items`].
        Self::refresh_ui_after_op(state, window, None);
    }

    /// Deletes with the FS to delete from **made explicit**.
    ///
    /// [`handle_delete_selection`](Self::handle_delete_selection) derives the target and the FS
    /// from "the current selection", but on a route where time passes between gathering the targets
    /// and deleting (the scan of duplicate file search #879 → the result dialog), the pane can move
    /// to another place (another FS) in the meantime. Unless it is deleted with the FS at the time
    /// of gathering, it would try to delete the same path on a different FS. This entry point is
    /// called only for sending to the Recycle Bin (`permanent = false`), and `Forget` is not built.
    /// If it is called for permanent deletion, the side that gathers the targets must gather the
    /// keys too (#2069).
    pub fn handle_delete_paths_with_fs(
        state: &mut WindowState,
        items: Vec<(PathBuf, String)>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        window: HWND,
        permanent: bool,
    ) {
        let (paths, names) = unzip_items(items);
        Self::delete_paths_inner(
            state,
            TransferSource::all_from(paths, names, &active_fs),
            TagSourceKeys::default(),
            window,
            permanent,
        );
    }

    /// The substance of deletion. `sources` carries, per item, **that item's own FS** (#1757; the
    /// caller decides the target and the FS as a pair).
    fn delete_paths_inner(
        state: &mut WindowState,
        sources: Vec<TransferSource>,
        tag_keys: TagSourceKeys,
        window: HWND,
        permanent: bool,
    ) {
        // Drop `..` (`ParentDir`). The `FileItem` of `..` has **its path as the parent folder
        // itself**, so letting it through would delete the current folder's parent. Targets via the
        // selection are dropped centrally by [`Pane::get_selected_file_items`] (#1274), but this
        // function is also called from the result dialog of duplicate file search (#879) — **a
        // source different from the selection**, so the central filter does not apply. A permanent
        // deletion (#862) does not even remain in the Recycle Bin and cannot be taken back, so the
        // guard is kept on the other-source route too. What reaches this layer is only
        // `TransferSource` (path, display name, source FS) and it carries no mark of the kind, so
        // the judgment is made by the name.
        let sources: Vec<TransferSource> = sources.into_iter().filter(|s| s.name != "..").collect();
        if sources.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // Nothing can be deleted in a read-only place (an archive, etc.) (#1328). Reject **before
        // the confirmation dialog** — if let through, the job would fail after the user answered
        // "Are you sure you want to delete".
        //
        // The judgment is by **the FS of each item**, and if even one is not writable the whole
        // selection is refused (the same rule as the move of #1644, #1757). We do not make it
        // "delete only the deletable items" — the set the user chose and what is actually deleted
        // would diverge.
        if !Self::sources_writable_or_warn(state, &sources) {
            return;
        }

        // On an FS that cannot guarantee permanent deletion, fall to normal deletion (#862).
        // Deleting on OneDrive / SharePoint / Box / Dropbox goes to the server-side trash and can
        // be restored, so treating it as a permanent deletion as is would make the UI lie with
        // "This cannot be undone", and would also needlessly discard the Undo context.
        //
        // **If even one FS that cannot guarantee it is mixed in, the whole selection falls to
        // normal deletion** (#1757). The confirmation the user answers is one, so the judgment also
        // falls to one — if split per item, only some could be restored (or the reverse) even
        // though the user answered "This cannot be undone".
        let permanent = permanent
            && sources.iter().all(|s| {
                s.fs.as_writable()
                    .is_some_and(|w| w.supports_permanent_delete())
            });

        // Items that cannot be sent to the Recycle Bin (abnormal names, #1706) are **removed** from
        // the targets of sending to the Recycle Bin.
        //
        // We do not drop the whole selection to permanent deletion — for a user who answered "Move
        // to the Recycle Bin?", doing an irreversible deletion as collateral differs from the
        // question they answered. What was removed is told by a toast together with the next move
        // (`Shift+Delete`). A permanent deletion does not pass through this route, so abnormal
        // names too can be deleted as they are.
        let sources = if permanent {
            sources
        } else {
            match Self::split_off_untrashable(window, sources) {
                Some(remaining) => remaining,
                None => {
                    LayoutController::restore_focus(state);
                    return;
                }
            }
        };

        let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();

        // Whether to show the confirmation is decided by the settings (#1484). **The default is to
        // show it for both normal and permanent deletion = the current behavior**, so this is a
        // toggle on the side that **reduces** confirmations (copy / move are the opposite,
        // increasing from the default off).
        //
        // The judgment is made after `permanent` has been dropped — if an FS that cannot guarantee
        // permanent deletion is mixed in, it has already fallen to normal deletion above, so it is
        // looked up by the kind of deletion actually performed. If looked up before dropping, the
        // permanent-deletion toggle would apply to an operation executed as a normal deletion.
        //
        // **Permanent deletion inside the Recycle Bin (#1600) and emptying the Recycle Bin (#1326)
        // do not pass through this route.** In both, the shell's `delete` verb /
        // `SHEmptyRecycleBin` shows a confirmation of its own and it cannot be suppressed even by
        // setting `CMIC_MASK_FLAG_NO_UI` (measured, #1765), so it cannot be turned off by the
        // settings either.
        let op = if permanent {
            ConfirmableOp::PermanentDelete
        } else {
            ConfirmableOp::Delete
        };
        // A permanent deletion cannot be undone, so a confirmation dialog with wording different
        // from normal deletion is shown (#862). The dialog is **posted and opened** (#1942) — this
        // is a context that holds `&mut WindowState`, and running the modal loop would overlap with
        // the borrow made by the re-entered `wnd_proc`. With the setting that needs no confirmation
        // (#1484) it is submitted as is, so a post is interposed only when actually asking.
        if state.confirmation_policy().before(op) {
            Self::post_modal(
                window,
                ModalDialogKind::DeleteConfirm {
                    sources,
                    names,
                    permanent,
                    tag_keys,
                    summary: None,
                },
            );
            return;
        }
        Self::submit_confirmed_delete(state, sources, tag_keys, window, permanent);
    }

    /// Shows the delete confirmation and, if approved, submits it (the delivery destination of
    /// [`ModalDialogKind::DeleteConfirm`], #1942).
    ///
    /// The borrow is in 3 segments (the same shape as `popup_host`). All gatekeepers are already
    /// done in [`Self::delete_paths_inner`], and what remains here is only "ask, and connect the
    /// answer to the execution".
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_delete_confirm(
        window: HWND,
        sources: Vec<TransferSource>,
        names: Vec<String>,
        permanent: bool,
        tag_keys: TagSourceKeys,
        summary: Option<String>,
    ) {
        // --- 1. Before opening ---
        let Some((h_font, dialog_service)) =
            (unsafe { popup_host::state_of(window) }).map(|state| {
                (
                    state.ui.theme_state.h_font.unwrap_or_default(),
                    state.services.dialog_service.clone(),
                )
            })
        else {
            return;
        };
        // --- 2. While modal: zero borrows ---
        let confirmed = dialog_service.show_delete_confirm_dialog(
            window,
            &names,
            h_font,
            permanent,
            summary.as_deref(),
        );
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if !confirmed {
            LayoutController::restore_focus(state);
            return;
        }
        Self::submit_confirmed_delete(state, sources, tag_keys, window, permanent);
    }

    /// Submits an approved delete (directly from [`Self::delete_paths_inner`] if the setting needs
    /// no confirmation).
    fn submit_confirmed_delete(
        state: &mut WindowState,
        sources: Vec<TransferSource>,
        tag_keys: TagSourceKeys,
        window: HWND,
        permanent: bool,
    ) {
        state.ui.current_op_label = Some(OpLabel::new(if permanent {
            crate::fl!("progress-operation-delete-permanent")
        } else {
            crate::fl!("progress-operation-delete")
        }));
        // Undo of Delete (#563). To finalize the Delete record at completion by matching it against
        // the capture result of the in-Recycle-Bin path, the original paths/names are registered as
        // the `ForwardDelete` context at submission. A permanent deletion (#862) cannot be
        // restored, so `submit_delete` does not register the context, but it is still queued into
        // the history as `Opaque` at completion (#1758).
        Self::submit_delete(state, sources, tag_keys, window, permanent, true);
        LayoutController::restore_focus(state);
    }

    /// Removes the items that cannot be sent to the Recycle Bin (#1706) from the targets and tells
    /// what was removed with a toast.
    ///
    /// The return value is the targets to send to the Recycle Bin. `None` if all were removed and
    /// nothing remains (the caller does not start the deletion). Call it **before the confirmation
    /// dialog** — if the targets shrink after the user answered "Are you sure you want to delete",
    /// what the user approved and the actual operation diverge.
    ///
    /// The judgment is made by **the FS of each item** (#1757). Whether an item can be sent to the
    /// Recycle Bin differs per FS implementation, so judging with one representative would wrongly
    /// remove / let through an item of another FS in a selection of a cross-FS aggregated listing.
    /// Items of an FS without write capability are not touched here (the earlier
    /// [`Self::sources_writable_or_warn`] has already rejected them).
    pub(super) fn split_off_untrashable(
        window: HWND,
        sources: Vec<TransferSource>,
    ) -> Option<Vec<TransferSource>> {
        let (trashable, untrashable): (Vec<_>, Vec<_>) = sources.into_iter().partition(|s| {
            s.fs.as_writable()
                .is_none_or(|w| w.can_move_to_trash(&s.path))
        });

        if !untrashable.is_empty() {
            let names =
                crate::domain::error::summarize_names(untrashable.into_iter().map(|s| s.name));
            let title = crate::fl!("error-title-with-op", opname = "delete");
            crate::presentation::error_notification::ErrorPresenter::post_notify(
                window,
                &title,
                &crate::domain::error::AppError::UntrashableName(names),
            );
        }

        (!trashable.is_empty()).then_some(trashable)
    }

    /// Decides, as a set, the rename targets, the FS, and the table of source keys for rename
    /// following (#1319) (#1545 / #2069 / #2114).
    ///
    /// When the active pane has a cross-FS aggregated listing (`pinned://` / `tag://{id}`) open and
    /// the focus is on the list, it delegates to [`Self::cross_fs_listing_rename_target`]. The
    /// focus condition is always included for the same reason as [`Self::extract_target`] — the
    /// cross-FS aggregated branch takes the targets with `pane_selection_entries` (fixed to the
    /// list), so without the condition it would make the list's cursor row the target when the tree
    /// has the focus.
    ///
    /// When the tree has the focus, a pseudo node (section heading, drive, cloud root, pinned)
    /// cannot be renamed (#1050). In particular, **a pinned item carries the path of a real
    /// folder**, so unless it is rejected here, [`TreeController::get_tree_selected_boundary_item`]
    /// would return the real path of the pin's referent, and the referent itself could be renamed
    /// via the dialog. The gatekeeper is placed not at the entry points
    /// ([`Self::handle_rename_path`] / [`Self::handle_batch_rename`]) but at this merge point —
    /// written per entry point, it would happen that `R` has it but batch rename does not (#2129).
    /// The judgment is shared with the edit in place of `F2` ([`Self::handle_inline_rename`]) as
    /// well, so no difference arises between entry points.
    ///
    /// Everything else follows the convention of [`Self::selection_operation_target`] (target and
    /// FS are a pair).
    fn rename_target(state: &mut WindowState) -> Result<RenameTarget, RenameRefusal> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::ListView => {
                let active_idx = state.ui.pane_manager.active_pane_index();
                let current = state.ui.pane_manager.panes[active_idx]
                    .get_current_path()
                    .clone();
                if crate::application::navigator::is_cross_fs_listing(&current) {
                    return Self::cross_fs_listing_rename_target(state);
                }
                if Self::is_shell_listing(&current) {
                    return Self::shell_listing_rename_target(state);
                }
            }
            FocusedPane::TreeView => {
                if Self::unrenamable_tree_selection(state) {
                    return Err(RenameRefusal::PseudoTreeNode);
                }
            }
        }

        let (items, fs) = Self::selection_operation_target(state)
            .ok_or(RenameRefusal::Unresolvable(SourceResolveFailure::TreeNode))?;
        // For an ordinary list or the tree, the row's value and the path handed to the rename job
        // are the same (no dropping to boundary form is needed, unlike a cross-FS aggregated
        // listing).
        let tag_keys = TagController::transfer_tag_keys(
            state,
            items
                .iter()
                .map(|(path, name)| (path.as_path(), name.as_str(), &fs, path.clone())),
        );
        let table = items
            .iter()
            .filter_map(|(path, _)| {
                tag_keys
                    .get(fs.as_ref(), path)
                    .map(|key| (path.clone(), key.clone()))
            })
            .collect();
        Ok((items, fs, table))
    }

    /// Decides the rename targets from a Shell listing (`shell:Desktop`, etc., excluding the
    /// Recycle Bin) (#2414).
    ///
    /// The pane's FS is `ShellFileSystem` (which has no `as_writable`), and passing it as is would
    /// get the rename refused. The row's `FileItem.path` is a real path, so it is resolved to the
    /// local FS by [`Self::shell_listing_sources`], the same as the transfer (#2408). The name is
    /// the **real name** (the end of the path) — the row's display name drops the extension and can
    /// also be an alias of `desktop.ini`, so it cannot be used for the initial value of the rename
    /// dialog or for collision judgment. All rows are on the same local FS, so the `Scattered`
    /// judgment found in [`Self::cross_fs_listing_rename_target`] is not needed.
    fn shell_listing_rename_target(state: &mut WindowState) -> Result<RenameTarget, RenameRefusal> {
        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            return Err(RenameRefusal::Empty);
        }
        let sources =
            Self::shell_listing_sources(state, &items).map_err(RenameRefusal::Unresolvable)?;
        if sources.iter().any(|s| s.path.file_name().is_none()) {
            return Err(RenameRefusal::RootRow);
        }
        let fs = state.services.file_system.clone();

        // The source keys of tags (#2069). `items` and `sources` are in the same order and count.
        let tag_keys = TagController::transfer_tag_keys(
            state,
            items
                .iter()
                .zip(&sources)
                .map(|((item_path, name, _, _), src)| {
                    (
                        item_path.as_path(),
                        name.as_str(),
                        &src.fs,
                        src.path.clone(),
                    )
                }),
        );
        let table = sources
            .iter()
            .filter_map(|src| {
                tag_keys
                    .get(src.fs.as_ref(), &src.path)
                    .map(|key| (src.path.clone(), key.clone()))
            })
            .collect();

        let items = sources.into_iter().map(|s| (s.path, s.name)).collect();
        Ok((items, fs, table))
    }

    /// If the current folder is a listing whose rows cannot be renamed (`pinned://` / `sync://`),
    /// returns its refusal reason.
    ///
    /// A `pinned://` row is a registration record (a pin) and the meaning of renaming the real
    /// entity is undefined; a `sync://` row is the root of a sync client itself and renaming it
    /// would affect even the cloud side (#2440). Batch ([`Self::cross_fs_listing_rename_target`])
    /// and a single row ([`Self::cross_fs_listing_row_fs`]) share the same rule.
    fn record_row_refusal(current: &VirtualPath) -> Option<RenameRefusal> {
        if crate::presentation::utils::is_pinned_root(current) {
            Some(RenameRefusal::PinnedRow)
        } else if crate::presentation::utils::is_synced_root(current) {
            Some(RenameRefusal::SyncedRow)
        } else {
            None
        }
    }

    /// Decides the rename targets from a cross-FS aggregated listing (`pinned://` / `sync://` /
    /// `tag://{id}`) (#2114).
    ///
    /// A `pinned://` row is a registration record (a pin) and the meaning of renaming the real
    /// entity is undefined — refused, as with the pinned node of the tree (#1050) (a `sync://` row
    /// likewise,
    /// #2440). For other rows, the real FS is looked up per row with
    /// [`Self::cross_fs_listing_sources`] (#1644), and it is refused unless all rows are on the
    /// same FS ([`is_same_filesystem`]) — `request_batch_rename` requires a single FS, and Undo is
    /// also "one batch = one operation" ([`Self::submit_batch_rename`]), so a selection spanning
    /// several FSs cannot be gathered into one rename.
    ///
    /// Restoring the row's path with `to_string_lossy` → [`VirtualPath::from_string`] is the same
    /// round trip as [`Self::cross_fs_listing_compress_target`] (#2106), and **it is lossless
    /// here** — the rows of this listing are built with `from_string` from UTF-8 strings that are
    /// the keys of `pinned_folders` (config) / `tags.toml`.
    fn cross_fs_listing_rename_target(
        state: &mut WindowState,
    ) -> Result<RenameTarget, RenameRefusal> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();
        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            return Err(RenameRefusal::Empty);
        }
        // Look at whether there is a target first — even if pressed in a `pinned://` with 0 pins,
        // "Pinned items cannot be renamed" is not shown when there is no target.
        if let Some(refusal) = Self::record_row_refusal(&current) {
            return Err(refusal);
        }
        let sources =
            Self::cross_fs_listing_sources(state, &items).map_err(RenameRefusal::Unresolvable)?;
        let first_fs = sources[0].fs.clone();
        if sources
            .iter()
            .any(|s| !is_same_filesystem(s.fs.as_ref(), first_fs.as_ref()))
        {
            return Err(RenameRefusal::Scattered);
        }

        // The source keys of tags (#2069) are built from the row's value **before dropping to
        // boundary form** (the same convention as `selection_sources_inner`). `items` and `sources`
        // are in the same order and count.
        let tag_keys = TagController::transfer_tag_keys(
            state,
            items
                .iter()
                .zip(&sources)
                .map(|((item_path, name, _, _), src)| {
                    (
                        item_path.as_path(),
                        name.as_str(),
                        &src.fs,
                        src.path.clone(),
                    )
                }),
        );
        let table = sources
            .iter()
            .filter_map(|src| {
                tag_keys
                    .get(src.fs.as_ref(), &src.path)
                    .map(|key| (src.path.clone(), key.clone()))
            })
            .collect();

        let items = sources.into_iter().map(|s| (s.path, s.name)).collect();
        Ok((items, first_fs, table))
    }

    /// Tells the user that the rename targets could not be decided (#2114).
    ///
    /// An unresolvable FS goes to the merge point ([`Self::notify_source_resolve_failure`], #2115);
    /// everything else (`Empty` / `PinnedRow` / `Scattered`) is a toast with the wording of
    /// [`RenameRefusal::toast_message`] (silent for `None`) — the same shape as
    /// [`Self::handle_compress_paths`] / [`Self::handle_extract_paths`].
    fn refuse_rename(state: &mut WindowState, window: HWND, refusal: RenameRefusal) {
        if let RenameRefusal::Unresolvable(failure) = refusal {
            Self::notify_source_resolve_failure(state, window, &failure);
            return;
        }
        match refusal.toast_message() {
            Some(message) => Self::warn_and_restore(state, message),
            None => LayoutController::restore_focus(state),
        }
    }

    /// Resolves one row of a cross-FS aggregated listing to its real FS (for the edit in place of
    /// `F2`,
    /// #2114).
    ///
    /// [`Self::cross_fs_listing_sources`] targets the **whole selection** of the list, but the edit
    /// in place looks at only the single focused row. Rows of `pinned://` / `sync://` are refused
    /// ([`Self::record_row_refusal`]), and for the others the row's FS is resolved with the
    /// navigator of the pane `pane_index` ([`Self::resolve_fs_in_pane`]) — the notifying pane of
    /// `ILVN_RENAME_COMMIT` ([`Self::commit_inline_rename`]) is not necessarily the active pane, so
    /// [`Self::resolve_node_fs`], fixed to the active pane, cannot be used.
    fn cross_fs_listing_row_fs(
        state: &mut WindowState,
        pane_index: usize,
        name: &str,
        row_path: &Path,
    ) -> Result<(PathBuf, std::sync::Arc<dyn crate::domain::FileSystem>), RenameRefusal> {
        let current = state.ui.pane_manager.panes[pane_index]
            .get_current_path()
            .clone();
        if let Some(refusal) = Self::record_row_refusal(&current) {
            return Err(refusal);
        }
        let vpath = VirtualPath::from_string(&row_path.to_string_lossy());
        let fs = Self::resolve_fs_in_pane(state, pane_index, &vpath).ok_or_else(|| {
            RenameRefusal::Unresolvable(SourceResolveFailure::CrossListingRows {
                count: 1,
                first_name: name.to_string(),
            })
        })?;
        Ok((vpath.fs_boundary_path(), fs))
    }

    /// Validates one row of a Shell listing as a real path that can be renamed (for the edit in
    /// place,
    /// #2414).
    ///
    /// Passes one element to [`Self::shell_listing_sources`], and refuses a `::{GUID}` row or a row
    /// in the Recycle Bin's internal representation with [`RenameRefusal::Unresolvable`], and a
    /// root row such as a drive with [`RenameRefusal::RootRow`] (the same rule as
    /// [`Self::shell_listing_rename_target`]). What is returned is the row's real path. The FS is
    /// the local FS (`state.services.file_system`), which the caller attaches.
    fn shell_listing_row(
        state: &WindowState,
        item: &crate::domain::FileItem,
    ) -> Result<PathBuf, RenameRefusal> {
        let entry: SelectionEntry = (
            item.path.clone(),
            item.name.clone(),
            None,
            item.file_type == crate::domain::FileType::Directory,
        );
        let mut sources = Self::shell_listing_sources(state, std::slice::from_ref(&entry))
            .map_err(RenameRefusal::Unresolvable)?;
        let path = sources.remove(0).path;
        if path.file_name().is_none() {
            return Err(RenameRefusal::RootRow);
        }
        Ok(path)
    }

    /// Entry point of the inline rename (#899, `F2`). Starts editing in place on the target of the
    /// focused pane.
    ///
    /// It can start for "a List / Grid in the content pane with a single selection (or the focused
    /// row when nothing is checked)" or "a real directory node of the tree (#1050)". A multiple
    /// selection goes to the batch rename, and a missing view falls back to the conventional dialog
    /// by deferring to [`Self::handle_rename_path`]. The commit comes back through
    /// `ILVN_RENAME_COMMIT` to [`Self::commit_inline_rename`] /
    /// [`Self::commit_inline_rename_tree`].
    ///
    /// **`..` (the parent directory) and the tree's pseudo nodes are made a no-op.** `..` points at
    /// the parent of the current directory itself, and a pseudo node (section heading, drive, cloud
    /// root, pin) has no real entity that could be renamed. Dropping either into the dialog is
    /// pointless (a pin could even rename the real folder it refers to), so there is no fallback
    /// either.
    ///
    /// **A cross-FS aggregated listing (`pinned://` / `tag://{id}`) resolves the real FS per
    /// focused row** (#2114). Checking writability against the pane's current FS would always look
    /// at the always-read-only section pseudo file system and refuse.
    ///
    /// **A shell listing (`shell:Desktop` etc.) renames the row's real path on the local FS**
    /// (#2414). The pane's `ShellFileSystem` has no write capability and the row's display name
    /// drops the extension, so the initial text is the real name (the end of the path).
    pub fn handle_inline_rename(state: &mut WindowState, window: HWND) {
        // When the tree has focus, the target is **the tree's selected folder** (the same rule as
        // [`Self::get_selected_items`]). The listing always keeps a focused row, so without this
        // split, "pressing F2 to rename a folder in the tree starts editing an unrelated listing
        // item in place".
        if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            // A pseudo node is not a rename target, so do nothing. The dialog route (`R`) rejects
            // it by the same rule, so the "renamable target" is the same whichever entry is used.
            let Some(node) = TreeController::renamable_selected_tree_node(state) else {
                return;
            };
            let started = state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .is_some_and(|tv| tv.begin_inline_rename_node(node));
            if !started {
                // Go to the dialog only when it is a target but editing in place cannot start (for
                // example because the node is collapsed).
                Self::handle_rename_path(state, window);
            }
            return;
        }
        // In a cross-FS aggregated listing (`pinned://` / `tag://{id}`) the real FS differs per
        // row (#2114). Calling `writable_or_warn` on the pane's current FS (the read-only section
        // pseudo file system) would always refuse.
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();
        if crate::application::navigator::is_cross_fs_listing(&current) {
            // With a multiple selection, follow the batch rename's decision (the inline rename is
            // a single-item UI).
            if Self::get_selected_items(state).len() > 1 {
                Self::handle_rename_path(state, window);
                return;
            }
            let focused = state
                .ui
                .pane_manager
                .panes
                .get(active_idx)
                .and_then(|pane| pane.active_tab().list_view.as_ref())
                .and_then(|lv| {
                    lv.get_focused_item_index()
                        .filter(|&i| i >= 0)
                        .and_then(|i| lv.item_at(i as usize).map(|item| (i as usize, item)))
                });
            let Some((index, item)) = focused else {
                // When no row can be found (no view, no focused row), fall to the dialog as the
                // normal route does — the gatekeeper is `rename_target` on the
                // `handle_rename_path` side.
                Self::handle_rename_path(state, window);
                return;
            };
            match Self::cross_fs_listing_row_fs(state, active_idx, &item.name, &item.path) {
                Err(refusal) => Self::refuse_rename(state, window, refusal),
                Ok((_, fs)) => {
                    if !Self::writable_or_warn(state, &fs) {
                        return;
                    }
                    let started = state
                        .ui
                        .pane_manager
                        .panes
                        .get(active_idx)
                        .and_then(|pane| pane.active_tab().list_view.as_ref())
                        .is_some_and(|lv| {
                            Self::start_inline_rename_at(lv.as_ref(), index, false)
                                == InlineRenameStart::Started
                        });
                    if !started {
                        Self::handle_rename_path(state, window);
                    }
                }
            }
            return;
        }
        // The rows of a shell listing (`shell:Desktop` etc., except the Recycle Bin) are real
        // paths, while the pane's FS is `ShellFileSystem` (#2414). `writable_or_warn(active_fs)`
        // always refuses, so split here beforehand, verify the row as a real path on the local
        // FS, and start editing from the real name.
        if Self::is_shell_listing(&current) {
            if Self::get_selected_items(state).len() > 1 {
                Self::handle_rename_path(state, window);
                return;
            }
            let focused = state
                .ui
                .pane_manager
                .panes
                .get(active_idx)
                .and_then(|pane| pane.active_tab().list_view.as_ref())
                .and_then(|lv| {
                    lv.get_focused_item_index()
                        .filter(|&i| i >= 0)
                        .and_then(|i| lv.item_at(i as usize).map(|item| (i as usize, item)))
                });
            let Some((index, item)) = focused else {
                Self::handle_rename_path(state, window);
                return;
            };
            if let Err(refusal) = Self::shell_listing_row(state, &item) {
                Self::refuse_rename(state, window, refusal);
                return;
            }
            let outcome = state
                .ui
                .pane_manager
                .panes
                .get(active_idx)
                .and_then(|pane| pane.active_tab().list_view.as_ref())
                .map_or(InlineRenameStart::Fallback, |lv| {
                    Self::start_inline_rename_at(lv.as_ref(), index, true)
                });
            if outcome == InlineRenameStart::Fallback {
                Self::handle_rename_path(state, window);
            }
            return;
        }
        // A read-only location (an archive etc.) cannot be renamed (#1328). Reject **before
        // starting** the in-place edit — once started, the failure comes back only after the name
        // is retyped and Enter is pressed. The tree-side target depends on the node's FS and
        // cannot be resolved from here, so the merge point at commit time
        // ([`Self::submit_single_rename`]) takes care of it.
        let active_fs =
            state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()].get_current_fs();
        if !Self::writable_or_warn(state, &active_fs) {
            return;
        }
        // With a multiple selection, follow the batch rename's decision (the inline rename is a
        // single-item UI).
        if Self::get_selected_items(state).len() > 1 {
            Self::handle_rename_path(state, window);
            return;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        let outcome = match state
            .ui
            .pane_manager
            .panes
            .get(active_idx)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
        {
            Some(lv) => match lv.get_focused_item_index().filter(|&i| i >= 0) {
                Some(index) => Self::start_inline_rename_at(lv.as_ref(), index as usize, false),
                None => InlineRenameStart::Fallback,
            },
            None => InlineRenameStart::Fallback,
        };
        if outcome == InlineRenameStart::Fallback {
            // Cases where editing in place is impossible, such as tree focus or a missing view.
            Self::handle_rename_path(state, window);
        }
    }

    /// Decides whether editing in place can start on the focused row `index`, and starts it if so.
    ///
    /// When `rows_named_by_path` is true, the EDIT's initial text is **the end of the path (the
    /// real name)** instead of the row's display name (#2414). The `name` of a shell listing row
    /// drops the extension and is also an alias of `desktop.ini`, so editing it as is would rename
    /// to an extensionless name at commit.
    fn start_inline_rename_at(
        lv: &dyn crate::presentation::components::specs::ListViewOperation,
        index: usize,
        rows_named_by_path: bool,
    ) -> InlineRenameStart {
        // The `FileItem` of `..` has **the parent directory itself as its path** (synthesized in
        // `local_filesystem/query.rs`), so letting it through would rename the parent folder. Drop
        // it at the entry, as the batch rename (#935) does.
        if lv
            .item_at(index)
            .is_some_and(|item| item.file_type == crate::domain::FileType::ParentDir)
        {
            return InlineRenameStart::Ignored;
        }
        let initial = if rows_named_by_path {
            // A row without a path end (a drive `C:\` under "This PC") is not renamed
            // (`RenameRefusal::RootRow`). If editing started, the view would not learn that this is
            // "a listing edited by real name" (`initial` is `None`), and a `Tab` continuation from
            // there would open with the display name (PR#2425 review P2). This row is not opened
            // through the deferred route (`try_begin_pending_inline_rename`) either.
            let Some(name) = lv.item_at(index).and_then(|item| {
                item.path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            }) else {
                return InlineRenameStart::Ignored;
            };
            Some(name)
        } else {
            None
        };
        if lv.begin_inline_rename(index, initial.as_deref()) {
            InlineRenameStart::Started
        } else {
            InlineRenameStart::Fallback
        }
    }

    /// Commit of the inline rename (#899). Submits a rename job with the new name received from the
    /// view.
    ///
    /// It merges into the same [`Self::submit_single_rename`] as the dialog route
    /// ([`Self::handle_rename_path`]), so the handling of Undo (the #541 family) is the same.
    ///
    /// The target path and FS are taken from the **notifying pane** (`pane_index`). On the route
    /// that commits on focus loss, the user may already have chosen another pane, and using the
    /// active pane's FS would throw the rename at a different FS.
    ///
    /// The return value is **whether a rename job was actually submitted**. A no-op (pane gone, row
    /// not found, empty or unchanged name) causes no re-enumeration, so this lets the caller call
    /// off the follow-up that relies on it — the `Tab` continuation (#1453). If it is left queued
    /// after a no-op, an unrelated later re-enumeration would suddenly start editing in place.
    ///
    /// If the notifying pane's current location is a cross-FS aggregated listing (`pinned://` /
    /// `tag://{id}`), the row's real FS is resolved with [`Self::cross_fs_listing_row_fs`] before
    /// submitting (#2114) — throwing it at the pane's current FS (the read-only section pseudo file
    /// system) would fail silently at commit. If it cannot be resolved, [`Self::refuse_rename`]
    /// guides the user.
    pub fn commit_inline_rename(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        index: usize,
        new_name: String,
    ) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let current = pane.get_current_path().clone();
        let current_fs = pane.get_current_fs();
        let Some(item) = pane
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.item_at(index))
        else {
            return false;
        };
        // To prepare for the listing being replaced between the start of editing and the commit,
        // the row at commit time is the truth. A listing diff (`apply_diff`) folds the inline
        // edit, so what reaches here is still the same row.
        let old_key =
            crate::application::navigator::identity_key_of(&current, &item.name, &item.path);
        let (path, fs) = if crate::application::navigator::is_cross_fs_listing(&current) {
            let (path, fs) =
                match Self::cross_fs_listing_row_fs(state, pane_index, &item.name, &item.path) {
                    Ok(resolved) => resolved,
                    Err(refusal) => {
                        Self::refuse_rename(state, window, refusal);
                        return false;
                    }
                };
            // The FS differs per row in a cross-FS aggregated listing, so the writability seen at
            // the `F2` entry is no guarantee for **this row** — the `Tab` / `Shift+Tab`
            // continuation (#1453) starts editing a neighboring row without passing the
            // gatekeeper. In an ordinary listing all rows share the same FS, so the gatekeeper at
            // the entry suffices.
            if !Self::writable_or_warn(state, &fs) {
                return false;
            }
            (path, fs)
        } else if Self::is_shell_listing(&current) {
            // A shell listing row is renamed by its real path, on the local FS, with the **real
            // name** (#2414). The Tab continuation (#1453) does not pass the gatekeeper at the
            // entry, so the row is verified at commit time as well. The key is the same as in
            // `shell_listing_rename_target`: `identity_key_of(current, the row's name, the row's
            // path)`.
            let path = match Self::shell_listing_row(state, &item) {
                Ok(path) => path,
                Err(refusal) => {
                    Self::refuse_rename(state, window, refusal);
                    return false;
                }
            };
            let real_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| item.name.clone());
            return Self::submit_single_rename(
                state,
                window,
                pane_index,
                path,
                real_name,
                new_name,
                state.services.file_system.clone(),
                old_key,
            );
        } else {
            (item.path.clone(), current_fs)
        };
        Self::submit_single_rename(
            state, window, pane_index, path, item.name, new_name, fs, old_key,
        )
    }

    /// Commit of the tree's inline rename (#1050). Resolves the path, display name and FS from the
    /// node handle, and merges into the same [`Self::submit_single_rename`] as the dialog route
    /// (Undo is the same too).
    ///
    /// The target is received as **a node handle, not a display index**. If a diff update or lazy
    /// loading runs during editing, the display order moves, but the handle is invariant across
    /// expand/collapse, so a different node is never renamed.
    pub fn commit_inline_rename_tree(
        state: &mut WindowState,
        window: HWND,
        node: usize,
        new_name: String,
    ) {
        let Some(vpath) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
            return;
        };
        let Some(current_name) = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .and_then(|tv| tv.node_text(node))
        else {
            return;
        };
        // Resolve the FS from **the node's path**. The tree can point at a different location
        // from the active pane (for example renaming a cloud node while a local folder is open),
        // so using the pane's FS would throw the rename at a different FS.
        let active_idx = state.ui.pane_manager.active_pane_index();
        let Some(fs) = Self::resolve_node_fs(state, &vpath) else {
            return;
        };
        // A read-only node (a folder inside an archive etc.) cannot be renamed (#1328).
        if !Self::writable_or_warn(state, &fs) {
            return;
        }
        // The target of cursor following (#1049) is the active pane. If the folder renamed in the
        // tree is also visible in the listing, the cursor moves to that row; if not, the
        // listing's original cursor position is kept.
        // What is passed to the FS is the boundary form (#963). `to_path_buf()` returns the
        // canonical URL for a connection file system, so passing it as is would send
        // `sftp://user@host/upload/x` as a server path (the same shape as #870).
        // The target is the node itself. It is not a listing row, so the key is derived directly
        // from the location (#1319).
        let old_key = crate::application::navigator::location_identity_key(&vpath);
        Self::submit_single_rename(
            state,
            window,
            active_idx,
            vpath.fs_boundary_path(),
            current_name,
            new_name,
            fs,
            old_key,
        );
    }

    /// Renames the selected items (`R` / `IDM_FILE_RENAME`, the catch-all for when `F2` could not
    /// edit in place).
    ///
    /// The dialog is posted and opened (#1942). **The target and FS are fixed at the moment of the
    /// key press and carried along** — enumeration and watching are still delivered while the
    /// dialog is open, so re-reading the selection after it closes could rename something else
    /// (the convention of [`ModalDialogKind`]).
    pub fn handle_rename_path(state: &mut WindowState, window: HWND) {
        // The target, the FS and the source key for tag following are decided as a set
        // (#1545 / #2069 / #2114). When the tree has focus the target is the tree's node, so the
        // FS is also resolved from that node — renaming with the active pane's current FS would
        // throw the rename at a different FS. A cross-FS aggregated listing (`pinned://` /
        // `tag://{id}`) further resolves the real FS per row ([`Self::rename_target`]).
        // The gatekeeper that rejects the tree's pseudo nodes (pins etc., #1050) is also in
        // `rename_target` (#2129).
        let (items, fs, mut tag_keys) = match Self::rename_target(state) {
            Ok(target) => target,
            Err(refusal) => {
                Self::refuse_rename(state, window, refusal);
                return;
            }
        };
        // A multiple selection branches to the batch rename dialog (#935). A single selection is
        // a single rename in a dialog. The `F2` inline rename (#899) enters through
        // `handle_inline_rename` and falls here only when editing in place is impossible.
        if items.len() > 1 {
            Self::post_batch_rename(state, items, fs, tag_keys, window);
            return;
        }
        if items.len() != 1 {
            LayoutController::restore_focus(state);
            return;
        }
        let (path, current_name) = items.into_iter().next().unwrap();

        // A read-only location cannot be renamed (#1328). Reject **before the dialog**.
        if !Self::writable_or_warn(state, &fs) {
            return;
        }
        let old_key = tag_keys.remove(&path);
        Self::post_modal(
            window,
            ModalDialogKind::RenameItem {
                path,
                current_name,
                fs,
                old_key,
            },
        );
    }

    /// Opens the single-rename dialog (the delivery target of [`ModalDialogKind::RenameItem`],
    /// #1942).
    ///
    /// The borrow has 3 segments (the same shape as `popup_host`). The gatekeeper was already
    /// passed in [`Self::handle_rename_path`]; here it only asks and submits.
    ///
    /// `old_key` is the source key for rename following (#1319). **It carries along as is what was
    /// fixed at post time ([`Self::handle_rename_path`])** — re-deriving `identity_key_of` here
    /// would mix up the key for a target such as a row of a cross-FS aggregated listing, where
    /// "the row's value" and "the path passed to the FS" are different things (aligned here for
    /// the same reason as #2069, #2114).
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_rename_dialog(
        window: HWND,
        path: PathBuf,
        current_name: String,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        old_key: Option<String>,
    ) {
        // --- 1. Before opening ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        // --- 2. While modal: zero borrows ---
        let new_name = ctx
            .dialog_service
            .show_rename_dialog(
                window,
                &current_name,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_rename_dialog failed: {}", e);
                None
            });
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(new_name) = new_name {
            let active_idx = state.ui.pane_manager.active_pane_index();
            Self::submit_single_rename(
                state,
                window,
                active_idx,
                path,
                current_name,
                new_name,
                fs,
                old_key,
            );
        }
        LayoutController::restore_focus(state);
    }

    /// Submits a rename job for a single item and registers it in the Undo history (the #541
    /// family). The common merge point of the dialog route ([`Self::handle_rename_path`]) and the
    /// inline route (#899).
    ///
    /// `fs` is the file system of the rename destination. The caller passes the FS of "the pane
    /// that holds the item" (not necessarily the active pane; see
    /// [`Self::commit_inline_rename`]). `pane_index` is the same pane. At the completion refresh
    /// after the rename, that pane's cursor follows the new name (#1049). If the name is empty or
    /// unchanged after trimming leading and trailing whitespace, nothing is done.
    ///
    /// `old_key` is the **tag identity key** of the rename target (#1319). The caller derives it
    /// from "the material that actually identified the item" — `identity_key_of` for a listing
    /// row, `location_identity_key` for a tree node. Re-deriving it here from `pane_index` would
    /// give the key of a different item on the tree route (whose target is not the active pane's
    /// listing).
    #[allow(clippy::too_many_arguments)]
    fn submit_single_rename(
        state: &mut WindowState,
        window: HWND,
        pane_index: usize,
        path: PathBuf,
        current_name: String,
        new_name: String,
        fs: std::sync::Arc<dyn crate::domain::file_system::FileSystem>,
        old_key: Option<String>,
    ) -> bool {
        let new_name_trimmed = new_name.trim();
        if new_name_trimmed.is_empty() || new_name_trimmed == current_name {
            return false;
        }
        let new_name = new_name_trimmed.to_string();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-rename"))
                .with_target(summarize_targets(std::slice::from_ref(&current_name), None)),
        );
        // #1049: At the re-enumeration after completion, put the cursor on the **name after the
        // rename**. A rename also changes the sort order, so restoring by index would point at a
        // different file. Only this submission point knows the new name (the listing at completion
        // still shows the old name), so carry it over to the target pane's tab.
        if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            pane.active_tab_mut().select_after_op = Some(new_name.clone());
        }
        // The destination of the reverse operation (the path after the rename). A hierarchical-path
        // FS uses new_name under the parent; any other (an FS that keeps the id, like GD) keeps the
        // original path. Undo renames new_path back to old_name.
        let new_path = match path.parent() {
            Some(parent) => parent.join(&new_name),
            None => path.clone(),
        };
        // `old_name` is the caller's name (the listing's `item.name` / the tree's `node_text`).
        // Both are real enumerated names, and the display-only replacement takes effect only just
        // before drawing (#1987). In a tag aggregated listing it holds the real entity's spelling
        // (`cFileName`) rather than the row's path (the assignment key), so it is more correct than
        // `path.file_name()`. The only mismatch is a name that cannot be represented as a `String`
        // (a lone surrogate collapses to U+FFFD, #1563), and `is_undoable` makes that record
        // non-undoable (#2376).
        let record = OperationRecord::Rename {
            fs: fs.clone(),
            old_path: path.clone(),
            old_name: current_name,
            new_path,
            new_name: new_name.clone(),
        };
        // Do not give a plan to a user who does not use tags (aligned with the entry on the
        // transfer and deletion side).
        let follow = old_key
            .filter(|_| state.ui.tags.store().is_some_and(|s| !s.is_empty()))
            .map(
                |key| crate::application::tag_follow::TagFollowPlan::Rename {
                    key,
                    new_name: new_name.clone(),
                },
            );
        let job_id =
            Self::with_job_manager_history(state, Some(JobHistoryContext::Forward(record)), |jm| {
                jm.request_rename(
                    path,
                    new_name,
                    crate::domain::file_system::RenameIntent::NewName,
                    fs,
                    Some(window.into()),
                )
            });
        if let (Some(id), Some(plan)) = (job_id, follow) {
            UndoController::register_tag_follow(state, id, plan);
        }
        true
    }

    /// Entry point of the batch rename (#935, parent #43). Opens the dialog for the current
    /// selection.
    ///
    /// Separate from [`Self::handle_rename_path`] (`F2` / `R`), which branches between single and
    /// batch by the number of selected items, this is the explicit route for opening the batch
    /// dialog from the menu or the command palette (`IDM_BATCH_RENAME`) even with a single item
    /// selected.
    pub fn handle_batch_rename(state: &mut WindowState, window: HWND) {
        // The target, the FS and the source key for tag following are decided as a set
        // (#1545 / #2069 / #2114). With tree focus the target is the tree's node, and a cross-FS
        // aggregated listing resolves the real FS per row ([`Self::rename_target`]).
        // The gatekeeper that rejects the tree's pseudo nodes (pins etc.) is also in
        // `rename_target` — this entry alone had no gatekeeper, so the menu bar or `[keybindings]`
        // could rename a pin's referent (#2129).
        let (items, fs, tag_keys) = match Self::rename_target(state) {
            Ok(target) => target,
            Err(refusal) => {
                Self::refuse_rename(state, window, refusal);
                return;
            }
        };
        Self::post_batch_rename(state, items, fs, tag_keys, window);
    }

    /// The gatekeeper of the batch rename dialog. If it passes, posts the request (#1942).
    ///
    /// The dialog cannot execute while there is a conflict, so the returned plan contains only
    /// executable items. Undo treats **1 batch = 1 operation**: it registers the list of reverse
    /// operations for the executed targets ([`BatchRenameUndo`] of #934) with the
    /// `ForwardBatchRename` context, and at completion pushes onto `undo_stack` only what was
    /// actually renamed ([`Self::finish_batch_rename`]).
    ///
    /// `active_fs` is **the FS of the target itself**. The caller decides it as a set with the
    /// target and passes it (#1545). `tag_keys` is the source-key table for rename following
    /// (#1319) — fixed at post time and carried along (#2069 / #2114).
    fn post_batch_rename(
        state: &mut WindowState,
        items: Vec<(PathBuf, String)>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        tag_keys: std::collections::HashMap<PathBuf, String>,
        window: HWND,
    ) {
        // Remove the parent directory (`..`) from the targets. The `FileItem` of `..` has **the
        // parent directory itself as its path** (synthesized in `local_filesystem/query.rs`), so
        // letting it through would rename the current directory's parent folder. Targets that come
        // through the selection are dropped centrally by [`Pane::get_selected_file_items`] (#1274).
        // This UI's target is "the selected files in the current folder", which stays invariant
        // even if routes that build `items` and call directly are added, so the guard on the entry
        // side is kept as well.
        let items: Vec<(PathBuf, String)> =
            items.into_iter().filter(|(_, name)| name != "..").collect();
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        // A read-only location cannot be renamed (#1328). Reject before opening the dialog.
        if !Self::writable_or_warn(state, &active_fs) {
            return;
        }
        Self::post_modal(
            window,
            ModalDialogKind::BatchRename {
                items,
                active_fs,
                tag_keys,
            },
        );
    }

    /// Opens the batch rename dialog and submits a job if execution is chosen (the delivery target
    /// of [`ModalDialogKind::BatchRename`], #1942).
    ///
    /// The borrow has 3 segments (the same shape as `popup_host`).
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_batch_rename_dialog(
        window: HWND,
        items: Vec<(PathBuf, String)>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        tag_keys: std::collections::HashMap<PathBuf, String>,
    ) {
        // --- 1. Before opening ---
        // Named presets (#1452). The settings are re-read every time — keeping a copy in
        // `WindowState` would leave the first time right after the settings change on the old
        // value (the same convention as the compress format, #866).
        // The reader of the metadata tokens (#2573). The state cannot be borrowed while modal, so
        // a shared handle is passed to the dialog's own worker.
        let Some((ctx, presets, metadata_resolver)) = (unsafe { popup_host::state_of(window) })
            .map(|state| {
                let presets = state
                    .services
                    .config_repository
                    .as_ref()
                    .map(|repo| repo.load().batch_rename_presets.unwrap_or_default())
                    .unwrap_or_default();
                (
                    OperationContext::from_state(state),
                    presets,
                    state.services.metadata_resolver.clone(),
                )
            })
        else {
            return;
        };

        // --- 2. While modal: zero borrows ---
        let outcome = ctx.dialog_service.show_batch_rename_dialog(
            window,
            items,
            active_fs.clone(),
            presets,
            ctx.font,
            Some(metadata_resolver),
        );

        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        // Saving a preset takes effect independently of executing the rename — saving and then
        // giving up on the rename itself is an ordinary flow, and the registration vanishing there
        // would make the save pointless. So write it back before looking at `plan`.
        if let Some(presets) = outcome.presets
            && let Some(repo) = state.services.config_repository.as_ref()
        {
            let mut config = repo.load();
            config.batch_rename_presets = Some(presets);
            if let Err(e) = repo.save(&config) {
                log::warn!("failed to save the batch rename presets: {e}");
            }
        }

        let Some(plan) = outcome.plan else {
            LayoutController::restore_focus(state);
            return;
        };
        // Do not start a job for a plan with nothing to execute (`request_batch_rename` also
        // returns `None` under the same condition, but reject here first so no Undo record is
        // created).
        if !plan.has_applicable() {
            LayoutController::restore_focus(state);
            return;
        }

        let undo = BatchRenameUndo {
            entries: plan
                .applicable()
                .map(|e| RenamedEntry {
                    old_path: e.old_path.clone(),
                    old_name: e.old_name.clone(),
                    new_path: e.new_path.clone(),
                    new_name: e.new_name.clone(),
                })
                .collect(),
        };
        // The source keys for tag following (#1319) are what was fixed at the moment of the key
        // press and carried along (#2069 / #2114). At completion they are narrowed by the results
        // (the pairs actually renamed), so everything from post time is fine here.
        let follow = state
            .ui
            .tags
            .store()
            .is_some_and(|s| !s.is_empty())
            .then(
                || crate::application::tag_follow::TagFollowPlan::BatchRename { sources: tag_keys },
            )
            .filter(|p| !p.is_empty());
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("progress-operation-batch-rename")));
        Self::submit_batch_rename(state, plan, undo, active_fs, follow, window);
        LayoutController::restore_focus(state);
    }

    /// Submits a batch rename and registers the `ForwardBatchRename` context with the Undo
    /// foundation (#935).
    ///
    /// `undo` is the list of "what it would be if everything succeeded". It is matched against the
    /// results of the completion notification (`TransferUndoInfo`) and only the successes are
    /// recorded, so even after a mid-way cancel or a partial failure the half-renamed state can be
    /// reverted as is with `Z` (Undo) (recording only on full success would leave a hole in the
    /// history, and the next Undo would undo the operation before it).
    pub(super) fn submit_batch_rename(
        state: &mut WindowState,
        plan: crate::application::batch_rename::RenamePlan,
        undo: BatchRenameUndo,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        follow: Option<crate::application::tag_follow::TagFollowPlan>,
        window: HWND,
    ) {
        if let Some(label) = state.ui.current_op_label.as_mut() {
            let names: Vec<String> = undo.entries.iter().map(|e| e.old_name.clone()).collect();
            label.target = Some(summarize_targets(&names, None));
        }
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingBatchRename {
                fs: active_fs.clone(),
                undo,
            };
        let job_id = Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardBatchRename(pending)),
            |jm| {
                jm.request_batch_rename(
                    plan,
                    crate::domain::file_system::RenameIntent::NewName,
                    active_fs,
                    Some(window.into()),
                )
            },
        );
        if let (Some(id), Some(plan)) = (job_id, follow) {
            UndoController::register_tag_follow(state, id, plan);
        }
    }

    /// Resolves the transfer targets as "`(boundary path, display name, source FS)` per item"
    /// (#657 review / #1644).
    ///
    /// When the tree has focus, the source is the tree's node, so the FS is also resolved from
    /// **the node's path** (#1545). Returning the active pane's current FS would throw the
    /// transfer at a different FS in a combination where the pane and the tree point at different
    /// locations.
    ///
    /// An ordinary listing hands the pane's current FS to every item as before. **Only a cross-FS
    /// aggregated listing (`pinned://`, and `tag://` in the future)** needs per-item resolution
    /// (`is_cross_fs_listing`) — a search result is a synthetic listing, but it has a single base
    /// FS, so it is **not included here** (including it would swap in a different FS derived from
    /// the item path in a Recycle Bin-based search #1586 or an archive-based search). The items
    /// point at real entities in separate locations, and using the pane's current FS (the
    /// read-only section pseudo file system) as the source makes `get_item` / recursive
    /// enumeration always fail. Previously only local pins (all items absolute paths) were
    /// re-attached to the shared local FS, and a single cloud pin mixed in made the whole
    /// selection non-transferable.
    ///
    /// Resolution in a synthetic listing is closed into the single route `VirtualPath::from_string`
    /// → [`Navigator::resolve_fs`] → [`VirtualPath::fs_boundary_path`]. The item's path is **that
    /// item's own complete location** (an absolute path for a local pin, a round-trippable
    /// canonical URL for a cloud pin), so this always decides the FS and the path form as a pair
    /// (#1545 / #963).
    ///
    /// # Return value
    ///
    /// - `Ok(non-empty list)` … can be transferred
    /// - `Ok(empty)` … the selection is empty (the caller returns silently)
    /// - `Err` (the number of unresolvable rows and the first name, #2115) … the target's FS
    ///   cannot be resolved (for the tree, sign-out or a dropped connection #1545; for a synthetic
    ///   listing, the pin's service cannot be resolved). **If even one cannot be resolved, the
    ///   whole selection is rejected** — carrying only what could be resolved would silently
    ///   transfer just part of what the user selected.
    ///
    /// # Placement at the destination (#1645 / #1479)
    ///
    /// Only when the placement is other than [`TransferPlacement::Flat`], the location the listing
    /// carried ([`FileItem::relative_dir`](crate::domain::FileItem::relative_dir), #1303) is
    /// mapped. Where it is mapped to depends on the placement: [`KeepFolders`] puts it into
    /// [`TransferSource::rel_dir`] (the sequence of subfolders to cut under the destination), and
    /// [`Flatten`] puts it into [`TransferSource::dest_name`] (joined with a separator and folded
    /// into the head of the name). In a listing that carries no location both stay empty, and the
    /// placement is the same as before.
    ///
    /// **A cross-FS aggregated listing (`tag://{id}`) carries a location but is the target of
    /// neither** (#1318). Its location is absolute, not origin-relative, so reproducing it would
    /// turn the drive letter into a folder name, and folding it would give a spelling that cannot
    /// be a name. The decision is made in a single branch below, where `placement` is made to fall
    /// to the safe side.
    ///
    /// [`KeepFolders`]: TransferPlacement::KeepFolders
    /// [`Flatten`]: TransferPlacement::Flatten
    ///
    /// **The mapping is done in the last single place** ([`Self::apply_placement`]). The source is
    /// built in 3 routes (tree / ordinary listing / synthetic listing), so mapping per route would
    /// leave one behind when the other is fixed (the same pattern as #1753). Every route returns
    /// the item list without knowing the placement, and the location is carried only here.
    ///
    /// [`Navigator::resolve_fs`]: crate::application::navigator::Navigator::resolve_fs
    fn selection_transfer_sources(
        state: &mut WindowState,
        placement: TransferPlacement,
    ) -> Result<Vec<TransferSource>, SourceResolveFailure> {
        Self::selection_sources_inner(state, placement, false, SourceScope::Unscoped)
            .map(|(sources, _)| sources)
    }

    /// Same as [`Self::selection_transfer_sources`], but also returns the source-key table
    /// (`TagController::transfer_tag_keys`) from **before** lowering to the boundary form (#2069).
    ///
    /// The key table is built from `items` before lowering to the boundary form. A caller such as
    /// `drop_effect_at`, which runs on every mouse move, does not need the table, so it is cut
    /// with `with_tag_keys`.
    pub(super) fn selection_transfer_sources_with_tag_keys(
        state: &mut WindowState,
        placement: TransferPlacement,
    ) -> Result<(Vec<TransferSource>, TagSourceKeys), SourceResolveFailure> {
        Self::selection_sources_inner(state, placement, true, SourceScope::Unscoped)
    }

    /// Same as [`Self::selection_transfer_sources_with_tag_keys`], but attaches the matching word
    /// of the held filter (#1347) to the folder items (#2229).
    ///
    /// **Only the real entries of copy / move may go through this entry.** Which to call is
    /// summarized in the doc of [`Self::selection_sources_inner`].
    pub(super) fn selection_transfer_sources_scoped_with_tag_keys(
        state: &mut WindowState,
        placement: TransferPlacement,
    ) -> Result<(Vec<TransferSource>, TagSourceKeys), SourceResolveFailure> {
        Self::selection_sources_inner(state, placement, true, SourceScope::Held)
    }

    /// Same as [`Self::selection_transfer_sources_with_tag_keys`], but narrows the targets by the
    /// condition `query` of the saved filter (#1451) the user chose — attaches `query` as a mask to
    /// the folder items, and keeps only the files that match the condition among those selected
    /// directly in the listing.
    ///
    /// Only the entries of conditional copy / move (`copy-filtered` / `move-filtered`) may call
    /// it. It is not stacked with the held filter's mask
    /// ([`Self::selection_transfer_sources_scoped_with_tag_keys`]) — only the chosen condition
    /// takes effect here.
    pub(super) fn selection_transfer_sources_filtered_with_tag_keys(
        state: &mut WindowState,
        placement: TransferPlacement,
        query: &str,
    ) -> Result<(Vec<TransferSource>, TagSourceKeys), SourceResolveFailure> {
        Self::selection_sources_inner(state, placement, true, SourceScope::Explicit(query))
    }

    /// Same as [`Self::selection_transfer_sources_with_tag_keys`], but drops from the targets by
    /// the exclusion patterns (#1406) the user typed on the spot — attaches the exclusion patterns
    /// as a mask to the folder items, and drops from the start those items selected directly in
    /// the listing or the tree that match ([`retain_not_excluded`]).
    ///
    /// Only the entries of copy / move with exclusion (`copy-excluding` / `move-excluding`) may
    /// call it. It is not stacked with the masks of the held filter or the conditional transfer —
    /// only the typed exclusion patterns take effect here.
    pub(super) fn selection_transfer_sources_excluded_with_tag_keys(
        state: &mut WindowState,
        placement: TransferPlacement,
        patterns: &crate::domain::exclude_patterns::ExcludePatterns,
    ) -> Result<(Vec<TransferSource>, TagSourceKeys), SourceResolveFailure> {
        Self::selection_sources_inner(state, placement, true, SourceScope::Exclude(patterns))
    }

    /// The body of [`Self::selection_transfer_sources`] /
    /// [`Self::selection_transfer_sources_with_tag_keys`] /
    /// [`Self::selection_transfer_sources_scoped_with_tag_keys`].
    ///
    /// When `scope` is [`SourceScope::Held`], if a held filter (#1347) is set and the setting
    /// `[filter] held_scopes_operations` is on ([`OmnibarController::held_scope_mask`]),
    /// [`TransferSource::with_subtree`] is attached **only to the folder items resolved on the
    /// listing's ordinary route (the tree has no focus and it is not a cross-FS aggregated
    /// listing)**.
    ///
    /// When `scope` is [`SourceScope::Explicit`] (conditional copy / move, #1451), regardless of
    /// the route that condition is attached as a mask to **all the folder items**, and only the
    /// files that match the condition are kept among those selected directly in the listing
    /// ([`Self::pane_selection_entries_matching`]). A tree node is always a folder, so there is no
    /// row to drop. Unlike the held filter, the user names the condition on the spot, so limiting
    /// to the listing route on the grounds of "only what is visible" is unnecessary.
    ///
    /// # Which entries are [`SourceScope::Held`] (#2229)
    ///
    /// The held filter is the user's declaration of intent to "target only what is visible on the
    /// screen right now", so it is attached only to **the entries the user chooses as copy /
    /// move** (menu, key, internal D&D, transfer to a registered folder). It is not attached to
    /// other verbs — the reason differs per verb.
    ///
    /// - **Delete** is not an operation that narrows the amount carried, and leaving things
    ///   undeleted when the user thought they had narrowed does more harm (the held filter is not
    ///   applied. A deletion narrowed by a condition is handled separately by `delete-filtered`,
    ///   which names the condition and confirms each time, #2240).
    /// - **Link creation** only makes a single shortcut / symbolic link and involves no expansion
    ///   of what lies below.
    /// - **Move to a new folder** ([`Self::plan_move_into_new_dir`]) is an operation that "moves
    ///   the whole set into the empty folder just created", and moving only part with a mask
    ///   breaks the premise that the folder ends up empty.
    /// - **Lift** (`Descend::Lift`) is not an operation that enumerates what lies below a folder,
    ///   and `mask` is ignored even when combined with `Descend::Lift` (the doc of
    ///   [`TransferSource::subtree`]).
    /// - **The clipboard** cannot carry the origin tab's attributes (the held filter's matching
    ///   word) across the OS clipboard boundary — even if the tab at the moment of copying is
    ///   closed later, there is no guarantee that the string can be looked up at paste time.
    ///
    /// [`OmnibarController::held_scope_mask`]: crate::presentation::windows::window_state::OmnibarController::held_scope_mask
    fn selection_sources_inner(
        state: &mut WindowState,
        placement: TransferPlacement,
        with_tag_keys: bool,
        scope: SourceScope<'_>,
    ) -> Result<(Vec<TransferSource>, TagSourceKeys), SourceResolveFailure> {
        // A conditional transfer (#1451) starts by dropping, by the condition, the files selected
        // directly in the listing. The later assembly (the tags' source keys, the placement) looks
        // only at the remaining rows, so there is no route by which a dropped row could slip in
        // somewhere.
        let items = match scope {
            SourceScope::Explicit(query)
                if state.ui.layout_state.last_focused_pane != FocusedPane::TreeView =>
            {
                Self::pane_selection_entries_matching(state, query)
            }
            // Exclusion patterns (#1406) are dropped by the same rule whether the origin is the
            // tree or the listing route — it is a one-level name check, so there is no reason to
            // make it a listing-only narrowing as the conditional transfer (#1451) does.
            SourceScope::Exclude(patterns) => {
                retain_not_excluded(Self::selection_operation_entries(state), patterns)
            }
            _ => Self::selection_operation_entries(state),
        };
        if items.is_empty() {
            return Ok((Vec::new(), TagSourceKeys::default()));
        }
        let mut placement = placement;
        // The held filter's mask (#2229) may be attached only on the ordinary listing route, where
        // the origin is not the tree and it is not a cross-FS aggregated listing either. The flag
        // is settled only in the branch below, so settle it here and read it after
        // `apply_placement`.
        let mut list_scope = false;
        let sources = if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            let vpath = TreeController::get_tree_selected_vpath(state)
                .ok_or(SourceResolveFailure::TreeNode)?;
            let fs = Self::resolve_node_fs(state, &vpath).ok_or(SourceResolveFailure::TreeNode)?;
            Self::same_fs_sources(&items, &fs)
        } else {
            let active_index = state.ui.pane_manager.active_pane_index();
            let current = state.ui.pane_manager.panes[active_index]
                .get_current_path()
                .clone();
            if crate::application::navigator::is_cross_fs_listing(&current) {
                // The location in a cross-FS aggregated listing is **absolute** (#1318) — there is
                // no origin, so it cannot be made relative. Passing it to the hierarchy-preserving
                // copy (#1645) would always fail trying to create a folder named `C:` under the
                // destination (`:` cannot be used in a Windows file name). The same goes for the
                // flatten copy (#1479): folding gives `C:\work_a.txt`, a spelling that cannot be a
                // name. Fall to the plain copy / move.
                placement = TransferPlacement::Flat;
                Self::cross_fs_listing_sources(state, &items)?
            } else if current.is_recycle_bin() {
                // A Recycle Bin row (including a search based on it) is
                // `C:\$Recycle.Bin\{SID}\$R…`, i.e. the internal representation of a deleted
                // item; the pane's FS (`ShellFileSystem`) cannot read it, and looking it up again
                // on the local FS does not find it under the original name. It cannot be the
                // source of a copy or move, so refuse at the entry before leaving an empty
                // destination folder (#2408. Putting it back is the job of "Restore").
                return Err(SourceResolveFailure::RecycleBinItems);
            } else if Self::is_shell_listing(&current) {
                // The `FileItem.path` of a shell listing row (`shell:Desktop` etc.) is
                // `SIGDN_DESKTOPABSOLUTEPARSING`, i.e. a real file system path (#1564), yet the
                // pane's FS is `ShellFileSystem`, which has no read/write capability. Using it as
                // the source as is has no `open_read` and fails with "Read operation is not
                // supported", leaving only an empty folder at the destination (#2408). Look up the
                // real path per row and use the local FS as the source.
                list_scope = true;
                Self::shell_listing_sources(state, &items)?
            } else {
                list_scope = true;
                let fs = state.ui.pane_manager.panes[active_index].get_current_fs();
                Self::same_fs_sources(&items, &fs)
            }
        };
        // The tags' source keys (#2069) are built from `items` **before lowering to the boundary
        // form**, before `apply_placement`. `items` and `sources` are in the same order and the
        // same count (which `apply_placement` already assumes).
        let tag_keys = if with_tag_keys {
            TagController::transfer_tag_keys(
                state,
                items
                    .iter()
                    .zip(&sources)
                    .map(|((item_path, name, _, _), src)| {
                        (
                            item_path.as_path(),
                            name.as_str(),
                            &src.fs,
                            src.path.clone(),
                        )
                    }),
            )
        } else {
            TagSourceKeys::default()
        };
        // Fetch the separator from the settings only **once folding is decided** (#1479). Do not
        // pay for `config_repository.load()` for a value that other placements never use.
        let separator = match placement {
            TransferPlacement::Flatten => super::flatten_separator(state),
            _ => crate::domain::file_name::DEFAULT_FLATTEN_SEPARATOR,
        };
        let mut sources = Self::apply_placement(sources, &items, placement, separator);
        // The condition that narrows what lies below (#2229 / #1451 / #1406) is attached last. It
        // is put only on folder items (files selected directly at the top level are not narrowed,
        // as the doc of `TransferSource::subtree` says — in the conditional transfer and the
        // copy / move with exclusion they have already been dropped above).
        //
        // Exception (#2577): when the condition of a conditional transfer or deletion contains a
        // metadata condition (`width:` etc.), it is put on the directly selected files too. The
        // `pane_selection_entries_matching` above cannot read values on the UI thread, so it can
        // drop only by cheap conditions, and the rest is evaluated by the job's expansion
        // (`flatten_descend::expand_descended`) with the mask attached to the file.
        let mask_files_too = matches!(scope, SourceScope::Explicit(query)
            if crate::application::item_condition::ItemCondition::parse_for_listing(query)
                .condition
                .reads_metadata());
        let subtree: Option<SubtreeFilter> = match scope {
            SourceScope::Unscoped => None,
            SourceScope::Held if list_scope => {
                crate::presentation::windows::window_state::OmnibarController::held_scope_mask(
                    state,
                )
                .map(SubtreeFilter::Include)
            }
            SourceScope::Held => None,
            SourceScope::Explicit(query) => Some(SubtreeFilter::Include(query.to_string())),
            SourceScope::Exclude(patterns) => Some(SubtreeFilter::Exclude(patterns.clone())),
        };
        if let Some(subtree) = subtree {
            sources = sources
                .into_iter()
                .zip(&items)
                .map(|(source, (_, _, _, is_dir))| {
                    if *is_dir || mask_files_too {
                        source.with_subtree(Some(subtree.clone()))
                    } else {
                        source
                    }
                })
                .collect();
        }
        Ok((sources, tag_keys))
    }

    /// Turns, from the selection in the active pane's listing, only the folders and the files
    /// matching the condition `query` into an item list (conditional copy / move, #1451).
    ///
    /// The check uses the same [`ItemCondition`] as the job-side expansion
    /// (`flatten_descend::expand_masked`) — so that the reading of the same condition does not
    /// diverge between the files selected directly in the listing and what lies below a folder.
    /// When no condition remains (only `content:` etc.), the entry
    /// ([`Self::handle_transfer_filtered`]) refuses first, so it never gets here.
    ///
    /// Metadata conditions (`width:` etc., #2572) are dropped by [`ItemCondition::parse`], so here
    /// the drop is by cheap conditions only, such as name, size and date (no values are read on
    /// the UI thread). The remaining files get the mask attached by `selection_sources_inner` and
    /// are evaluated by the job's expansion (#2577).
    ///
    /// [`ItemCondition`]: crate::application::item_condition::ItemCondition
    /// [`ItemCondition::parse`]: crate::application::item_condition::ItemCondition::parse
    pub(super) fn pane_selection_entries_matching(
        state: &WindowState,
        query: &str,
    ) -> Vec<SelectionEntry> {
        let parsed = crate::application::item_condition::ItemCondition::parse(query);
        let matcher = parsed.condition.matcher();
        state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.is_dir() || matcher.matches(item, &item.name.to_lowercase()))
            .map(|item| {
                let is_dir = item.is_dir();
                (item.path, item.name, item.relative_dir, is_dir)
            })
            .collect()
    }

    /// Builds a selection whose items are all on the same FS into an item list. The placement is
    /// added afterwards by [`Self::apply_placement`].
    fn same_fs_sources(
        items: &[SelectionEntry],
        fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> Vec<TransferSource> {
        let (paths, names) = unzip_items(
            items
                .iter()
                .map(|(path, name, _, _)| (path.clone(), name.clone()))
                .collect(),
        );
        TransferSource::all_from(paths, names, fs)
    }

    /// Maps the location the listing carried into `sources` (#1645 / #1479). `items` and `sources`
    /// are in the same order and the same count.
    ///
    /// The hierarchy-preserving copy maps the location into **the sequence of subfolders**, and
    /// the flatten copy / flatten move maps it into **the head of the name**. Both are decided
    /// from the same material ([`FileItem::relative_dir`]), so the place where it is mapped is
    /// kept to one. `separator` takes effect only for the flatten copy.
    ///
    /// [`FileItem::relative_dir`]: crate::domain::FileItem::relative_dir
    ///
    /// The flatten copy / flatten move also **puts the descent instruction on folders** (#1984).
    /// If what was marked is a folder, the files at all levels below are expanded into one item
    /// each before being carried — the expansion is done by the job layer
    /// (`job_manager::flatten_descend`) before `group_transfer_items`. It is not put on files
    /// because `is_redundant_transfer` treats a descent target as "never redundant" — putting it
    /// on files too would let a transfer whose destination is the source's parent slip past the
    /// gatekeeper.
    pub(super) fn apply_placement(
        sources: Vec<TransferSource>,
        items: &[SelectionEntry],
        placement: TransferPlacement,
        separator: char,
    ) -> Vec<TransferSource> {
        match placement {
            TransferPlacement::Flat => sources,
            TransferPlacement::KeepFolders => sources
                .into_iter()
                .zip(items)
                .map(|(source, (_, _, rel, _))| source.with_rel_dir(rel.as_ref()))
                .collect(),
            TransferPlacement::Flatten => sources
                .into_iter()
                .zip(items)
                .map(|(source, (_, name, rel, is_dir))| {
                    let source = source.with_flattened_name(rel.as_ref(), name, separator);
                    if *is_dir {
                        source.with_descend(Some(crate::domain::file_system::Descend::Flatten {
                            separator,
                        }))
                    } else {
                        source
                    }
                })
                .collect(),
        }
    }

    /// Resolves the selection of a cross-FS aggregated listing per item (#1644). **Goes through
    /// all rows** counting the unresolvable ones, and returns `Err` (the number of unresolvable
    /// rows and the first name, #2115) if there is even one.
    fn cross_fs_listing_sources(
        state: &mut WindowState,
        items: &[SelectionEntry],
    ) -> Result<Vec<TransferSource>, SourceResolveFailure> {
        let active_index = state.ui.pane_manager.active_pane_index();
        let mut sources = Vec::with_capacity(items.len());
        let mut unresolved_count = 0usize;
        let mut first_unresolved_name: Option<String> = None;
        for (path, name, _, _) in items {
            let vpath = VirtualPath::from_string(&path.to_string_lossy());
            let fs = match state.ui.pane_manager.panes[active_index]
                .active_tab_mut()
                .navigator
                .resolve_fs(&vpath)
            {
                Ok(fs) => fs,
                Err(e) => {
                    log::error!(
                        "cannot resolve the FS of synthetic listing item {}: {}",
                        name,
                        e
                    );
                    unresolved_count += 1;
                    if first_unresolved_name.is_none() {
                        first_unresolved_name = Some(name.clone());
                    }
                    continue;
                }
            };
            sources.push(TransferSource {
                path: vpath.fs_boundary_path(),
                name: name.clone(),
                fs,
                rel_dir: Vec::new(),
                // The placement is added afterwards by `apply_placement` (this route always falls
                // to `Flat`).
                dest_name: None,
                descend: None,
                subtree: None,
            });
        }
        if let Some(first_name) = first_unresolved_name {
            return Err(SourceResolveFailure::CrossListingRows {
                count: unresolved_count,
                first_name,
            });
        }
        Ok(sources)
    }

    /// Whether the current location is a **shell listing** ([`VirtualPath::Shell`] such as
    /// `shell:Desktop`, except the Recycle Bin) (#2408). The row's parsing name is a real path,
    /// and it is carried on the local FS rather than the pane's `ShellFileSystem`.
    ///
    /// A spelling that is not judged to be the Recycle Bin (`shell:RecycleBinFolder`; direct
    /// typing is aligned to the GUID parsing name at the navigation merge point (#2416), but an
    /// alias remains on routes that skip normalization, such as reloading a tab whose enumeration
    /// failed) passes through here as true. Such a row is an internal representation, so the
    /// source resolution ([`Self::shell_listing_sources`]) and the `CF_HDROP` assembly
    /// ([`Self::drag_source_local_paths`]) refuse it **on the row side**.
    pub(crate) fn is_shell_listing(current: &VirtualPath) -> bool {
        current.is_shell() && !current.is_recycle_bin()
    }

    /// Whether the listing's rows **resolve their real FS per row** instead of using the current
    /// FS (#1644 / #2408). There are two: the cross-FS aggregated listing (`pinned://` /
    /// `tag://{id}`) and the shell listing.
    ///
    /// Material for the command enablement check (`CommandContext::rows_resolve_own_fs`). It
    /// answers **the same set** as the listings whose transfer source resolution
    /// ([`Self::selection_sources_inner`]) resolves per item — if they drift apart, move and
    /// delete become "would succeed if run, yet grayed out in the menu" (or the reverse).
    ///
    /// **Only `sync://` is made false even when `is_cross_fs_listing` is true** (#2440). Its rows
    /// resolve the FS per row (copy goes through), but move and delete of a sync root are refused
    /// by the gatekeeper (`synced_root_selection`), so the menu does not enable them — avoid
    /// creating "clickable but refused".
    pub(crate) fn rows_resolve_own_fs(current: &VirtualPath) -> bool {
        (crate::application::navigator::is_cross_fs_listing(current)
            && !crate::presentation::utils::is_synced_root(current))
            || Self::is_shell_listing(current)
    }

    /// Maps the selection of a shell listing (`shell:Desktop` etc.) to local-FS sources, row by
    /// row of real paths (#2408).
    ///
    /// If a row's parsing name is an absolute path of the real file system (excluding the Recycle
    /// Bin's internal representation), the source is the local FS. Rows that are not (Control
    /// Panel items such as `::{GUID}`) are counted by **going through all rows**, and if there is
    /// even one, `Err` (the row count and the first name) — carrying only what could be resolved
    /// would silently transfer part of what was selected (the same rule as
    /// [`Self::cross_fs_listing_sources`]).
    ///
    /// `TransferSource::path` gets **the row's `PathBuf` as is**. The check goes through
    /// `to_string_lossy`, but a different path made by replacing a name that contains a lone
    /// surrogate (#1789) with U+FFFD must not be carried.
    ///
    /// `TransferSource::name` is **the end of the path (the real name)** rather than the row's
    /// display name (#2414). The row's `name` is `SIGDN_PARENTRELATIVEFORUI`; the extension is
    /// dropped by the hide-extension setting, and it also becomes an alias through the
    /// `LocalizedResourceName` of `desktop.ini`. `CreateLinksJob` and the Undo restore of a lift
    /// (`flatten_descend`) use `name` as the destination name, so keeping the display name would
    /// create a file with an extensionless alias. If it cannot be obtained (a root etc.), the
    /// row's `name`.
    fn shell_listing_sources(
        state: &WindowState,
        items: &[SelectionEntry],
    ) -> Result<Vec<TransferSource>, SourceResolveFailure> {
        let mut sources = Vec::with_capacity(items.len());
        let mut bad_count = 0usize;
        let mut first_bad_name: Option<String> = None;
        for (path, name, _, _) in items {
            let vpath = VirtualPath::from_string(&path.to_string_lossy());
            // A row in the Recycle Bin's internal representation is refused as a Recycle Bin row
            // even when the current location is a spelling not judged to be the Recycle Bin (a
            // `shell:RecycleBinFolder` that skipped normalization (#2416), for which
            // `is_recycle_bin` is false) — only the Recycle Bin lists rows of this shape, so the
            // guidance is the same.
            if vpath.is_recycle_bin_internal() {
                return Err(SourceResolveFailure::RecycleBinItems);
            }
            let is_fs_path = matches!(&vpath, VirtualPath::Physical(p) if p.is_absolute());
            if !is_fs_path {
                bad_count += 1;
                if first_bad_name.is_none() {
                    first_bad_name = Some(name.clone());
                }
                continue;
            }
            sources.push(TransferSource {
                path: path.clone(),
                name: path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| name.clone()),
                fs: state.services.file_system.clone(),
                rel_dir: Vec::new(),
                // The placement is added afterwards by `apply_placement`.
                dest_name: None,
                descend: None,
                subtree: None,
            });
        }
        if let Some(first_name) = first_bad_name {
            return Err(SourceResolveFailure::NotFileSystemRows {
                count: bad_count,
                first_name,
            });
        }
        Ok(sources)
    }

    /// Resolves the transfer source candidates as `VirtualPath` (for root detection only, #1164).
    ///
    /// The `PathBuf` returned by [`get_selected_items`](Self::get_selected_items) cannot tell
    /// whether something is a root. The tree's `to_path_buf()` returns **only the trailing ID** for
    /// GD / Box (`root` / `0`), and the `https://…` of URL-based clouds has a false `is_absolute()`
    /// on Windows, so they slip past the local-premise guard of "an absolute path with no parent"
    /// (the actual harm of this Issue).
    ///
    /// The tree uses the full `VirtualPath` of `item_map` as is. The listing restores the item
    /// path (the canonical form the FS returned) with `from_string` — an item of a pseudo-root
    /// listing (`cloud://` / `sharepoint-site://` etc.) is the root itself, but `from_string` has
    /// no parent chain, so [`VirtualPath::is_root_location`] judges ID-based ones by a match with
    /// the root ID.
    fn selected_source_vpaths(state: &WindowState) -> Vec<VirtualPath> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => TreeController::get_tree_selected_vpath(state)
                .into_iter()
                .collect(),
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index()]
            .get_selected_paths()
            .iter()
            .map(|p| VirtualPath::from_string(&p.to_string_lossy()))
            .collect(),
        }
    }

    /// Whether the transfer sources include a root (a drive / a cloud service root / a section
    /// heading) (#1164). If true, it is rejected without submitting.
    pub(super) fn selection_contains_root(state: &WindowState) -> bool {
        Self::selected_source_vpaths(state)
            .iter()
            .any(|vp| vp.is_root_location())
    }

    /// Copies / moves to the opposite pane (to the typed path when there is one pane).
    ///
    /// `placement` is the placement at the destination (#1645). Only for
    /// [`TransferPlacement::KeepFolders`] is the location the listing carried reproduced under the
    /// destination (hierarchy-preserving copy / move). The other entries (D&D, paste, transfer to
    /// a registered folder) remain [`TransferPlacement::Flat`] as before.
    ///
    /// There are 3 ways to decide the destination, and the branch is **in this one place**
    /// (#1403):
    ///
    /// - With two panes, if the setting `[confirmations] ask_transfer_destination` is **off (the
    ///   default)**, it submits immediately to the opposite pane's current folder (the current
    ///   behavior).
    /// - With two panes, if it is **on**, a destination input dialog with the opposite pane's
    ///   current folder as the initial value is inserted. Enter as is gives the same result as
    ///   above, and rewriting it lets the user carry to any location.
    /// - With one pane, regardless of the setting, it asks with the current folder as the initial
    ///   value (the original behavior).
    ///
    /// The setting takes effect only at this entry. For D&D, paste and transfer to a registered
    /// folder the destination is already decided by the operation itself, so asking is
    /// meaningless.
    pub fn handle_transfer_paths(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        placement: TransferPlacement,
    ) {
        Self::transfer_paths_inner(state, window, is_move, placement, false, None);
    }

    /// Conditional copy / move (#1451). Narrows the targets by the condition `query` of the saved
    /// filter chosen in the `copy-filtered` / `move-filtered` popup, and carries them to the
    /// opposite pane.
    ///
    /// How it narrows is [`Self::selection_transfer_sources_filtered_with_tag_keys`] — below a
    /// folder, only the files matching the condition are carried with the hierarchy kept (the same
    /// expansion as #2229), and of the files selected directly, only those that match are carried.
    /// How the destination is decided and the gatekeeper are the same as
    /// [`Self::handle_transfer_paths`].
    ///
    /// A registration that cannot be used as a condition is **refused without submitting**:
    ///
    /// - A token whose key is known but whose value cannot be read (`after:tomorrow` /
    ///   `size:big` etc.). The instant filter silently falls to no condition to be gentle while
    ///   typing, but allowing that at the entry that carries would carry even what was meant to be
    ///   excluded by date or size.
    /// - Containing **even one** token that drops out of the check (`content:` / `empty:` /
    ///   `tag:` — dropped by [`ItemCondition::parse`], as in the listing's display). It is refused
    ///   even when mixed with other conditions — silently carrying `*.log content:ERROR` as
    ///   `*.log` would show the original string in the confirmation body and mislead the reader
    ///   into thinking the content condition also took effect ("carry extra thinking it was
    ///   narrowed").
    /// - No condition remains (an empty registration). Carrying it as is becomes "carry everything
    ///   thinking it was narrowed".
    /// - A regular expression whose name part cannot be read (an unclosed `m/…`). Falling to a
    ///   partial match would carry something different from the user's intent.
    pub fn handle_transfer_filtered(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        query: &str,
    ) {
        // If the selection is empty, return silently (the same rule as `transfer_paths_inner`).
        // Put it before the condition check — do not blame a flaw in the registration when
        // nothing is selected.
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let message = filtered_refusal_message(query);
        if let Some(message) = message.as_deref() {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                message,
            );
            LayoutController::restore_focus(state);
            return;
        }
        Self::transfer_paths_inner(
            state,
            window,
            is_move,
            TransferPlacement::Flat,
            false,
            Some(TransferFilter::Query(query)),
        );
    }

    /// Copy / move with exclusion (#1406). The entry of `copy-excluding` / `move-excluding`.
    ///
    /// If the selection is empty, return silently (the same rule as `handle_transfer_filtered`).
    /// **The dialog is opened after posting** ([`Self::open_transfer_excluding`]) — a modal cannot
    /// be opened while holding `&mut WindowState` (the same practice as
    /// [`Self::confirm_transfer_and_submit`] / `ArchivePasswordController::open_entry`, #1725 /
    /// #1942).
    pub fn handle_transfer_excluding(state: &mut WindowState, window: HWND, is_move: bool) {
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        Self::post_modal(window, ModalDialogKind::ExcludeTransfer { is_move });
    }

    /// The body of copy / move with exclusion (the delivery target of
    /// [`ModalDialogKind::ExcludeTransfer`], #1942).
    ///
    /// Splits the borrow into 3 segments, "before opening / while modal / after closing" (the same
    /// shape as `open_create_dir`).
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_transfer_excluding(window: HWND, is_move: bool) {
        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let dialog_service = state.services.dialog_service.clone();
        let font = state.ui.theme_state.ui_font.unwrap_or_default();
        // The history is held by `HistoryManager`, and `save_config` at exit writes it out along
        // with `[history]` (the same route as the input history. Writing the settings file
        // directly would be erased by the wholesale replacement at exit).
        let history = state
            .services
            .history_manager
            .get_exclude_patterns()
            .unwrap_or_default();
        let initial = history.first().cloned().unwrap_or_default();

        // --- 2. While modal: zero borrows of `WindowState` ---
        let input =
            dialog_service.show_exclude_pattern_dialog(window, is_move, &initial, &history, font);

        // --- 3. After closing: re-acquire it, then continue ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        Self::finish_transfer_excluding(state, window, is_move, input);
    }

    /// After the exclusion-pattern dialog is closed (segment 2 of
    /// [`Self::open_transfer_excluding`]).
    ///
    /// If `input` is `None` (canceled) or blank (only `;` etc.), nothing is transferred — a blank
    /// confirmation is treated the same as cancel (the "copy without exclusion" has the ordinary
    /// copy entry). An unreadable pattern is reported with its reason and not transferred. If it
    /// is readable, it is pushed to the history and the transfer proceeds with the exclusion.
    pub(super) fn finish_transfer_excluding(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        input: Option<String>,
    ) {
        use crate::domain::exclude_patterns::{ExcludePatternError, ExcludePatterns};

        let Some(input) = input else {
            LayoutController::restore_focus(state);
            return;
        };
        let patterns = match ExcludePatterns::parse(&input) {
            Ok(Some(patterns)) => patterns,
            Ok(None) => {
                LayoutController::restore_focus(state);
                return;
            }
            Err(ExcludePatternError::PathSeparator(pattern)) => {
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("error-title-default"),
                    &crate::fl!("error-exclude-pattern-path", pattern = pattern),
                );
                LayoutController::restore_focus(state);
                return;
            }
        };

        // Push the readable input to the history (#1406). The original text (`patterns.source()`)
        // goes to the front, and duplicates are removed.
        if let Err(e) = state
            .services
            .history_manager
            .add_exclude_pattern(patterns.source())
        {
            log::warn!("failed to update the exclusion pattern history: {e}");
        }

        Self::transfer_paths_inner(
            state,
            window,
            is_move,
            TransferPlacement::Flat,
            false,
            Some(TransferFilter::Exclude(&patterns)),
        );
    }

    /// Copy / move under another name (#1473 stage 1). The entry of `copy-as` / `move-as`.
    ///
    /// The target is **exactly one item**. With two or more, it refuses and notifies (wildcard
    /// conversion for multiple items is stage 2, and this entry does not accept it). It opens the
    /// destination input dialog **regardless of the number of panes or
    /// `ask_transfer_destination`**, and shows a "Name" row below the destination (initial value =
    /// the source's item name). The other gatekeepers (root, source FS, read-only) and the
    /// submission route are the same as [`Self::handle_transfer_paths`].
    pub fn handle_transfer_as(state: &mut WindowState, window: HWND, is_move: bool) {
        Self::transfer_paths_inner(state, window, is_move, TransferPlacement::Flat, true, None);
    }

    /// Lifts the contents of a folder (#1439). Moves the direct children of the folders selected
    /// in the listing (several allowed) to the current location, and removes the emptied
    /// container. The expansion is done by the job layer after submission
    /// (`job_manager::flatten_descend`, [`Descend::Lift`]).
    ///
    /// The target is **only the listing's selection** ([`Self::pane_selection_entries`]; the same
    /// type as taking out from inside an archive, #1364) — tree nodes are not targets. The
    /// destination is always the active pane's current location, so `is_redundant_transfer` (the
    /// check that exits early when the source's parent == the destination) is **not passed**.
    /// A lift is by definition "the source's parent == the destination", and judging without
    /// looking at `descend` would always come out redundant and submit nothing — it is an
    /// operation for which the redundancy check itself has no meaning.
    ///
    /// The confirmation is **always shown regardless of the settings** (the gatekeeper of
    /// [`Self::submit_transfer_with_policy`]; the same handling of destructive operations as
    /// Files' Flatten).
    pub fn handle_lift_contents(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();

        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // The destination is the current location itself, so a real entity is needed (synthetic
        // views such as search results or tag aggregation, and cross-FS aggregated listings, are
        // not allowed).
        if current.is_synthetic_view()
            || crate::application::navigator::is_cross_fs_listing(&current)
        {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-transfer-into-view"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-transferable"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        if items.iter().any(|(_, _, _, is_dir)| !is_dir) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-lift-folders-only"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        // The rows of a shell listing (`shell:Desktop` etc., except the Recycle Bin) are real
        // paths, and the pane's FS is `ShellFileSystem` (#2414). The source is resolved to the
        // local FS as in the transfer (#2408), and the destination is **the row's parent**, not the
        // current location (`::{GUID}`). If the parents split (the user's and the public
        // desktop), no single one is determined, so refuse.
        let (sources, fs, dest, shell_tag_keys) = if Self::is_shell_listing(&current) {
            let sources = match Self::shell_listing_sources(state, &items) {
                Ok(sources) => sources,
                Err(failure) => {
                    Self::notify_source_resolve_failure(state, window, &failure);
                    return;
                }
            };
            let Some(parent) = shell_listing_common_parent(&items) else {
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("error-title-default"),
                    &crate::fl!("error-lift-scattered"),
                );
                LayoutController::restore_focus(state);
                return;
            };
            let tag_keys = TagController::transfer_tag_keys(
                state,
                items
                    .iter()
                    .zip(&sources)
                    .map(|((item_path, name, _, _), src)| {
                        (
                            item_path.as_path(),
                            name.as_str(),
                            &src.fs,
                            src.path.clone(),
                        )
                    }),
            );
            (
                sources,
                state.services.file_system.clone(),
                VirtualPath::from_physical(parent),
                Some(tag_keys),
            )
        } else {
            let fs = state.ui.pane_manager.panes[active_idx].get_current_fs();
            (Self::same_fs_sources(&items, &fs), fs, current, None)
        };
        let sources: Vec<TransferSource> = sources
            .into_iter()
            .map(|s| s.with_descend(Some(Descend::Lift)))
            .collect();

        if !Self::sources_writable_or_warn(state, &sources) {
            return;
        }

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-lift")));
        let undo_src_dir = Self::selection_src_parent_for(state, FocusedPane::ListView);
        // The tags' source keys (#2069) are built from the listing, as on the route fixed to the
        // listing (the listing's rows have not dropped the archive-internal path). Only the
        // selected folders (the parents) go directly into this table, but the children expanded by
        // the lift are tied to the parent's key via `DescendedPlacement::top_src` and followed
        // (`tag_follow::descended_source_key`). Dropping the parent's key here would stop the
        // children from following too. The table's key is `(source FS, boundary path)` (#2073), so
        // the FS of the item list handed to the job is attached as is.
        let tag_keys = shell_tag_keys.unwrap_or_else(|| {
            let src_listing = Self::selection_listing_for(state, FocusedPane::ListView);
            crate::application::tag_follow::source_keys_of(
                Some(&src_listing),
                sources
                    .iter()
                    .map(|s| (&s.fs, s.path.as_path(), s.name.as_str())),
            )
        });
        let policy = super::transfer_policy(state);
        Self::submit_transfer_with_policy(
            state,
            true,
            sources,
            dest,
            fs,
            window,
            undo_src_dir,
            tag_keys,
            policy,
            PasteFollowUp::default(),
        );
        LayoutController::restore_focus(state);
    }

    /// Whether any of `sources` carries the expansion instruction of a lift (#1439).
    ///
    /// [`Self::submit_transfer_with_policy`] uses it to decide whether a confirmation is needed —
    /// a lift always confirms regardless of the settings (the doc of
    /// [`Self::handle_lift_contents`]).
    pub(super) fn lifts_contents(sources: &[TransferSource]) -> bool {
        sources.iter().any(|s| s.descend == Some(Descend::Lift))
    }

    /// If even one item carries the held filter's mask (#2229), returns its matching word.
    ///
    /// The masks never disagree across multiple items — the only thing that attaches them is
    /// [`Self::selection_sources_inner`] handing the same value to all items in a single call, so
    /// returning the first one found suffices.
    ///
    /// **Exclusion patterns (#1406) are not carried here** — the forced confirmation, the
    /// confirmation's note and the rewriting of the progress verb are a remedy for "the held
    /// filter visible on the screen narrows the transfer outside the user's awareness", whereas
    /// an exclusion is a condition the user typed and confirmed in the dialog just before, so the
    /// same notice is not stacked (whether to confirm follows the ordinary copy / move setting).
    pub(super) fn masks_scope(sources: &[TransferSource]) -> Option<&str> {
        sources.iter().find_map(|s| s.include_mask())
    }

    /// The body of the copy / move entry. If `rename` is true, copy / move under another name
    /// (#1473).
    fn transfer_paths_inner(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        placement: TransferPlacement,
        rename: bool,
        filter: Option<TransferFilter<'_>>,
    ) {
        let active_index = state.ui.pane_manager.active_pane_index();
        // If the selection is empty, return silently. Put this **before the root check** — so that
        // "Drives and cloud service roots cannot be copied or moved" is not shown for an empty
        // selection.
        let item_count = Self::selection_operation_items(state).len();
        if item_count == 0 {
            LayoutController::restore_focus(state);
            return;
        }
        // Copy / move under another name takes exactly one item (#1473). Only one name can be
        // asked for, so there is no way to hand it out to several items — the same shape as
        // duplicate not asking for a name with several items (#1427). It is placed after the empty
        // selection check and before the root check so as to keep the rule of returning silently
        // when empty while making the reason for refusing a single one (even if one of two items
        // is a root, what should be said first is "exactly one item").
        if rename && item_count > 1 {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-transfer-as-single-only"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        // A root itself cannot be copied or moved (following Explorer, #656 / #1164). Besides a
        // drive (`C:\`), cloud service roots (the tree's "Dropbox" node etc.) and section headings
        // are also covered. If it is not stopped here, a "path with no parent" is passed to the FS
        // as is and becomes a raw API error (for Dropbox, copy_v2 returns HTTP 400 with
        // `from_path:""`). Where the decision is placed is aligned with #1102 (rejecting the Graph
        // drive root at the entry).
        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-transferable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        // The root of a synced folder cannot be moved (#2440). Moving it would affect the cloud
        // side too. Copying is allowed. Placed right after the root check — it does not speak to an
        // empty selection, and the root's refusal message takes priority.
        if is_move && Self::synced_root_selection(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-synced-root-not-movable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        // The target and the source FS are decided as a set per item (#1545 / #1644). A synthetic
        // listing can mix local and cloud items, so resolve per item here. Placed **after the root
        // check** — resolution goes through the router (a confirmation for a cloud not yet signed
        // in, opening the real entity for an archive), so do not trigger that for a target that
        // will be rejected anyway.
        // When the target's FS could not be resolved (for the tree, sign-out or a dropped
        // connection #1545; for a synthetic listing, the pin's service cannot be resolved #1644),
        // fall to the merge point (#2115).
        let resolved = match filter {
            Some(TransferFilter::Query(query)) => {
                Self::selection_transfer_sources_filtered_with_tag_keys(state, placement, query)
            }
            Some(TransferFilter::Exclude(patterns)) => {
                Self::selection_transfer_sources_excluded_with_tag_keys(state, placement, patterns)
            }
            None => Self::selection_transfer_sources_scoped_with_tag_keys(state, placement),
        };
        let (sources, tag_keys) = match resolved {
            Ok(sources_and_keys) => sources_and_keys,
            Err(failure) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
        };
        // In a conditional transfer (#1451) / copy or move with exclusion (#1406), every target
        // fell outside the condition (or matched an exclusion pattern). The selection is not
        // empty, so returning silently would be "nothing happens when pressed" — tell the reason.
        // The refusal message changes depending on which one narrowed it.
        if sources.is_empty()
            && let Some(filter) = &filter
        {
            let message = match filter {
                TransferFilter::Query(_) => crate::fl!("error-filtered-transfer-no-match"),
                TransferFilter::Exclude(_) => crate::fl!("error-excluded-transfer-all-excluded"),
            };
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &message,
            );
            LayoutController::restore_focus(state);
            return;
        }
        // A move involves deleting the source, so it cannot be done from a read-only location (an
        // archive etc.) (#1328). A copy is legitimate in the same situation (taking the archive's
        // contents out), so this is checked only when `is_move`. If **even one** is not writable,
        // stop — a selection mixed with items that cannot be deleted cannot be moved as a whole
        // (the same rule as `SrcReadOnly` of `evaluate_drop`, #1644). Whether the destination side
        // allows it is held by the transfer route (`DestReadOnly` of `evaluate_drop`).
        if is_move && !Self::sources_writable_or_warn(state, &sources) {
            return;
        }

        let dual = state.ui.pane_manager.panes.len() > 1;
        let target_index = if !dual {
            active_index
        } else if active_index == 0 {
            1
        } else {
            0
        };

        // With two panes and no confirmation of the destination requested, submit immediately to
        // the opposite pane (the current behavior). The setting is resolved only with two panes —
        // one pane asks anyway, so there is no need to read it. Copy / move under another name
        // (#1473) aims to ask for a name, so it does not go through this branch and always asks.
        if dual && !rename && !state.confirmation_policy().asks_transfer_destination() {
            let vp = state.ui.pane_manager.panes[target_index]
                .get_current_path()
                .clone();
            // A synthetic view with no real entity (search #482 / tag aggregation #1318) cannot be
            // a destination. Reject beforehand (the asking side makes the same judgment after
            // receiving the input).
            if vp.is_synthetic_view() {
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("error-title-default"),
                    &crate::fl!("error-transfer-into-view"),
                );
                LayoutController::restore_focus(state);
                return;
            }
            let dest_fs = state.ui.pane_manager.panes[target_index].get_current_fs();
            // The policy stays as set (the place to choose "this transfer only" of #2017 is the
            // destination input dialog, so a route that does not ask has no place to choose).
            let policy = super::transfer_policy(state);
            Self::submit_resolved_transfer(
                state, window, is_move, sources, vp, dest_fs, policy, tag_keys,
            );
            return;
        }

        // Ask for the destination with a dialog (one pane, or two panes with the destination
        // confirmation on #1403). The destination FS is resolved with the navigator of the pane at
        // `dest_pane_index` — with two panes that is the opposite pane, so that pressing Enter
        // without editing lands on the same FS as an immediate submission (the reuse of the same
        // archive FS for an archive).
        //
        // **The initial value is fixed at the moment of the key press** (PR #2059 review). Between
        // post and delivery another key (the `2` that switches to one pane, or a tab switch) may be
        // processed first, so re-reading the pane at delivery would seat a place different from
        // "the opposite pane that was in view when the key was pressed" as the initial value. The
        // index can become stale for the same reason, so the delivery side re-fetches with `get`
        // and aborts if it is gone.
        let initial = state.ui.pane_manager.panes[target_index]
            .get_current_path()
            .to_input_default();
        // The initial value of the name field is the source's item name (#1473). That `sources`
        // has exactly one item was checked above. `TransferSource::name` is the listing's item name
        // itself (`same_fs_sources` maps it from `SelectionEntry`), and matches the real name even
        // on a flat-ID FS.
        let rename_from = rename.then(|| sources[0].name.clone());
        // **Post and open** (#1942) — this is a context holding `&mut WindowState`, and running a
        // modal loop would overlap the borrow made by the re-entered `wnd_proc`. The `sources`
        // that passed the gatekeeper are carried along as is.
        Self::post_modal(
            window,
            ModalDialogKind::TransferDestination {
                is_move,
                dest_pane_index: target_index,
                initial,
                sources,
                rename_from,
                tag_keys,
            },
        );
    }

    /// Asks for the transfer destination (the delivery target of
    /// [`ModalDialogKind::TransferDestination`], #1942).
    ///
    /// Both the one-pane copy / move and the two-pane case with the destination confirmation
    /// (#1403) turned on come here. The only difference is `dest_pane_index` — the navigator used
    /// to resolve the input is taken from that pane. The initial value `initial` was fixed by the
    /// posting side at the moment of the key press (the reason is at the posting site in
    /// [`Self::handle_transfer_paths`]).
    ///
    /// `dest_pane_index` can become stale between post and delivery (if a `2` processed earlier
    /// went back to one pane, there is no pane at index 1). **It is re-fetched with `get` both
    /// before opening and after closing, and if it is gone, nothing is done and it returns** —
    /// the context at the time of the key press is gone, so it does not substitute another pane
    /// and submit.
    ///
    /// The borrow has 3 segments (the same shape as `popup_host`). The gatekeeper was already
    /// passed in [`Self::handle_transfer_paths`]; here it only asks for the destination, resolves
    /// it and submits.
    ///
    /// The dialog lists **the same-name conflict policy for that one transfer only** (the
    /// "Conflict" combo, #2017). The initial value is the setting `[file_operations]
    /// unattended`; the [`TransferPolicy`](super::TransferPolicy) resolved before opening
    /// (segment 1) is carried across the modal, and only `unattended` is overwritten with the
    /// confirmed value when submitting — the setting is read once, the same as on the immediate
    /// submission route, and the initial value and the submitted policy come from the same
    /// generation. The choice is not written back to the settings (one time only).
    ///
    /// For copy / move under another name (#1473), `rename_from` carries the source's item name
    /// and a "Name" row is added to the dialog. The confirmed name is handled by the rules of
    /// [`Self::renamed_sources`], and if the spelling cannot be a name, it is **refused without
    /// submitting** — silently falling back to the original name for a name the user named
    /// explicitly would carry under a name they did not ask for.
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_transfer_destination(
        window: HWND,
        is_move: bool,
        dest_pane_index: usize,
        initial: String,
        sources: Vec<TransferSource>,
        rename_from: Option<String>,
        tag_keys: TagSourceKeys,
    ) {
        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if state.ui.pane_manager.panes.get(dest_pane_index).is_none() {
            log::warn!(
                "destination pane {} is gone since posting, so the destination input is not opened",
                dest_pane_index
            );
            LayoutController::restore_focus(state);
            return;
        }
        let ctx = OperationContext::from_state(state);
        let current_path = initial;
        let title = match (is_move, rename_from.is_some()) {
            (true, true) => crate::fl!("cmd-edit-move-as"),
            (false, true) => crate::fl!("cmd-edit-copy-as"),
            (true, false) => crate::fl!("toolbar-move"),
            (false, false) => crate::fl!("toolbar-copy"),
        };
        let dialog_service = ctx.dialog_service.clone();
        // Resolve the transfer's behavior from the settings only once. It is a struct of values
        // only, so carrying it across the modal leaves no borrow behind.
        let mut policy = super::transfer_policy(state);

        // --- 2. While modal: zero borrows ---
        let answer = dialog_service
            .show_transfer_dest_dialog(
                window,
                &title,
                &current_path,
                policy.unattended,
                rename_from.as_deref(),
                // The verification row is shown for both copy and move. The initial value is the
                // policy resolved from the settings (#1387 / #2621).
                Some(if is_move {
                    TransferVerifyRow::Move(policy.verify_move)
                } else {
                    TransferVerifyRow::Copy(policy.verify)
                }),
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_transfer_dest_dialog failed: {}", e);
                None
            });

        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(crate::presentation::dialogs::file_operation_dialog::TransferDestChoice {
            dest: dest_path_str,
            policy: chosen_policy,
            new_name,
            verify: chosen_verify,
        }) = answer
        else {
            LayoutController::restore_focus(state);
            return;
        };
        // Apply the policy chosen in the dialog to this transfer only (#2017).
        policy.unattended = chosen_policy;
        // Verification is likewise for this transfer only (when there is no row it is `None`, and
        // the policy stays as is).
        if let Some(verify) = chosen_verify {
            if is_move {
                policy.verify_move = verify;
            } else {
                policy.verify = verify;
            }
        }
        // Map the answer of the name field into the item list (#1473). If the spelling cannot be a
        // name, do not submit.
        let typed_name = new_name.clone().unwrap_or_default();
        let Some(sources) = Self::renamed_sources(sources, rename_from.as_deref(), new_name) else {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-invalid-file-name", name = typed_name),
            );
            LayoutController::restore_focus(state);
            return;
        };
        // Alias expansion and the rejection of synthetic views are common to the destination
        // dialogs (#2706).
        let Some(vp) = Self::dest_location_or_warn(state, window, &dest_path_str) else {
            LayoutController::restore_focus(state);
            return;
        };
        let Some(dest_pane) = state.ui.pane_manager.panes.get_mut(dest_pane_index) else {
            log::warn!(
                "destination pane {} is gone during the destination input, so the transfer is not submitted",
                dest_pane_index
            );
            LayoutController::restore_focus(state);
            return;
        };
        let dest_fs_result = dest_pane.active_tab_mut().navigator.resolve_fs(&vp);
        match dest_fs_result {
            Ok(dest_fs) => Self::submit_resolved_transfer(
                state, window, is_move, sources, vp, dest_fs, policy, tag_keys,
            ),
            Err(e) => {
                log::error!("Failed to resolve destination filesystem: {}", e);
                LayoutController::restore_focus(state);
            }
        }
    }

    /// Maps the answer of the name field into the item list (#1473 copy / move under another
    /// name).
    ///
    /// There are 3 rules:
    ///
    /// - There was no name row (`rename_from` is `None`, i.e. a plain `C` / `M`), or it was
    ///   confirmed left empty or with the same name as the source → **a plain copy / move**
    ///   (`dest_name` is not set). Unlike duplicate (#1427), which "does nothing for the same
    ///   name", changing the destination and keeping the name is a legitimate use of copy under
    ///   another name, so it is submitted.
    /// - A spelling that can be a name ([`TransferSource::with_new_name`]) → put on the first
    ///   item.
    /// - A spelling that cannot be a name → `None`. The caller refuses and notifies.
    ///
    /// Empty falls to "keep the source's name" because carrying to the requested place under the
    /// original name is closer to the user's intent than refusing a keystroke that cleared the
    /// name field as "no name" (the same direction as when the destination input field is empty).
    fn renamed_sources(
        mut sources: Vec<TransferSource>,
        rename_from: Option<&str>,
        new_name: Option<String>,
    ) -> Option<Vec<TransferSource>> {
        let Some(rename_from) = rename_from else {
            return Some(sources);
        };
        let Some(new_name) = new_name.filter(|n| !n.is_empty() && n != rename_from) else {
            return Some(sources);
        };
        // `rename_from` is set only with exactly one item (the gatekeeper on the posting side). If
        // it is empty, there is nowhere to map to.
        let first = sources.pop()?;
        let renamed = first.with_new_name(&new_name)?;
        sources.push(renamed);
        Some(sources)
    }

    /// Submits a transfer whose destination has been decided (immediately with two panes, after
    /// the dialog with one pane).
    ///
    /// `policy` is the transfer behavior the caller resolved from the settings. The route that
    /// went through the destination input dialog overwrites `unattended` with the on-the-spot
    /// choice before passing it (#2017), so this passes to
    /// [`submit_transfer_with_policy`](Self::submit_transfer_with_policy) rather than to
    /// [`submit_transfer`](Self::submit_transfer) (a thin wrapper that re-reads the settings).
    #[allow(clippy::too_many_arguments)]
    fn submit_resolved_transfer(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        sources: Vec<TransferSource>,
        dest: VirtualPath,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        policy: super::TransferPolicy,
        tag_keys: TagSourceKeys,
    ) {
        // Lower the destination directory to the FS boundary form (SharePoint = raw URL / Archive =
        // internal_path / ID-based = trailing file_id / others = canonical URL) (unified in #778).
        let target_dir = dest.fs_boundary_path();
        // Exit early when the parent directory of every selected file matches the destination
        // directory and the file system is also the same
        if is_redundant_transfer(&sources, &target_dir, dest_fs.as_ref()) {
            LayoutController::restore_focus(state);
            return;
        }
        // Refuse a destination that cannot be written to (a nested archive, a non-ZIP archive,
        // etc.) before submitting (#1477). If passed through, the job layer's
        // `cross_fs_copy_items` returned it as an error modal with an English internal message
        // (found in verification on a real machine. Both the immediate submission with two panes
        // and the destination input dialog pass through here).
        if !Self::writable_or_warn(state, &dest_fs) {
            return;
        }

        state.ui.current_op_label = Some(OpLabel::new(if is_move {
            crate::fl!("progress-operation-move")
        } else {
            crate::fl!("progress-operation-copy")
        }));
        // Do not drop the restore destination even with descent aggregation (#1984) (#2030).
        // Whether a descended transfer can be made reversible is decided by "whether the
        // per-item restore destination can be derived from `items`", and only the record side
        // (`build_transfer_record`), which holds the results of what was actually carried, can
        // know that — at submission time nothing has been expanded yet.
        let undo_src_dir = Self::selection_src_parent(state);
        Self::submit_transfer_with_policy(
            state,
            is_move,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            policy,
            PasteFollowUp::default(),
        );
        LayoutController::restore_focus(state);
    }

    /// Handles a drop of the internal D&D (#587). Resolves the source selection (active pane /
    /// tree), finds the target directory from the coordinates on the destination view, settles
    /// copy/move by the modifier keys, and merges into `submit_transfer`. Whether it is allowed is
    /// guarded by [`evaluate_drop`].
    ///
    /// The return value is whether something was submitted or applied (applying a reorder or a
    /// tag assignment, submitting a shortcut or a transfer. A transfer sent to a confirmation
    /// dialog is included).
    /// It is used for noting the marks of a manual D&D (#2463) and for the effect that the internal
    /// drop of a virtual drag returns to the drag source.
    pub fn handle_internal_drop(state: &mut WindowState, window: HWND, drop: PendingDrop) -> bool {
        // The source is "the selection that has focus right now" (the same get_selected_items as
        // menu copy/move). But if a spring transition (#902) has occurred, use the source frozen
        // before the transition — the transition rebuilt this pane's listing and selection, so
        // reading now would transfer different files.
        let frozen = state.ui.frozen_drag_source.take();

        // **Resolving the destination comes first.** A reorder inside the pinned section (#1899)
        // is not an FS operation, so there is no need to build the selection's transfer sources (a
        // pin's referent = a real folder) or pass the gatekeeper. Requesting the sources first
        // would make pins whose referent's FS cannot be resolved (a disconnected cloud etc.)
        // impossible to reorder.
        let (dest, dest_fs) = match Self::resolve_drop_target(state, drop.target) {
            Some(ResolvedDrop::PinnedReorder(reorder)) => {
                Self::apply_pinned_reorder(state, reorder);
                LayoutController::restore_focus(state);
                return true;
            }
            // A drop on a tag node (#1770). It is not a transfer, so it passes neither the
            // gatekeeper nor the modifier keys, and derives the keys from the same material as the
            // frozen source (`frozen` has been consumed here).
            Some(ResolvedDrop::TagAssign(tag)) => {
                let keys = Self::drag_tag_keys(state, frozen.as_ref());
                TagController::assign_dropped(state, &tag, &keys);
                LayoutController::restore_focus(state);
                return true;
            }
            Some(ResolvedDrop::Transfer(dest, fs)) => (dest, fs),
            None => return false,
        };

        // In a synthetic listing the source FS can differ per item (#1644). A selection mixed with
        // items that cannot be resolved cannot be a source, so it is silently ignored (in line with
        // this handler's policy of silently dropping anything other than Eligible). The allowed
        // cursor (`drop_effect_at`) uses the same derivation (#1252). Only when there is no
        // freeze are the tags' source keys (#2069) taken too — if frozen, `freeze_drag_source` has
        // already settled them.
        // D&D does not report a resolution failure — whether it is allowed is shown by the cursor
        // (`drop_effect_at`), and the submitting side's policy is to silently drop anything other
        // than Eligible (outside the scope of the merge point #2115).
        let (sources, live_tag_keys) = match &frozen {
            Some(f) => (f.sources.clone(), TagSourceKeys::default()),
            None => {
                match Self::selection_transfer_sources_scoped_with_tag_keys(
                    state,
                    TransferPlacement::Flat,
                )
                .ok()
                {
                    Some((s, k)) => (Some(s), k),
                    None => (None, TagSourceKeys::default()),
                }
            }
        };
        let Some(sources) = sources.filter(|s| !s.is_empty()) else {
            LayoutController::restore_focus(state);
            return false;
        };

        let target_dir = dest.fs_boundary_path();

        // Ctrl+Shift = shortcut creation (#590). A route separate from copy/move.
        if drop.effect == DropEffectKind::Link {
            let submitted = Self::link_sources_eligible(state, &sources, dest_fs.as_ref()) && {
                let (paths, names) = unzip_sources(&sources);
                Self::handle_shortcut_drop(state, paths, names, target_dir, dest_fs)
            };
            LayoutController::restore_focus(state);
            return submitted;
        }

        // A root (a drive / a cloud service root / a section heading) cannot be the source of
        // copy/move (#1164). Put this **after the Link branch** — a `.lnk` can point at a root (a
        // shortcut to `C:\` can be made in Explorer too), so rejecting earlier would make nothing
        // happen even though `drop_effect_at` allows Link. It is the same gatekeeper as
        // `handle_transfer_paths`, but this handler's policy is to silently drop anything other
        // than Eligible, so no dialog is shown (the cursor has already shown whether it is
        // allowed).
        if frozen
            .as_ref()
            .map_or_else(|| Self::selection_contains_root(state), |f| f.contains_root)
        {
            LayoutController::restore_focus(state);
            return false;
        }

        // The root of a synced folder cannot be moved (#2440). The move effect is silently dropped
        // (the cursor has already shown it as not allowed via `drop_effect_at`), and the default
        // effect becomes copy.
        let synced = frozen
            .as_ref()
            .map_or_else(|| Self::synced_root_selection(state), |f| f.synced_roots);
        if synced && drop.effect == DropEffectKind::Move {
            LayoutController::restore_focus(state);
            return false;
        }
        let same_fs = all_same_filesystem(&sources, dest_fs.as_ref());
        let is_move = match drop.effect {
            DropEffectKind::Copy => false,
            DropEffectKind::Move => true,
            DropEffectKind::Link => return false, // Already branched above.
            DropEffectKind::Default if synced => false,
            // Default: move for the same volume (drive), copy for a different volume (following
            // Explorer).
            DropEffectKind::Default => default_is_move(
                same_fs,
                sources.iter().map(|s| s.path.as_path()),
                &target_dir,
            ),
        };

        // Submit only Eligible. Redundant / DestReadOnly / IntoSelfOrChild are silently ignored
        // (the highlight has already shown whether it is allowed).
        let mut submitted = false;
        if evaluate_drop(is_move, &sources, &target_dir, dest_fs.as_ref())
            == DropEligibility::Eligible
        {
            state.ui.current_op_label = Some(OpLabel::new(if is_move {
                crate::fl!("progress-operation-move")
            } else {
                crate::fl!("progress-operation-copy")
            }));
            let (undo_src_dir, tag_keys) = match &frozen {
                Some(f) => (f.src_parent.clone(), f.transfer_tag_keys.clone()),
                None => (Self::selection_src_parent(state), live_tag_keys),
            };
            // **A `None` from `submit_transfer` does not mean "not accepted".** A pre-operation
            // confirmation (#1484), a lift, and a transfer with a mask post a confirmation dialog
            // and return `None`, and are submitted later if approved. Returning false here would
            // tell the drag source of a virtual drag `NONE` (not accepted) even though the
            // transfer runs, and the noted marks would also be canceled. Count it as accepted once
            // it has proceeded to submission. Over-reporting happens when the user cancels in the
            // confirmation dialog (the note is updated as specified, and COPY is returned to the
            // virtual drag's source — the source is not erased by an internal drop, so there is no
            // harm) and in the refusal where the mask points at itself (already notified by a
            // toast); in both cases only the note remains.
            let _ = Self::submit_transfer(
                state,
                is_move,
                sources,
                dest,
                dest_fs,
                window,
                undo_src_dir,
                tag_keys,
                PasteFollowUp::default(),
            );
            submitted = true;
        }
        LayoutController::restore_focus(state);
        submitted
    }

    /// Shortcut (`.lnk`) creation drop (#590). For each link target, decides a unique `.lnk` path
    /// in the destination directory, submits `request_create_shortcuts`, and also records the Undo
    /// (deleting the created items).
    fn handle_shortcut_drop(
        state: &mut WindowState,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        target_dir: PathBuf,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> bool {
        let targets: Vec<(PathBuf, String)> = paths.into_iter().zip(names).collect();
        let items = Self::plan_shortcuts(dest_fs.as_ref(), &target_dir, &targets);
        Self::submit_shortcuts(state, items, dest_fs)
    }

    /// Submits the creation plan `items` (`(link target, .lnk full path)`) to a job, and also
    /// records the Undo (deleting the created items) (#590, #882). Does nothing if empty. The
    /// common later stage of the drop (#590) and the command (#882).
    /// The return value is whether it was submitted (`items` non-empty = true; whether the job
    /// submission itself succeeded is not looked at).
    fn submit_shortcuts(
        state: &mut WindowState,
        items: Vec<(PathBuf, PathBuf)>,
        dest_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> bool {
        if items.is_empty() {
            return false;
        }
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-shortcut")));
        let record = OperationRecord::Shortcut {
            fs: dest_fs,
            items: items.clone(),
        };
        Self::with_job_manager_recorded(state, Some(record), |jm| {
            jm.request_create_shortcuts(items)
        });
        true
    }

    /// From the selected items `targets` (`(link target, display name)`), builds the creation plan
    /// `(link target, .lnk full path)` of the `.lnk` files to create directly under `dir` (#590,
    /// #882).
    ///
    /// The created paths are made unique and settled **before submission** (so that Undo can
    /// identify the created items, the same policy as #541). `..` is the current directory's
    /// parent itself, so it is not a creation target. Only a local real path (an absolute path)
    /// can be a link target, and a cloud synthetic path (`gdrive://{id}` etc.) is dropped
    /// (`IShellLinkW::SetPath` accepts only local physical paths).
    fn plan_shortcuts(
        fs: &dyn crate::domain::FileSystem,
        dir: &std::path::Path,
        targets: &[(PathBuf, String)],
    ) -> Vec<(PathBuf, PathBuf)> {
        let mut items: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(targets.len());
        let mut taken: Vec<PathBuf> = Vec::new();
        for (src, name) in targets.iter().filter(|(p, n)| n != ".." && p.is_absolute()) {
            let lnk = Self::unique_shortcut_path(fs, dir, name, &taken);
            taken.push(lnk.clone());
            items.push((src.clone(), lnk));
        }
        items
    }

    /// Whether the current location of `pane_index` can be a destination for "writing to a local
    /// real folder" (shortcut creation of #882, template creation of #884).
    ///
    /// `VirtualPath::Physical` alone is not enough. Pseudo roots (`drives://` / `pinned://` /
    /// `onedrive-root://` etc.) are also represented as `Physical`, so it also checks **whether the
    /// FS is the local real FS itself**. The Recycle Bin (`VirtualPath::Shell`) shares the local
    /// FS, so it is excluded by the path kind.
    ///
    /// The command's enablement condition (`CommandContext::local_dest`), the listing in the
    /// context menu, and the final judgment at execution time share this one place. If they were
    /// split, "shown in the menu but a warning when pressed" would show up out of sync.
    pub(crate) fn local_physical_dest_ok(state: &WindowState, pane_index: usize) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        is_local_physical_dest(
            pane.get_current_path(),
            &pane.get_current_fs(),
            state.services.file_system.as_ref(),
        )
    }

    /// Whether **the items listed** in `pane_index` have an OS path that can be handed to an
    /// external process (#1278, launching the registered viewer with `V`).
    ///
    /// **Choose it as a pair with** [`local_physical_dest_ok`](Self::local_physical_dest_ok).
    /// That one asks "can the current location be a write destination", for commands whose
    /// target is the current folder itself (#877 terminal / #882 `.lnk` creation / #884 template
    /// creation). This one asks "can the listing's items be handed outside as they are", for
    /// commands whose target is the focused row.
    ///
    /// Mixing them up makes them disagree on search results (`search://`). The current location is
    /// a search location with no real entity, so it cannot be a destination, but the items are
    /// real local files, so they can be handed over. The decision is delegated to
    /// [`is_same_shell_backend`], which lets the delegate FS (search) through while dropping the
    /// Recycle Bin, clouds, archives and pseudo file systems.
    pub(crate) fn local_physical_source_ok(state: &WindowState, pane_index: usize) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        is_same_shell_backend(
            pane.get_current_fs().as_ref(),
            state.services.file_system.as_ref(),
        )
    }

    /// Creates shortcuts (`.lnk`) to the selected items in the current folder (#882).
    ///
    /// The destination is the active pane's current location, and it merges into the same job and
    /// the same naming rule as the Ctrl+Shift drop (#590) (`<original name> - Shortcut.lnk`,
    /// with a serial number on conflict). Therefore Undo / Redo work exactly the same as for the
    /// drop version.
    ///
    /// It cannot be created unless the current location is a local physical folder (a `.lnk` is a
    /// shell mechanism that points at a local path). The command is already grayed out by the
    /// registry's `local_dest`, but the pane can change after the menu is opened, so it is judged
    /// here too and answered with a toast.
    pub fn handle_create_shortcuts(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_idx = state.ui.pane_manager.active_pane_index();
        let dest_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();
        let dest_dir = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .fs_boundary_path();

        // If the target is empty, return as a no-op without falling to the "local only" warning
        // (#1274). A state where the cursor is merely on `..` is the ordinary case where the
        // central filter empties the target, and letting it flow through would notify the wrong
        // reason, "cannot be created here", even though the user is in a local folder.
        let targets = Self::get_selected_items(state);
        if targets.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // If the target is non-local (cloud / archive / pseudo file system), `plan_shortcuts`
        // returns empty. Together with an unusable destination, answer with the same "local only"
        // warning.
        let items = if Self::local_physical_dest_ok(state, active_idx) {
            Self::plan_shortcuts(dest_fs.as_ref(), &dest_dir, &targets)
        } else {
            Vec::new()
        };
        if items.is_empty() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-shortcut-local-only"
                )));
            }
            return;
        }

        // After the re-enumeration on completion, the cursor stays on the original item (the
        // restoration of #1049 takes the real path as the first candidate, and the link target
        // has not disappeared). No mechanism to move it to the created item (`select_after_op`) is
        // added — "the copy source stays selected", which also matches Explorer.
        Self::submit_shortcuts(state, items, dest_fs);
    }

    /// Entry point of link (symbolic link / hard link / junction) creation (#1342).
    ///
    /// Built as a variant of copy ([`Self::handle_transfer_paths`]) — the target is taken the same
    /// way as the selection (the exclusion of `..` lives in the single place
    /// `Pane::get_selected_file_items`), and the initial destination is the opposite pane (itself
    /// when there is one pane). There are two differences:
    ///
    /// - **The destination input dialog is always shown.** It has to ask for the kind (symbolic /
    ///   hard or junction) and whether the path is relative, so it does not follow
    ///   `ask_transfer_destination`.
    /// - **The source is only local real entities.** A link is a mechanism that points at an OS
    ///   path, so an item of a cloud / archive / pseudo file system cannot be a source. Reject
    ///   here and answer with a toast — it is better to learn the reason right after pressing
    ///   than to be refused after the dialog is opened. The local check on the destination side
    ///   comes after receiving the input ([`Self::open_create_links`]).
    ///
    /// It is a separate entry from shortcuts ([`Self::handle_create_shortcuts`], #882) because that
    /// one does not ask for a destination ("a `.lnk` directly under the current location, with the
    /// name made unique automatically"). A link is placed under the same name as the source, so
    /// creating it in the current location would always conflict.
    pub fn handle_create_links(state: &mut WindowState, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let active_index = state.ui.pane_manager.active_pane_index();
        // If the selection is empty, return silently (do not turn the ordinary case of the cursor
        // merely being on `..` into a warning, #1274).
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        // A root can be a link target (a junction to a drive can be made in Explorer too), but it
        // has no name, so "place it under the same name as the source" does not hold. Refuse with
        // the same gatekeeper as transfers.
        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-transferable"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        let sources = match Self::selection_transfer_sources(state, TransferPlacement::Flat) {
            Ok(sources) => sources,
            Err(failure) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
        };
        // Every source must be a local real path. The judgment looks at both identity with the
        // app's local FS (the delegate search FS passes too) and the shape of an absolute path —
        // `is_absolute()` alone lets a pseudo root's `Physical` through, and FS identity alone
        // lets the Recycle Bin's shell path through.
        let all_local = sources.iter().all(|src| {
            src.path.is_absolute()
                && is_same_filesystem(src.fs.as_ref(), state.services.file_system.as_ref())
        });
        if !all_local {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-link-local-only")));
            }
            LayoutController::restore_focus(state);
            return;
        }

        let dual = state.ui.pane_manager.panes.len() > 1;
        let target_index = if !dual {
            active_index
        } else if active_index == 0 {
            1
        } else {
            0
        };
        // Fix the initial value at the moment of the key press (another key can be processed first
        // between post and delivery. The reason is the same as at the posting site in
        // `handle_transfer_paths`).
        let initial = state.ui.pane_manager.panes[target_index]
            .get_current_path()
            .to_input_default();
        // **Post and open** (#1942) — this is a context holding `&mut WindowState`.
        Self::post_modal(
            window,
            ModalDialogKind::CreateLinks {
                dest_pane_index: target_index,
                initial,
                sources,
            },
        );
    }

    /// Asks for the link-creation destination and submits (the delivery target of
    /// [`ModalDialogKind::CreateLinks`], #1342).
    ///
    /// The borrow has 3 segments (the same shape as [`Self::open_transfer_destination`]). Most of
    /// the gatekeeping was done in [`Self::handle_create_links`], and what remains here is only the
    /// judgment of the **destination** — that it is not a synthetic view, that the destination FS
    /// can create links (`supports_link_creation`), and that it is the same FS as the source. If
    /// any of these fails, answer with the same "local only" toast as the entry.
    ///
    /// The conflict policy (unattended mode, tolerance) resolves and passes the same
    /// [`TransferPolicy`](super::TransferPolicy) as transfers, only once. The dialog shows no
    /// conflict combo (the 2 rows for the kind suffice), so the setting's value takes effect as is.
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_create_links(
        window: HWND,
        dest_pane_index: usize,
        initial: String,
        sources: Vec<TransferSource>,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;

        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if state.ui.pane_manager.panes.get(dest_pane_index).is_none() {
            log::warn!(
                "destination pane {} is gone since posting, so the link-creation destination input is not opened",
                dest_pane_index
            );
            LayoutController::restore_focus(state);
            return;
        }
        let ctx = OperationContext::from_state(state);
        let title = crate::fl!("cmd-create-link");
        let dialog_service = ctx.dialog_service.clone();
        let policy = super::transfer_policy(state);

        // --- 2. While modal: zero borrows ---
        let answer = dialog_service
            .show_create_link_dialog(
                window,
                &title,
                &initial,
                crate::domain::link::LinkMode::Symbolic { relative: false },
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_create_link_dialog failed: {}", e);
                None
            });

        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice {
            dest: dest_path_str,
            mode,
        }) = answer
        else {
            LayoutController::restore_focus(state);
            return;
        };
        // Alias expansion and the rejection of synthetic views are common to the destination
        // dialogs (#2706).
        let Some(vp) = Self::dest_location_or_warn(state, window, &dest_path_str) else {
            LayoutController::restore_focus(state);
            return;
        };
        let Some(dest_pane) = state.ui.pane_manager.panes.get_mut(dest_pane_index) else {
            log::warn!(
                "destination pane {} is gone during the destination input, so the link creation is not submitted",
                dest_pane_index
            );
            LayoutController::restore_focus(state);
            return;
        };
        let dest_fs = match dest_pane.active_tab_mut().navigator.resolve_fs(&vp) {
            Ok(fs) => fs,
            Err(e) => {
                log::error!("Failed to resolve link destination filesystem: {}", e);
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("error-title-default"),
                    &crate::fl!("error-source-fs-unavailable"),
                );
                LayoutController::restore_focus(state);
                return;
            }
        };
        // The destination must be an FS that can create links and the same FS as the source (a
        // hard link needs the same volume, and symbolic links / junctions can also connect only
        // OS paths to each other).
        let dest_ok = dest_fs
            .as_writable()
            .is_some_and(|w| w.supports_link_creation())
            && sources
                .iter()
                .all(|src| is_same_filesystem(src.fs.as_ref(), dest_fs.as_ref()));
        if !dest_ok {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-link-local-only")));
            }
            LayoutController::restore_focus(state);
            return;
        }
        let dest_dir = vp.fs_boundary_path();
        let names: Vec<String> = sources.iter().map(|s| s.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-link"))
                .with_target(summarize_targets(&names, Some(&vp.address_bar_path()))),
        );
        // The Undo record is settled by the results of the completion notification (the real paths
        // of the links that could be created) (`ForwardLink`).
        let pending = PendingLink {
            fs: dest_fs.clone(),
            dest_dir: dest_dir.clone(),
            mode,
        };
        Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardLink(pending)),
            |jm| {
                jm.request_create_links(
                    sources,
                    dest_dir,
                    dest_fs,
                    mode,
                    policy.unattended,
                    policy.timestamp_tolerance,
                )
            },
        );
        LayoutController::restore_focus(state);
    }

    /// Decides the full path of a shortcut `.lnk` that does not conflict in the destination
    /// directory. The base follows Explorer: "`<original name> - Shortcut.lnk`" (the original
    /// extension is kept in the name). If it conflicts with an existing one or within the same
    /// operation, " (2)", " (3)", … is appended. `taken` is what has already been settled in the
    /// same operation.
    fn unique_shortcut_path(
        fs: &dyn crate::domain::FileSystem,
        dir: &std::path::Path,
        name: &str,
        taken: &[PathBuf],
    ) -> PathBuf {
        let suffix = crate::fl!("shortcut-name-suffix");
        let base = format!("{name}{suffix}");
        let mut candidate = dir.join(format!("{base}.lnk"));
        let mut n = 2;
        while taken.contains(&candidate) || fs.exists(&candidate) {
            candidate = dir.join(format!("{base} ({n}).lnk"));
            n += 1;
        }
        candidate
    }

    /// The drop-time menu for a right-button drag (#590). Shows copy / move / create shortcut /
    /// cancel at `(screen_x, screen_y)` and returns the chosen effect (`None` if canceled or
    /// closed). Items that `items` says cannot be chosen (an effect the drag source does not
    /// allow, or ineligible for a shortcut, #2447) are shown disabled.
    pub fn show_drop_menu(
        window: HWND,
        screen_x: i32,
        screen_y: i32,
        items: DropMenuItems,
        style: Option<crate::presentation::components::popup_menu::MenuPopupStyle>,
    ) -> Option<DropEffectKind> {
        use crate::presentation::components::menu_builder::MenuBuilder;
        const ID_COPY: usize = 1;
        const ID_MOVE: usize = 2;
        const ID_LINK: usize = 3;
        const ID_CANCEL: usize = 4;

        let mut builder = MenuBuilder::new_popup().ok()?;
        // If the theme could not be obtained, show the standard menu as is (`WindowState` is
        // already gone, i.e. a drop in the middle of destruction). Only the look falls back to the
        // OS standard; the choices and the behavior do not change.
        if let Some(style) = style {
            builder = builder.with_style(style);
        }
        for (id, enabled, label) in [
            (ID_COPY, items.copy, crate::fl!("drag-menu-copy")),
            (ID_MOVE, items.move_, crate::fl!("drag-menu-move")),
            (ID_LINK, items.link, crate::fl!("drag-menu-shortcut")),
        ] {
            builder = if enabled {
                builder.add_item(id, &label)
            } else {
                builder.add_disabled_item(id, &label)
            };
        }
        let builder = builder
            .add_separator()
            .add_item(ID_CANCEL, &crate::fl!("drag-menu-cancel"));

        // A popup is a modal loop, so opening it goes through `popup_host` (#1725). This function
        // does not take `WindowState` as an argument, and the caller (`external_drop_target`) also
        // calls it after closing the `with_state` closure — not a single borrow is alive.
        let cmd = unsafe {
            crate::presentation::windows::window_state::popup_host::open(
                builder,
                window,
                (screen_x, screen_y),
            )
        };
        match cmd {
            ID_COPY => Some(DropEffectKind::Copy),
            ID_MOVE => Some(DropEffectKind::Move),
            ID_LINK => Some(DropEffectKind::Link),
            _ => None,
        }
    }

    /// Freezes the drag source just before a spring transition (#902). Does nothing if already
    /// frozen (so that consecutive springs do not overwrite it with the selection **after the
    /// transition** — the freeze happens once per drag).
    ///
    /// What is frozen is the whole set of material that `drop_effect_at` /
    /// `handle_internal_drop` derive from the selection, and each value is evaluated with exactly
    /// the same expression as when there is no freeze. Drags derived from `CF_HDROP` (local and
    /// external) do not read these, so freezing has no effect on them.
    pub fn freeze_drag_source(state: &mut WindowState) {
        if state.ui.frozen_drag_source.is_some() {
            return;
        }
        // D&D does not report a resolution failure — the policy is that the cursor
        // (`drop_effect_at`) shows whether it is allowed (outside the scope of the merge point
        // #2115).
        let sources_and_keys =
            Self::selection_transfer_sources_scoped_with_tag_keys(state, TransferPlacement::Flat)
                .ok();
        // If the selection is empty, do not freeze (as when not freezing, the drop side reads the
        // selection and ends in a no-op).
        if sources_and_keys.as_ref().is_some_and(|(s, _)| s.is_empty()) {
            return;
        }
        let (sources, transfer_tag_keys) = match sources_and_keys {
            Some((s, k)) => (Some(s), k),
            None => (None, TagSourceKeys::default()),
        };
        state.ui.frozen_drag_source = Some(FrozenDragSource {
            sources,
            contains_root: Self::selection_contains_root(state),
            synced_roots: Self::synced_root_selection(state),
            src_parent: Self::selection_src_parent(state),
            transfer_tag_keys,
            tag_keys: TagController::drag_source_keys(state),
        });
    }

    /// Discards the frozen drag source (#902). **Always call it at the start of a drag** — this is
    /// the only convention that guarantees a freeze never crosses a drag boundary, and it also
    /// absorbs the misses of drags that ended without reaching a drop (Esc, capture loss, release
    /// outside the view).
    pub fn clear_drag_source(state: &mut WindowState) {
        state.ui.frozen_drag_source = None;
    }

    /// For linking the cursor to whether the internal D&D (#587) is allowed. From the coordinates
    /// on the target view and the source selection, determines the drop effect that would
    /// actually be submitted (without submitting). Returns `Some(Copy/Move)` if `evaluate_drop`
    /// allows it, and `None` if not (target unresolvable, read-only destination, move onto itself
    /// or a child, redundant no-op).
    pub fn drop_effect_at(
        state: &mut WindowState,
        target: DropDestination,
        ctrl: bool,
        shift: bool,
    ) -> Option<DropEffectKind> {
        // **Resolving the destination comes first** (the same order as `handle_internal_drop`). A
        // reorder inside the pinned section (#1899) is not a transfer, so it passes neither the
        // source derivation nor the gatekeeper and the cursor is move. A tag node (#1770) is not
        // a transfer either, and is Link (the link icon) if even one key can be derived. The
        // modifier keys are not looked at — Ctrl / Shift have no meaning for something that is
        // neither copy nor move.
        let (dest, dest_fs) = match Self::resolve_drop_target(state, target)? {
            ResolvedDrop::PinnedReorder(_) => return Some(DropEffectKind::Move),
            ResolvedDrop::TagAssign(_) => {
                let frozen = state.ui.frozen_drag_source.clone();
                return (!Self::drag_tag_keys(state, frozen.as_ref()).is_empty())
                    .then_some(DropEffectKind::Link);
            }
            ResolvedDrop::Transfer(dest, fs) => (dest, fs),
        };

        // After a spring transition (#902), judge with the frozen source (the same reason and the
        // same material as `handle_internal_drop`. Reading the raw selection here would make the
        // cursor's allowed display and what is actually submitted disagree).
        let frozen = state.ui.frozen_drag_source.clone();
        // The source uses **exactly the same derivation as the submission
        // (`handle_internal_drop`)** (#1252). Reading the active pane's current FS directly here
        // would look at the read-only section pseudo file system in a synthetic listing
        // (`pinned://`) (`selection_transfer_sources` resolves the real FS per item), leading to a
        // disagreement where the cursor disallows move yet the submission goes through. A
        // selection that cannot be resolved is also rejected on the submitting side, so it is not
        // allowed. It is also placed **before the Link branch** to align with the submitting side.
        // For D&D the cursor only shows whether it is allowed and does not report a resolution
        // failure (outside the scope of the merge point #2115).
        let sources = match &frozen {
            Some(f) => f.sources.clone(),
            None => Self::selection_transfer_sources(state, TransferPlacement::Flat).ok(),
        };
        let sources = sources.filter(|s| !s.is_empty())?;

        let target_dir = dest.fs_boundary_path();

        // Ctrl+Shift = shortcut creation (#590). Link only when the link target and the destination
        // are both local and the destination is writable, otherwise None (it does not fall back to
        // copy/move).
        if ctrl && shift {
            return Self::link_sources_eligible(state, &sources, dest_fs.as_ref())
                .then_some(DropEffectKind::Link);
        }

        // A root cannot be the source of copy/move (#1164). `handle_internal_drop` rejects it right
        // before submission, so unless the cursor's allowed state is also made not allowed under
        // the same condition, it becomes "no reaction after an allowed cursor". Link (the branch
        // above) is excluded — a `.lnk` can point at a root.
        if frozen
            .as_ref()
            .map_or_else(|| Self::selection_contains_root(state), |f| f.contains_root)
        {
            return None;
        }

        // The root of a synced folder cannot be moved (#2440). Shift (move) is not allowed, and the
        // default is copy. `handle_internal_drop` follows the same rule, so the cursor's allowed
        // state and the submission do not disagree.
        let synced = frozen
            .as_ref()
            .map_or_else(|| Self::synced_root_selection(state), |f| f.synced_roots);
        let same_fs = all_same_filesystem(&sources, dest_fs.as_ref());
        let is_move = if ctrl {
            false
        } else if shift {
            if synced {
                return None;
            }
            true
        } else if synced {
            false
        } else {
            default_is_move(
                same_fs,
                sources.iter().map(|s| s.path.as_path()),
                &target_dir,
            )
        };

        match evaluate_drop(is_move, &sources, &target_dir, dest_fs.as_ref()) {
            DropEligibility::Eligible => Some(if is_move {
                DropEffectKind::Move
            } else {
                DropEffectKind::Copy
            }),
            _ => None,
        }
    }

    /// Whether shortcut creation (Link, #590) is possible. Only when the link target (`src_fs`)
    /// and the destination (`dest_fs`) are both local (the shared local FS) and the destination is
    /// writable, because a `.lnk` is for physical paths only.
    fn link_eligible(
        state: &WindowState,
        src_fs: &dyn crate::domain::FileSystem,
        dest_fs: &dyn crate::domain::FileSystem,
    ) -> bool {
        let local = state.services.file_system.as_ref();
        is_same_filesystem(src_fs, local)
            && is_same_filesystem(dest_fs, local)
            && dest_fs.as_writable().is_some()
    }

    /// [`Self::link_eligible`] for a selection whose items each have their own source FS (#1644).
    ///
    /// A `.lnk` can point only at a local physical path, so it cannot be created unless **all
    /// items** are local. In a synthetic listing local pins and cloud pins can be mixed, so a
    /// single representative cannot answer.
    fn link_sources_eligible(
        state: &WindowState,
        sources: &[TransferSource],
        dest_fs: &dyn crate::domain::FileSystem,
    ) -> bool {
        !sources.is_empty()
            && sources
                .iter()
                .all(|s| Self::link_eligible(state, s.fs.as_ref(), dest_fs))
    }

    /// Ties the cursor's allowed/denied state to an external (Explorer, etc.) → NextFiler drop
    /// (#588). `paths` is the set of local paths obtained from `CF_HDROP`. Decides the effect that
    /// would be submitted (does not submit anything). The source FS is the shared local FS
    /// (`state.services.file_system`). If the destination is local it is the same FS and the
    /// volumes are compared; if the destination is a cloud or similar it is a cross-FS copy to a
    /// different FS.
    pub fn external_drop_effect_at(
        state: &mut WindowState,
        target: DropDestination,
        ctrl: bool,
        shift: bool,
        paths: &[PathBuf],
    ) -> Option<DropEffectKind> {
        if paths.is_empty() {
            return None;
        }
        // Dragging a local pin is `CF_HDROP`, so it comes here (#1899). Whether it is a reorder is
        // decided by the arming at the drag start point, not by the contents of `paths`.
        // A tag node (#1770) gets Link because every entry of `paths` is a local physical path,
        // i.e. a key can be derived. A drag of local files that originated from this instance is
        // also OLE, so it comes here as well.
        let (dest, dest_fs) = match Self::resolve_drop_target(state, target)? {
            ResolvedDrop::PinnedReorder(_) => return Some(DropEffectKind::Move),
            ResolvedDrop::TagAssign(_) => {
                return (!Self::external_tag_keys(paths).is_empty())
                    .then_some(DropEffectKind::Link);
            }
            ResolvedDrop::Transfer(dest, fs) => (dest, fs),
        };
        let target_dir = dest.fs_boundary_path();
        let src_fs = state.services.file_system.clone();

        // Ctrl+Shift = create a shortcut (#590). An external source is always local (CF_HDROP), so
        // Link if the destination is locally writable.
        if ctrl && shift {
            return Self::link_eligible(state, src_fs.as_ref(), dest_fs.as_ref())
                .then_some(DropEffectKind::Link);
        }

        // All items of an external source are local (`CF_HDROP`), so build them as a list of items
        // on the same FS.
        let sources = TransferSource::all_from(paths.to_vec(), Vec::new(), &src_fs);
        let same_fs = is_same_filesystem(src_fs.as_ref(), dest_fs.as_ref());
        let is_move = if ctrl {
            false
        } else if shift {
            true
        } else {
            default_is_move(same_fs, paths.iter().map(|p| p.as_path()), &target_dir)
        };

        match evaluate_drop(is_move, &sources, &target_dir, dest_fs.as_ref()) {
            DropEligibility::Eligible => Some(if is_move {
                DropEffectKind::Move
            } else {
                DropEffectKind::Copy
            }),
            _ => None,
        }
    }

    /// Handles an external (Explorer, etc.) → NextFiler drop (#588). `paths` is the set of local
    /// paths from `CF_HDROP`. Resolves the target directory from the coordinates on the
    /// destination view, fixes copy/move by the modifier keys, and submits. Returns `true` if
    /// something was submitted.
    ///
    /// Even for a move, the NextFiler-side job performs copy+delete asynchronously, so deleting
    /// the drop source is this side's responsibility. The caller (IDropTarget::Drop) returns
    /// `DROPEFFECT_COPY` to the source to prevent a double deletion (a conflict between the source
    /// app's own deletion and this job's deletion).
    ///
    /// # The only path that does not post its confirmation (#1957)
    ///
    /// On the other paths the pre-operation confirmation (#1484) is opened by posting
    /// [`ModalDialogKind::TransferConfirm`], but **this path alone waits synchronously**. The
    /// return value of `IDropTarget::Drop` becomes the `DROPEFFECT` handed straight back to the
    /// drag source, so if it posted and returned, it would later execute an operation it had
    /// answered "not accepted" for — if the drag source sees the rejection and cleans up its
    /// temporary data, or the user thinks it vanished and drags again, the source disappears or
    /// the job is submitted twice.
    ///
    /// It can wait synchronously because **this function is not inside the `wnd_proc` borrow**.
    /// `Drop` is a COM call, and the caller's `with_state` creates the `&mut WindowState` on the
    /// spot. So if the borrow is split into 3 segments, it does not overlap a `wnd_proc` that
    /// re-enters during `MessageBoxW` (the same shape as `popup_host`; that is why this function
    /// takes `window` rather than `state`).
    ///
    /// **A drag that originated from this instance also comes here.** If the selection is all
    /// local physical paths, `item_list_view::dnd::run_external_drag` raises a shell-made
    /// `IDataObject` with `CF_HDROP`, so even when dropped on the opposite pane or the tree, what
    /// receives it is `ExternalDropTarget::Drop` — that is, "external" refers not to the source
    /// but to the **way it is carried (OLE)**. The borrow is not alive in that case either: the
    /// side that starts the drag (the list's `wnd_proc`) closes the borrow with
    /// `with_window_state` before calling `SHDoDragDrop`. Only the manual-fallback internal D&D
    /// and the own virtual drag (cloud / archive) go to the posting route
    /// (`handle_internal_drop`).
    ///
    /// The gatekeeper's predicate and wording are shared with the merge point
    /// ([`Self::transfer_needs_confirm`] / [`Self::transfer_confirm_text`]), so how the setting is
    /// read never diverges between routes.
    ///
    /// [`ModalDialogKind::TransferConfirm`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TransferConfirm
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub unsafe fn handle_external_drop(
        window: HWND,
        paths: Vec<PathBuf>,
        target: DropDestination,
        ctrl: bool,
        shift: bool,
    ) -> bool {
        // --- 1. Before opening: pass the gatekeeper with the borrow held and fix the material
        // to submit ---
        let plan = match unsafe { popup_host::state_of(window) } {
            Some(state) => Self::plan_external_drop(state, window, paths, target, ctrl, shift),
            None => return false,
        };
        let plan = match plan {
            ExternalDropPlan::Handled(accepted) => return accepted,
            ExternalDropPlan::Transfer(plan) => plan,
        };
        // --- 2. During the modal: zero borrows ---
        if let Some(dialog_service) = &plan.confirm_with {
            let (title, message) =
                Self::transfer_confirm_text(plan.is_move, &plan.sources, &plan.dest);
            if !dialog_service.show_confirm_dialog(Some(window), &title, &message) {
                return false;
            }
        }
        // --- 3. After closing: re-take the borrow and submit ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return false;
        };
        state.ui.current_op_label = Some(OpLabel::new(if plan.is_move {
            crate::fl!("progress-operation-move")
        } else {
            crate::fl!("progress-operation-copy")
        }));
        // **Return whether the submission succeeded.** The return value becomes the effect that
        // `IDropTarget::Drop` returns to the drag source (true is `DROPEFFECT_COPY` = accepted,
        // false is `DROPEFFECT_NONE`). Returning `true` when not a single job was submitted tells
        // the drag source that "the copy was established".
        // All items of an external source are local physical paths (`CF_HDROP`). They do not pass
        // through a listing, so have the item path itself read as the location. **Build this
        // before `plan.sources` is moved.**
        let tag_keys = crate::application::tag_follow::source_keys_of(
            None,
            plan.sources
                .iter()
                .map(|s| (&s.fs, s.path.as_path(), s.name.as_str())),
        );
        let submitted = Self::submit_confirmed_transfer(
            state,
            plan.is_move,
            plan.sources,
            plan.dest,
            plan.dest_fs,
            window,
            plan.undo_src_dir,
            tag_keys,
            plan.policy,
            PasteFollowUp::default(),
        )
        .is_some();
        LayoutController::restore_focus(state);
        submitted
    }

    /// Passes the external drop through the gatekeeper and fixes the material to submit (segment 1
    /// of [`Self::handle_external_drop`]).
    ///
    /// **Whatever ends before the confirmation is finished here** (reorder, shortcut creation,
    /// ineligible). Only what remains proceeds to the confirmation and submission.
    fn plan_external_drop(
        state: &mut WindowState,
        window: HWND,
        paths: Vec<PathBuf>,
        target: DropDestination,
        ctrl: bool,
        shift: bool,
    ) -> ExternalDropPlan {
        if paths.is_empty() {
            return ExternalDropPlan::Handled(false);
        }
        // If a local pin's drag (`CF_HDROP`) is released inside the pinned section, it is a reorder
        // (#1899). Returning `true` means "this drop was taken on", and the caller returns
        // `DROPEFFECT_COPY` to the source, i.e. the original folder does not disappear.
        let (dest, dest_fs) = match Self::resolve_drop_target(state, target) {
            Some(ResolvedDrop::PinnedReorder(reorder)) => {
                Self::apply_pinned_reorder(state, reorder);
                // Restore the focus, as every branch that submits a transfer does. If only this
                // one omitted it, the focus after leaving the OLE modal would not be restored
                // only for a reorder.
                LayoutController::restore_focus(state);
                return ExternalDropPlan::Handled(true);
            }
            // A drop onto a tag node (#1770). It returns `true` (= `DROPEFFECT_COPY`), so the
            // dragged source files do not disappear. Whether the assignment succeeded (e.g. it
            // was already attached) is not asked — it means "taken on", the same as returning
            // `true` even at a position where a reorder does not take effect.
            Some(ResolvedDrop::TagAssign(tag)) => {
                let keys = Self::external_tag_keys(&paths);
                if keys.is_empty() {
                    return ExternalDropPlan::Handled(false);
                }
                TagController::assign_dropped(state, &tag, &keys);
                LayoutController::restore_focus(state);
                return ExternalDropPlan::Handled(true);
            }
            Some(ResolvedDrop::Transfer(dest, fs)) => (dest, fs),
            None => return ExternalDropPlan::Handled(false),
        };
        let target_dir = dest.fs_boundary_path();
        let src_fs = state.services.file_system.clone();

        // Ctrl+Shift = create a shortcut (#590). An external source is CF_HDROP (local).
        if ctrl && shift {
            if !Self::link_eligible(state, src_fs.as_ref(), dest_fs.as_ref()) {
                return ExternalDropPlan::Handled(false);
            }
            let names: Vec<String> = paths
                .iter()
                .map(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
                .collect();
            Self::handle_shortcut_drop(state, paths, names, target_dir, dest_fs);
            LayoutController::restore_focus(state);
            return ExternalDropPlan::Handled(true);
        }

        let same_fs = is_same_filesystem(src_fs.as_ref(), dest_fs.as_ref());
        let is_move = if ctrl {
            false
        } else if shift {
            true
        } else {
            default_is_move(same_fs, paths.iter().map(|p| p.as_path()), &target_dir)
        };

        // The Undo restore destination of a move is the parent of the external source (Explorer
        // normally originates from a single folder). It is fixed only when the parents of all
        // sources are the same; with multiple parents (e.g. moving C:\a\x and C:\b\y at the same
        // time) it is None. A move with None is recorded as irreversible, because a Move Undo that
        // restores to a single src_parent would restore some of the items to the wrong parent.
        let undo_src_dir = common_parent(&paths);
        // All items of an external source are local (`CF_HDROP`). The display name can come from
        // the path.
        let sources = TransferSource::all_from(paths, Vec::new(), &src_fs);

        if evaluate_drop(is_move, &sources, &target_dir, dest_fs.as_ref())
            != DropEligibility::Eligible
        {
            return ExternalDropPlan::Handled(false);
        }

        // Take out the `DialogService` only when it has been decided to ask. It is carried in an
        // `Arc` **so that it can be used after the borrow is closed** (segment 2 has zero borrows).
        let confirm_with = Self::transfer_needs_confirm(state, is_move)
            .then(|| state.services.dialog_service.clone());
        // Resolve the policy here, not right before the submission. If the setting were re-read
        // across segment 2, a change made while the confirmation is being answered would take
        // effect within the same operation.
        let policy = super::transfer_policy(state);
        let _ = window;
        ExternalDropPlan::Transfer(Box::new(ExternalDropTransfer {
            is_move,
            sources,
            dest,
            dest_fs,
            undo_src_dir,
            policy,
            confirm_with,
        }))
    }

    /// How to carry a drag started from a listing (#2447).
    ///
    /// The root of a synced folder (a row of the `sync://` listing or the tree's synced node,
    /// #2440) cannot be moved, so the OLE drag starts allowing only copy and link — the drop
    /// target (both Explorer and our own `ExternalDropTarget`) narrows the effect by this
    /// permission. A synced-folder root that cannot be carried by a local path is not sent to the
    /// virtual drag either (under `sync://`, `drag_source_virtual_entries` would break by taking
    /// the section pseudo file system as the source), so it goes through the manual internal D&D
    /// (the gatekeepers are `drop_effect_at` / `handle_internal_drop`).
    pub fn drag_start_plan(state: &WindowState) -> DragStartPlan {
        let synced = Self::synced_root_selection(state);
        match Self::drag_source_local_paths(state) {
            Some(paths) => DragStartPlan::Local {
                paths,
                ok_effects: crate::presentation::itemviews::drag_source::file_drag_ok_effects(
                    !synced,
                ),
            },
            None if synced => DragStartPlan::Manual,
            None => DragStartPlan::Virtual,
        }
    }

    /// The source of a NextFiler → external drag (#589). Returns the set of paths only when the
    /// current selection is **all local physical paths**. `CF_HDROP` presupposes physical paths,
    /// so a non-local FS such as cloud/archive, or a URL-form path (`gdrive://…`), gives `None`
    /// (the caller falls back to the manual internal D&D).
    pub fn drag_source_local_paths(state: &WindowState) -> Option<Vec<PathBuf>> {
        let active_index = state.ui.pane_manager.active_pane_index();
        let src_fs = state.ui.pane_manager.panes[active_index].get_current_fs();
        // A local pin in the pinned:// listing has the absolute path of the real entity, so treat
        // it as a source of local physical paths rather than the current FS (a read-only pseudo
        // file system) (#657 review. A cloud pin is rejected by the absolute-path check below, and
        // on the manual internal D&D side transfer_source_fs silently ignores it).
        let is_pinned_listing = crate::presentation::utils::is_pinned_root(
            state.ui.pane_manager.panes[active_index].get_current_path(),
        );
        // The rows of a Shell listing (except the Recycle Bin) are also real paths (#2408). The
        // current FS is `ShellFileSystem`, so let it through for the same reason. A Recycle Bin
        // row is the internal representation of `$Recycle.Bin`, so do not carry it (the row-side
        // check below).
        let is_shell_listing =
            Self::is_shell_listing(state.ui.pane_manager.panes[active_index].get_current_path());
        // The rows of the sync:// listing are also absolute local paths (the root of the sync
        // client, #2440). Let them through for the same reason. Rejecting a move is the job of the
        // caller's gatekeeper (the cut in `handle_clipboard_transfer`, and D&D).
        let is_synced_listing = crate::presentation::utils::is_synced_root(
            state.ui.pane_manager.panes[active_index].get_current_path(),
        );
        if !is_pinned_listing
            && !is_shell_listing
            && !is_synced_listing
            && !is_same_filesystem(src_fs.as_ref(), state.services.file_system.as_ref())
        {
            return None;
        }
        let items = Self::get_selected_items(state);
        if items.is_empty() || !items.iter().all(|(p, _)| p.is_absolute()) {
            return None;
        }
        // If even one row is the internal representation of the Recycle Bin
        // (`C:\$Recycle.Bin\{SID}\$R…`), do not carry it (#2408). The spelling of the current
        // location cannot decide it fully — a `shell:RecycleBinFolder` that remained without
        // passing normalization (#2416) has `is_recycle_bin` false and goes through the Shell
        // listing handling above. If carried, it would be taken outside under its obfuscated name,
        // and for a move only the real entity would disappear while the `$I` record stays. The
        // check is the same row-side predicate as the transfer's source
        // (`shell_listing_sources`).
        if items
            .iter()
            .any(|(p, _)| crate::domain::virtual_path::is_recycle_bin_internal_path(p))
        {
            return None;
        }
        Some(items.into_iter().map(|(p, _)| p).collect())
    }

    /// Copies / cuts the selected items to the Windows clipboard (#872, #874).
    ///
    /// A local selection ([`drag_source_local_paths`](Self::drag_source_local_paths)) is placed
    /// as a shell-made `IDataObject` (a `CF_HDROP` with real entities), and on `cut`
    /// `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` is attached so that the cut items are shown
    /// dimmed (equivalent to Explorer's `LVIS_CUT`).
    ///
    /// A non-local selection (cloud/archive,
    /// [`drag_source_virtual_entries`](Self::drag_source_virtual_entries)) is placed as a custom
    /// delayed-rendering `IDataObject` (the same implementation as #597) (#874). This is **copy
    /// only**, and a cut shows a warning toast and is a no-op (with delayed rendering neither the
    /// number of pastes nor their timing is fixed, so the trigger for deleting the original
    /// cannot be defined).
    ///
    /// A selection that can be neither kind of source (a pseudo file system, no selection) is a
    /// no-op with a warning toast. This is a different action from the existing pane-to-pane
    /// transfer (`IDM_EDIT_COPY` / `IDM_EDIT_CUT`); it only places onto the clipboard.
    ///
    /// When a non-local selection contains a folder, the enumeration of what is under it runs in
    /// the background (#1521). **The copy operation completes without waiting for the
    /// enumeration**, so a failure of the enumeration is not known here (if it fails,
    /// [`handle_virtual_entries_failed`](Self::handle_virtual_entries_failed) warns afterwards).
    pub fn handle_clipboard_transfer(state: &mut WindowState, window: HWND, cut: bool) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::itemviews::clipboard;

        // If the target is empty, return as a no-op without falling to the capability check
        // (#1274). A state where the cursor is only on `..` is the **normal case** in which the
        // target becomes empty through the central filter, so if it flowed on down,
        // `drag_source_local_paths` / `drag_source_virtual_entries` would return the same `None`
        // as for "cannot be placed" and warn with the wrong reason, "local only" or "copy not
        // supported", **even though we are in a local folder**. Separate out the empty case here.
        if Self::get_selected_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // The root of a synced folder cannot be cut (#2440). A cut becomes a move at the paste
        // destination, and the synced-folder root would move. Stop it before placing onto the OS
        // clipboard (a copy goes through).
        if cut && Self::synced_root_selection(state) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-synced-root-not-movable"
                )));
            }
            LayoutController::restore_focus(state);
            return;
        }

        if let Some(paths) = Self::drag_source_local_paths(state) {
            Self::place_on_clipboard(state, window, HistoryPayload::Local { paths, cut });
            return;
        }

        if cut {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-clipboard-cut-local-only"
                )));
            }
            return;
        }

        let Some((src_fs, top)) = Self::selected_virtual_source(state) else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-clipboard-copy-unsupported"
                )));
            }
            return;
        };

        let items: Vec<(PathBuf, String)> = top
            .iter()
            .map(|e| (e.path.clone(), e.name.clone()))
            .collect();
        // Record the source at the time of placement (the FS and the top-level items) so that a
        // paste within this instance can join the existing cross-FS transfer without going
        // through delayed rendering. The source key for tag following (#1319) cannot be built from
        // the boundary path, so copy along the key table fixed **at the time of the copy** (a
        // paste can also happen after the selection or the pane has changed. The tree's GD/Box
        // nodes have a trailing ID in `to_path_buf()`, so it cannot be derived from the listing,
        // #2069).
        let tag_keys = TagController::transfer_tag_keys(
            state,
            items
                .iter()
                .map(|(p, n)| (p.as_path(), n.as_str(), &src_fs, p.clone())),
        );
        Self::place_on_clipboard(
            state,
            window,
            HistoryPayload::Virtual(VirtualHistorySource {
                source: clipboard::VirtualClipboardSource {
                    fs: src_fs,
                    items,
                    tag_keys,
                },
                top,
            }),
        );
    }

    /// The merge point that places our own contents onto the OS clipboard (#872 / #874 / #1433).
    /// Returns `true` on success.
    ///
    /// Both "copy / cut to the clipboard" and the re-placement of "paste from the clipboard
    /// history" go through here. Placing, recording the submission (`mark_*`), attaching and
    /// detaching the dimmed display, and recording into the history are gathered in one place, so
    /// whichever side places it, the flush at exit, the route choice of the paste, and the order
    /// of the history are the same.
    ///
    /// The descriptor set of the virtual data (`EntrySet`) is built from the top-level items here
    /// every time. When re-placing from the history, the previous set has had its collection cut
    /// off at the moment the clipboard was replaced.
    fn place_on_clipboard(state: &mut WindowState, window: HWND, payload: HistoryPayload) -> bool {
        use crate::presentation::itemviews::clipboard;

        // Always clear the previous cut display (because a different set is being copied / cut).
        // Remember whether clearing changed the display, and redraw if a repaint is needed even
        // for a copy.
        let had_prev_cut = state.ui.clipboard.clear_cut();
        let placed = match &payload {
            HistoryPayload::Local { paths, cut } => clipboard::set_clipboard_paths(paths, *cut),
            HistoryPayload::Virtual(v) => {
                let entries = Self::entry_set_for(&v.source.fs, v.top.clone(), window);
                clipboard::set_clipboard_virtual(v.source.fs.clone(), entries)
            }
        };
        if !placed {
            Self::warn_clipboard_set_failed(state, had_prev_cut);
            return false;
        }

        // Record the sequence number right after OleSetClipboard succeeds (the value after our own
        // placement). Both the flush decision at exit (`flush_if_owned`) and the decision to clear
        // the dimmed display look at this number.
        match &payload {
            HistoryPayload::Local { paths, cut: true } => {
                state.ui.clipboard.mark_cut(paths);
                Self::invalidate_all_list_views(state);
            }
            HistoryPayload::Local { cut: false, .. } => {
                state.ui.clipboard.mark_copy();
            }
            HistoryPayload::Virtual(v) => {
                let source = v.source.clone();
                state
                    .ui
                    .clipboard
                    .mark_virtual_copy(source.fs, source.items, source.tag_keys);
            }
        }
        if had_prev_cut && !payload.is_cut() {
            // Even for a copy, the earlier cut display was cleared, so redraw.
            Self::invalidate_all_list_views(state);
        }

        let limit = super::clipboard_history_size(state);
        state
            .ui
            .clipboard
            .history_mut()
            .push(payload, chrono::Local::now(), limit);
        true
    }

    /// The warning toast for when placing onto the clipboard fails, and the redraw of the already
    /// cleared cut display (#872).
    fn warn_clipboard_set_failed(state: &mut WindowState, had_prev_cut: bool) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!("toast-clipboard-failed")));
        }
        if had_prev_cut {
            Self::invalidate_all_list_views(state);
        }
    }

    /// Copies the path / name of the selected items to the clipboard as text (#863).
    ///
    /// Unlike [`handle_clipboard_transfer`](Self::handle_clipboard_transfer), which places the
    /// real entities of files, this places only a string in `CF_UNICODETEXT`, so there is no
    /// local-FS-only restriction. How a virtual path such as cloud / archive is represented is
    /// decided per FS by [`path_text`] (whether a URL that opens in a browser, or a canonical URL
    /// that can be pasted back into NextFiler's address bar).
    ///
    /// The spelling is decided by `formatter` (#1413). The entry point for a different format is
    /// [`handle_copy_path_format`](Self::handle_copy_path_format).
    ///
    /// [`path_text`]: crate::presentation::itemviews::clipboard::path_text
    pub fn handle_copy_path_text(
        state: &mut WindowState,
        window: HWND,
        kind: PathTextKind,
        formatter: &PathFormatter,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::itemviews::clipboard;

        let entries = Self::selected_path_entries(state);
        // If there is no selection, or every target is a root (has no parent) so not a single line
        // can be made, do nothing.
        let Some(copied) = clipboard::path_text::build_text(&entries, kind, formatter) else {
            return;
        };

        if !clipboard::set_clipboard_text(window, &copied.text) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-clipboard-failed")));
            }
            return;
        }
        if let Some(toast) = &mut state.ui.toast_manager {
            // When there are items for which 8.3 was requested but could not be looked up, notify
            // with a different message. If it stayed silent as a success, the user would paste a
            // string they take to be 8.3 into a place that accepts only 8.3.
            toast.show(if copied.short_name_missing > 0 {
                ToastOptions::warning(crate::fl!(
                    "toast-path-copied-short-fallback",
                    count = copied.count,
                    fallback = copied.short_name_missing
                ))
            } else {
                ToastOptions::success(crate::fl!("toast-path-copied", count = copied.count))
            });
        }
    }

    /// Copies the full paths of the selected items to the clipboard in the specified format
    /// (#1413).
    ///
    /// How the targets are chosen, the toast, and the handling on failure are exactly the same as
    /// [`handle_copy_path_text`](Self::handle_copy_path_text); only the spelling differs.
    /// **This is the one place that wires the 8.3 resolution function to production** — if it
    /// were handed out per format, then when a new format is added nobody would notice if only
    /// one of them were left as a stub.
    pub fn handle_copy_path_format(state: &mut WindowState, window: HWND, format: PathFormat) {
        Self::handle_copy_path_text(
            state,
            window,
            PathTextKind::Full,
            &PathFormatter::new(format, crate::infrastructure::win32_path::short_path),
        );
    }

    /// Places only the folders underneath onto the clipboard as multi-line text of relative paths
    /// (`IDM_COPY_DIR_TREE`, #1365). Pasting it into "New Folder" elsewhere creates the whole
    /// hierarchy (duplicating a folder structure as a template).
    ///
    /// How the origin is decided is in [`dir_tree_roots`](Self::dir_tree_roots). The enumeration
    /// is a background job (it does not recurse on the UI thread), and the clipboard setting and
    /// the toast are done by the completion notification (`handle_file_op_complete`).
    pub fn handle_copy_dir_tree(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let Ok(roots) = Self::dir_tree_roots(state) else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-dir-tree-empty")));
            }
            return;
        };
        let outcome = std::sync::Arc::new(std::sync::Mutex::new(
            crate::application::job_manager::CopyDirTreeOutcome::default(),
        ));
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("progress-operation-copy-dir-tree")));
        let outcome_for_job = outcome.clone();
        // Do not register an Undo context (a read-only job that changes nothing).
        let job_id = Self::with_job_manager_history(state, None, |jm| {
            Some(jm.request_copy_dir_tree(roots, outcome_for_job))
        });
        if let Some(id) = job_id {
            state.ui.pending_copy_dir_tree.insert(id, outcome);
        }
    }

    /// Decides the origin of the folder-structure copy (#1365). **The FS to scan and the origin
    /// path are always decided as a pair** (the same reason as `selection_operation_target`).
    ///
    /// - Tree focus: the selected node is the origin (the lines start from the node name).
    /// - List focus: the rule of [`dir_tree_targets`](super::copy_dir_tree::dir_tree_targets).
    ///   The selected folders, or, if there is no selection, everything under the current folder
    ///   (the current folder itself is not emitted). "The whole current folder" has meaning only
    ///   in an ordinary listing — a search result, a cross-FS aggregated listing, or a
    ///   section-header listing has nothing "underneath", so there is no target. How the selected
    ///   folders are descended follows the same rule as the list export,
    ///   `list_export_controller::build_targets`, and a row with no means of descending (a search
    ///   result, etc.) emits only its own line.
    fn dir_tree_roots(state: &mut WindowState) -> Result<Vec<DirTreeRoot>, NoTarget> {
        use super::copy_dir_tree::{DirTreeTargets, dir_tree_targets};
        use crate::presentation::windows::window_state::list_export_controller::{
            DescentMode, build_targets,
        };

        if state.ui.layout_state.last_focused_pane == FocusedPane::TreeView {
            let (items, fs) = Self::selection_operation_target(state).ok_or(NoTarget)?;
            // A tree node's name is a display name and can differ from the real name — a drive root
            // is `ローカル ディスク (C:)` (contains `:`, so it cannot be pasted into the bulk
            // creation), and a known folder has a localized name. A line is the **name to create**
            // at the paste destination, so for local use the real name (the last component of the
            // path), and a root with no last component does not emit its own line (emit only what
            // is underneath).
            let local = fs.as_shell_actionable().is_some();
            return Ok(items
                .into_iter()
                .map(|(path, name)| {
                    let leaf = path.file_name().map(|n| n.to_string_lossy().into_owned());
                    DirTreeRoot {
                        emit_self: leaf.is_some(),
                        name: match leaf {
                            Some(leaf) if local => leaf,
                            _ => name,
                        },
                        fs: fs.clone(),
                        path,
                        descend: true,
                    }
                })
                .collect());
        }

        let active_idx = state.ui.pane_manager.active_pane_index();
        let pane = &mut state.ui.pane_manager.panes[active_idx];
        let scope = dir_tree_targets(pane.get_selected_file_items())?;
        let current = pane.get_current_path().clone();
        let pane_fs = pane.get_current_fs();
        let mode = DescentMode::of(&current, pane_fs.clone());
        match scope {
            DirTreeTargets::CurrentWhole => match mode {
                DescentMode::PaneFs(fs) => Ok(vec![DirTreeRoot {
                    name: String::new(),
                    fs,
                    path: current.fs_boundary_path(),
                    emit_self: false,
                    descend: true,
                }]),
                DescentMode::PerItem | DescentMode::Search => Err(NoTarget),
            },
            DirTreeTargets::Folders(dirs) => {
                let navigator = &mut pane.active_tab_mut().navigator;
                let (targets, _) =
                    build_targets(dirs, mode, &current, |vpath| navigator.resolve_fs(vpath));
                Ok(targets
                    .into_iter()
                    .map(|t| {
                        let descend = !t.item.is_reparse_point();
                        match t.source {
                            Some((fs, path)) => DirTreeRoot {
                                name: t.item.name,
                                fs,
                                path,
                                emit_self: true,
                                descend,
                            },
                            None => DirTreeRoot {
                                name: t.item.name,
                                fs: pane_fs.clone(),
                                path: t.item.path,
                                emit_self: true,
                                descend: false,
                            },
                        }
                    })
                    .collect())
            }
        }
    }

    /// Gathers the selection entries needed to turn the selection into path text for the
    /// clipboard (#863).
    ///
    /// The target rule is the same as [`get_selected_items`](Self::get_selected_items) (if the
    /// focus is the tree, the selected node; if it is the list, the checked set / focused row),
    /// but it also returns the kind that decides the spelling of the URL. This is needed because
    /// Box's web URL is strict per route: `/file/{id}` / `/folder/{id}` / `/web_link/{id}`
    /// (#1873).
    ///
    /// The projection on the list side is held by [`SelectedEntry::from_file_item`] — if it were
    /// reassembled here, nobody would notice if the kind that `FileItem` carried were dropped. A
    /// tree node is always a folder and cannot have a subdivided kind (the children of the tree
    /// are narrowed by `FileType::is_dir()`).
    ///
    /// **The tree side uses the node's `VirtualPath` as it is** (#1880). Previously it restored
    /// the lossy form (`to_path_buf()`) of [`get_selected_items`](Self::get_selected_items) with
    /// `VirtualPath::from_string`, but this round trip holds only for `Physical` and for the FSs
    /// that return a canonical URL (SFTP / FTP / WebDAV / S3 / OneDrive / SharePoint / Dropbox /
    /// search / tag). Flat-ID Google Drive / Box collapse to only the ID of the last segment, so
    /// it turned into `Physical("394572347602")` and a bare ID was pasted instead of a URL
    /// (measured 2026-08-27, reproduced in the real app's tree). If the round trip is dropped,
    /// there is no place left that loses the form.
    fn selected_path_entries(state: &WindowState) -> Vec<SelectedEntry> {
        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => TreeController::get_tree_selected_vpath_with_name(state)
                .map(|(vpath, name)| SelectedEntry {
                    path: vpath.clone(),
                    name,
                    is_dir: true,
                    subkind: None,
                })
                .into_iter()
                .collect(),
            FocusedPane::ListView => {
                let pane = &state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()];
                // A row's `path` is the FS boundary path. The location is built from the current
                // folder (#2434).
                let current = pane.get_current_path();
                pane.get_selected_file_items()
                    .into_iter()
                    .map(|item| SelectedEntry::from_file_item(item, current))
                    .collect()
            }
        }
    }

    /// Pastes the files on the Windows clipboard into the active pane's current folder (#873).
    ///
    /// It **only decides the destination**; from there on [`paste_to`](Self::paste_to) takes over
    /// (the explanation of the paste mechanism — the dispatch among 3 routes, the eligibility
    /// check, and the completion report of a move — is also there). It goes through the same
    /// implementation as [`handle_paste_into_folder`](Self::handle_paste_into_folder) (#1501),
    /// which differs only in the destination.
    pub fn handle_clipboard_paste(state: &mut WindowState, window: HWND) {
        let dest = Self::current_paste_dest(state);
        Self::paste_to(state, window, dest);
    }

    /// The active pane's current folder (the default destination of a paste).
    fn current_paste_dest(state: &WindowState) -> PasteDest {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active_idx];
        PasteDest {
            dest: pane.get_current_path().clone(),
            fs: pane.get_current_fs(),
        }
    }

    /// Re-places generation `id` of the clipboard history (#1433) onto the clipboard and pastes it
    /// into the active pane's current folder.
    ///
    /// The re-placement goes through the same merge point as "copy / cut to the clipboard"
    /// ([`place_on_clipboard`](Self::place_on_clipboard)), and the paste goes through the same
    /// [`paste_to`](Self::paste_to) as [`handle_clipboard_paste`](Self::handle_clipboard_paste).
    /// So a cut generation becomes a move and reports its completion, a virtual-data generation
    /// enters our own efficient route, and the chosen generation moves to the head of the history.
    /// The chosen generation remains as the clipboard contents (it can also be pasted into
    /// Explorer).
    ///
    /// If the destination is not writable, refuse **before re-placing** — having the clipboard
    /// contents swapped merely by choosing in a place where it cannot be pasted would be a side
    /// effect the user did not ask for. If the generation is already gone (evicted while the
    /// popup was open, or the cut was consumed), do nothing.
    pub fn paste_from_history(state: &mut WindowState, window: HWND, id: u64) {
        let Some((payload, dest)) = Self::history_paste_plan(state, id) else {
            return;
        };
        if !Self::place_on_clipboard(state, window, payload) {
            return;
        }
        Self::paste_to(state, window, dest);
    }

    /// Decides the generation to paste from the history and the destination (the front stage of
    /// [`paste_from_history`](Self::paste_from_history)). **It does not touch the clipboard** —
    /// if this returns `None`, it ends without re-placing.
    ///
    /// Look at the synthetic view (search results, tag aggregation) before the writability check
    /// (`real_dest_or_warn`). The search-result FS's `as_writable()` delegates to the base FS and
    /// returns true, so the writability check alone passes through to the last line of defense
    /// after the re-placement (`submit_clipboard_paste`), and the clipboard is swapped before the
    /// refusal.
    fn history_paste_plan(state: &mut WindowState, id: u64) -> Option<(HistoryPayload, PasteDest)> {
        let Some(payload) = state
            .ui
            .clipboard
            .history()
            .get(id)
            .map(|e| e.payload.clone())
        else {
            log::info!(
                "clipboard history: the chosen generation (id {id}) is already gone; paste abandoned"
            );
            return None;
        };
        let dest = Self::current_paste_dest(state);
        let active_idx = state.ui.pane_manager.active_pane_index();
        if !Self::real_dest_or_warn(state, active_idx, &dest.fs) {
            return None;
        }
        Some((payload, dest))
    }

    /// Pastes the files on the Windows clipboard **into the subfolder** selected in the listing
    /// (`IDM_PASTE_INTO_FOLDER`, #1501).
    ///
    /// The only difference from [`handle_clipboard_paste`](Self::handle_clipboard_paste) is how
    /// the destination is decided; from there on (the dispatch among 3 routes, the eligibility
    /// check, the transfer, and the completion report of a move) it goes through the same
    /// implementation. It exists to save the steps of opening the folder and then pasting, and
    /// helps in single-pane use.
    ///
    /// The target is only when **the listing's selection is exactly one folder**. When the tree
    /// has the focus, do nothing — the user's target is a tree node, but executing on the
    /// listing's selection would paste into a different place (the same reason that #1412 made
    /// "move the selected items into a new folder" listing-only). The menu and the palette are
    /// narrowed beforehand by `needs_paste_into_folder`, but a `[keybindings]` key does not go
    /// through there, so it is checked here as well.
    pub fn handle_paste_into_folder(state: &mut WindowState, window: HWND) {
        match Self::selected_folder_paste_dest(state) {
            Ok(dest) => Self::paste_to(state, window, dest),
            // Change the guidance per reason. If "it would go through if you choose again" and
            // "it will not go through at that place" shared the same wording, a folder would be
            // selected and yet the warning would say "choose a folder", which is a warning for
            // the wrong reason.
            Err(PasteDestRefusal::NoSingleFolder) => {
                Self::warn_and_restore(state, crate::fl!("toast-paste-into-folder-unavailable"));
            }
            Err(PasteDestRefusal::Unresolvable) => {
                Self::warn_and_restore(state, crate::fl!("toast-clipboard-paste-failed"));
            }
        }
    }

    /// Resolves the subfolder selected in the listing as the paste destination (#1501).
    ///
    /// **The path and the FS are always decided as a pair** (#1545). The destination path comes
    /// from [`child_location_of`](crate::application::navigator::child_location_of) — the same
    /// single place as the D&D folder-row drop (`resolve_drop_target`), and that place absorbs
    /// both the trap of reading the boundary path of a connection file system as `Physical` and
    /// dropping the scheme, and the trap of piling the display name into the ID position on a
    /// flat-ID cloud (Google Drive / Box).
    ///
    /// The FS is looked up **not from the active pane's current FS** but from the resolved
    /// destination path with
    /// [`Navigator::resolve_fs`](crate::application::navigator::Navigator::resolve_fs). A row of a
    /// cross-FS aggregated listing (`pinned://` / `tag://{id}`) points to a real entity in
    /// another place, so combining it with the pane's pseudo file system would mix up "passing a
    /// real path to a different FS". Even for a search result (`search://`), the row points to a
    /// real entity of the base FS, so this approach lands on the correct FS.
    fn selected_folder_paste_dest(state: &mut WindowState) -> Result<PasteDest, PasteDestRefusal> {
        if state.ui.layout_state.last_focused_pane != FocusedPane::ListView {
            return Err(PasteDestRefusal::NoSingleFolder);
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active_idx];
        let item = pane
            .single_selected_folder()
            .ok_or(PasteDestRefusal::NoSingleFolder)?;
        let dest = crate::application::navigator::child_location_of(
            pane.get_current_path(),
            &item.name,
            &item.path,
        )
        .ok_or(PasteDestRefusal::Unresolvable)?;
        let fs = Self::resolve_node_fs(state, &dest).ok_or(PasteDestRefusal::Unresolvable)?;
        Ok(PasteDest { dest, fs })
    }

    /// The clipboard paste after the destination has been decided (#873 / #1501).
    ///
    /// The entry point is the clipboard rather than coordinates, and from then on it rides the
    /// same `evaluate_drop` → `submit_transfer` route as the external drop (#588,
    /// [`handle_external_drop`](Self::handle_external_drop)). copy / move is decided not by the
    /// modifier keys but by `CFSTR_PREFERREDDROPEFFECT` (= the cut-source app's specification).
    ///
    /// The destination may be a cloud as long as it is a writable FS (the same condition as the
    /// external drop; a read-only archive / pseudo file system is rejected by `evaluate_drop` with
    /// `DestReadOnly`). The source is limited to `CF_HDROP` = local physical paths, so `src_fs` is
    /// fixed to the local FS.
    ///
    /// The completion report of a move (`CFSTR_PERFORMEDDROPEFFECT`) is not made here.
    /// `submit_transfer` only queues an asynchronous job, so if reported at this point, then even
    /// if the transfer later fails or is canceled, the cut-source app would still be told "move
    /// completed". The data object is held on to together with the `JobId`, and reported only
    /// after success is confirmed by the completion notification
    /// ([`finish_paste_move`](Self::finish_paste_move)).
    ///
    /// Depending on the clipboard contents it splits into 4 routes (#874 added 2 and 3, #1367
    /// added 4).
    ///
    /// 1. **Our own virtual data** (cloud / archive items we placed ourselves): without going
    ///    through delayed rendering, transfer cross-FS directly from the source recorded at
    ///    placement ([`VirtualClipboardSource`]).
    /// 2. `CF_HDROP`: the conventional route with local physical paths as the source, as above.
    /// 3. **`CFSTR_FILEDESCRIPTORW`** (Outlook attachments, virtual files of other apps): realize
    ///    them into a temporary directory, then put them on the same transfer route as a local
    ///    source ([`paste_file_group`](Self::paste_file_group)).
    /// 4. **No files, but text or an image** (smart paste, #1367): newly create a `.txt` /
    ///    `.png` at the destination from that content
    ///    ([`paste_clipboard_content`](Self::paste_clipboard_content)). If even one file format is
    ///    present, it wins — an Explorer copy also places the name text alongside, so looking at
    ///    the text first would give "I pasted a file but a .txt of the name was created".
    ///
    /// [`VirtualClipboardSource`]: crate::presentation::itemviews::clipboard::VirtualClipboardSource
    fn paste_to(state: &mut WindowState, window: HWND, dest: PasteDest) {
        use crate::presentation::itemviews::clipboard;

        // If read-only (an archive, etc.), no route can write, so reject it in one place before the
        // branching (#1328). The menu is grayed out by its enable condition, but a `[keybindings]`
        // key does not go through there.
        if !Self::writable_or_warn(state, &dest.fs) {
            return;
        }

        // Our own virtual data (#874). Only when the app-side record and the marker of the real
        // clipboard contents agree does it enter the efficient route that does not go through
        // IStream realization (if it has been replaced by another app's copy, the normal route).
        if state.ui.clipboard.own_virtual_source().is_some()
            && clipboard::clipboard_is_own_virtual()
        {
            Self::paste_own_virtual(state, window, dest);
            return;
        }

        if let Some(paste) = clipboard::get_clipboard_transfer() {
            Self::paste_hdrop(state, window, dest, paste);
            return;
        }

        if clipboard::file_group::clipboard_has_file_group() {
            Self::paste_file_group(state, window, dest);
            return;
        }

        // When a file format (`CF_HDROP`) **is present but could not be fetched** (another app is
        // holding it, or the contents are empty), do not proceed to smart paste. With a copy from
        // an app that places files and text side by side, a user who meant to paste files would
        // end up with a `.txt` of the name.
        if clipboard::clipboard_has_files() {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(
                    crate::presentation::components::toast_notification::ToastOptions::warning(
                        crate::fl!("toast-clipboard-paste-fetch-failed"),
                    ),
                );
            }
            return;
        }

        Self::paste_clipboard_content(state, window, dest);
    }

    /// Creates the clipboard's text/image as a new file at the destination (smart paste, #1367).
    ///
    /// The way of creating is exactly the `Data` of the "New" template (#884) — pack the content
    /// bytes into a [`ShellNewTemplate`](crate::domain::shell_new::ShellNewTemplate) and create
    /// exclusively with `request_create_from_template`. The record is likewise
    /// `CreateKind::FromTemplate`, so Undo sends it to the Recycle Bin and Redo recreates it
    /// **with the same bytes** (with `CreateKind::File`, Redo would produce 0 bytes; the same
    /// caution as [`template_create_record`](Self::template_create_record)).
    ///
    /// - Text takes priority over an image. Copying Excel cells places both, and what is wanted
    ///   is the table's text side.
    /// - Text becomes a `.txt` in UTF-8 (no BOM, line breaks left as they are).
    /// - For an image, if the registered format `"PNG"` exists use it as is; otherwise convert
    ///   `CF_DIB` to PNG and make a `.png`.
    /// - The name is built from `[file_operations] paste_name_format` (strftime), and a collision
    ///   is advanced starting from `(2)`.
    ///
    /// The destination is limited to a local physical folder (because the template's write goes
    /// straight to `std::fs`). The enable condition (`needs_paste`) makes the same decision on the
    /// current folder, but a paste into a selected folder (#1501) has a destination different
    /// from the current folder, so this is where the real decision is. The unique-name check for
    /// the destination is a local syscall, so it may be solved on the UI thread (the same as
    /// `handle_create_from_template`).
    fn paste_clipboard_content(state: &mut WindowState, window: HWND, dest: PasteDest) {
        use crate::application::smart_paste;
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::itemviews::clipboard::{self, ClipboardImage};

        let warn = |state: &mut WindowState, msg: String| {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(msg));
            }
        };

        // Fetch the contents first. If there is nothing (not a single pastable format), return
        // silently as before.
        let content = if let Some(bytes) =
            clipboard::get_clipboard_text(window).and_then(|t| smart_paste::text_bytes(&t))
        {
            Some((bytes, ".txt"))
        } else {
            match clipboard::get_clipboard_image(window) {
                Some(ClipboardImage::Png(bytes)) => match smart_paste::trim_png(bytes) {
                    Some(png) => Some((png, ".png")),
                    None => {
                        warn(state, crate::fl!("toast-smart-paste-unsupported-image"));
                        return;
                    }
                },
                Some(ClipboardImage::Dib(dib)) => match smart_paste::dib_to_rgba(&dib) {
                    Ok(image) => Some((smart_paste::encode_png(&image), ".png")),
                    Err(e) => {
                        log::warn!("smart paste: cannot interpret CF_DIB: {e:?}");
                        warn(state, crate::fl!("toast-smart-paste-unsupported-image"));
                        return;
                    }
                },
                None => None,
            }
        };
        let Some((bytes, extension)) = content else {
            // The format exists but the contents could not be fetched (empty text, or the sender is
            // already gone). Staying silent would make it "I pressed it and nothing happened". When
            // there is no format at all (called from a key assignment with an empty clipboard),
            // stay silent as before.
            if clipboard::clipboard_has_pastable_content() {
                warn(state, crate::fl!("toast-clipboard-paste-fetch-failed"));
            }
            return;
        };

        if !is_local_physical_dest(&dest.dest, &dest.fs, state.services.file_system.as_ref()) {
            warn(state, crate::fl!("toast-smart-paste-local-only"));
            return;
        }

        let stem = smart_paste::paste_file_stem(
            super::paste_name_format(state).as_deref(),
            &chrono::Local::now(),
        );
        let template = Self::clipboard_content_template(stem, extension, bytes);
        let parent = dest.dest.fs_boundary_path();
        let name = {
            let fs = dest.fs.clone();
            let parent = parent.clone();
            Self::unique_template_name(&template, move |n| {
                crate::application::unique_name::name_exists(fs.as_ref(), &parent, n)
            })
        };
        let created = parent.join(&name);
        let record =
            Self::template_create_record(dest.fs.clone(), &parent, &created, &name, &template);
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-paste-as-file"))
                .with_target(summarize_targets(std::slice::from_ref(&name), None)),
        );
        Self::with_job_manager_recorded(state, Some(record), |jm| {
            jm.request_create_from_template(template, created)
        });
        // If the destination is being displayed, put the cursor on the created row as soon as it
        // appears in the listing (queue the same pending state as the edit in place of a template
        // creation, but without the edit). `select_after_op` takes the real path as its first
        // candidate, so for a creation where the original focused row remains the cursor does not
        // move. A paste into a selected folder (#1501) does not put it, because the destination is
        // not visible.
        let active_idx = state.ui.pane_manager.active_pane_index();
        let pane = &mut state.ui.pane_manager.panes[active_idx];
        if pane.get_current_path().fs_boundary_path() == parent {
            pane.active_tab_mut().pending_inline_rename =
                Some(PendingInlineEdit::focus_by_name(name));
        }
        LayoutController::restore_focus(state);
    }

    /// The clipboard paste of `CF_HDROP` (local physical paths) (#873).
    fn paste_hdrop(
        state: &mut WindowState,
        window: HWND,
        dest: PasteDest,
        paste: crate::presentation::itemviews::clipboard::ClipboardPaste,
    ) {
        use crate::presentation::itemviews::clipboard;

        let clipboard::ClipboardPaste {
            paths,
            is_move,
            data,
        } = paste;

        let names: Vec<String> = paths
            .iter()
            .map(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect();
        // The Undo restore destination of a move is the original parent. When multiple parents are
        // included it is not uniquely determined, so `None` (handled the same as the external
        // drop, and that move is recorded as irreversible).
        let undo_src_dir = common_parent(&paths);
        // The top-level items used for the completion-report decision, and their count (`paths`
        // is moved into submit after this). The items are used on completion to remove the cut
        // generation of the same set from the history (#1433).
        let top_level = paths.len();
        let moved_paths = if is_move { paths.clone() } else { Vec::new() };
        let src_fs = state.services.file_system.clone();
        // `CF_HDROP` is a local physical path. It does not pass through a listing, so the item path
        // itself is the location. The source is a single FS (#2073). **Build this before `paths` /
        // `names` are moved.**
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            src_fs.clone(),
            crate::application::tag_follow::source_keys(
                None,
                paths
                    .iter()
                    .map(|p| p.as_path())
                    .zip(names.iter().map(|n| n.as_str())),
            ),
        );

        // **Hand the note for the completion report to the merge point** (#1957). When the
        // pre-operation confirmation (#1484) is needed, it posts and returns, so if the code
        // received the `JobId` here and queued it, the report would be silently dropped only for
        // the cut → paste of a user who turned the confirmation on. The convention that only a move
        // that was actually submitted is covered is kept by where it is handed
        // (`submit_confirmed_transfer`).
        Self::submit_clipboard_paste(
            state,
            window,
            dest,
            is_move,
            src_fs,
            paths,
            names,
            undo_src_dir,
            tag_keys,
            PasteFollowUp {
                declare_move: is_move.then_some(PendingPasteMove {
                    data,
                    top_level,
                    paths: moved_paths,
                }),
                temp_dir: None,
            },
        );
        LayoutController::restore_focus(state);
    }

    /// The paste of virtual data we placed ourselves (cloud / archive, #874).
    ///
    /// It does not pull from the `IDataObject` on the clipboard; it hands the `(FS, top-level
    /// items)` recorded at placement straight to the existing cross-FS transfer. Compared with
    /// going through delayed rendering (descriptor → `IStream` → temporary file → transfer), it
    /// has fewer round trips and completes with stream relaying even when the destination is a
    /// cloud. The same judgment as merging the D&D internal drop into `handle_internal_drop`
    /// (#597).
    ///
    /// A clipboard copy is always a copy ([`set_clipboard_virtual`] does not handle a cut), so
    /// there is neither a move route nor a completion report.
    ///
    /// [`set_clipboard_virtual`]: crate::presentation::itemviews::clipboard::set_clipboard_virtual
    fn paste_own_virtual(state: &mut WindowState, window: HWND, dest: PasteDest) {
        let Some(source) = state.ui.clipboard.own_virtual_source().cloned() else {
            return;
        };
        let paths: Vec<PathBuf> = source.items.iter().map(|(p, _)| p.clone()).collect();
        let names: Vec<String> = source.items.iter().map(|(_, n)| n.clone()).collect();

        // It is a copy, so the Undo restore destination (for a move) is not needed.
        Self::submit_clipboard_paste(
            state,
            window,
            dest,
            false,
            source.fs,
            paths,
            names,
            None,
            // The key table fixed at the time of the copy. A connection file system's item path is
            // in boundary form, so without this the source's assignment (`sftp://host/…`) cannot
            // be looked up (#1319 / #2069).
            source.tag_keys,
            PasteFollowUp::default(),
        );
        LayoutController::restore_focus(state);
    }

    /// The paste of another app's virtual files (`CFSTR_FILEDESCRIPTORW` +
    /// `CFSTR_FILECONTENTS`) (#874).
    ///
    /// Data without a real path, such as an Outlook attachment, is realized into a temporary
    /// directory, and from then on it rides the same route as pasting local files (the
    /// destination may be a cloud). The temporary directory is deleted when the transfer job
    /// completes (`pending_paste_temp`). If it could not be submitted, it is removed on the spot.
    ///
    /// Called only when a `FileGroupDescriptor` is present ([`paste_to`](Self::paste_to) checks
    /// first).
    fn paste_file_group(state: &mut WindowState, window: HWND, dest: PasteDest) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::itemviews::clipboard::file_group;

        if !file_group::clipboard_has_file_group() {
            return;
        }
        let Some(group) = file_group::materialize_clipboard_file_group() else {
            // The format exists but could not be fetched (the sender is already gone, or the
            // medium is unsupported). Staying silent would make it "I pressed it and nothing
            // happened", so say so explicitly.
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-clipboard-paste-fetch-failed"
                )));
            }
            return;
        };

        let names: Vec<String> = group
            .paths
            .iter()
            .map(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect();
        let src_fs = state.services.file_system.clone();
        // The already realized temporary files = local physical paths. They do not pass through a
        // listing. The source is a single FS (#2073). **Build this before `group.paths` / `names`
        // are moved.**
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            src_fs.clone(),
            crate::application::tag_follow::source_keys(
                None,
                group
                    .paths
                    .iter()
                    .map(|p| p.as_path())
                    .zip(names.iter().map(|n| n.as_str())),
            ),
        );
        // A copy of the realized items. The original is a temporary directory, so do not make it a
        // move (deleting the original is the job of the temp cleanup), and it has no Undo
        // restore destination (for a move) either.
        // **Hand the cleanup of the temporary directory to the merge point** (#1957). If the code
        // branched on the `JobId` here, then when it is routed to the pre-operation confirmation
        // (#1484) `None` is returned as well, so it would be misjudged as "could not be
        // submitted" and **delete the realized items before the user answers** (the accepted
        // transfer would lose its source).
        Self::submit_clipboard_paste(
            state,
            window,
            dest,
            false,
            src_fs,
            group.paths,
            names,
            None,
            tag_keys,
            PasteFollowUp {
                declare_move: None,
                temp_dir: Some(group.temp_dir),
            },
        );
        LayoutController::restore_focus(state);
    }

    /// Turns the content of smart paste (#1367) into a value of the "New" template. The base of
    /// the name is put in `item_name` ([`template_stem`](Self::template_stem) prefers it over the
    /// kind name).
    fn clipboard_content_template(
        stem: String,
        extension: &str,
        bytes: Vec<u8>,
    ) -> crate::domain::shell_new::ShellNewTemplate {
        crate::domain::shell_new::ShellNewTemplate {
            extension: extension.to_string(),
            display_name: String::new(),
            item_name: Some(stem),
            content: crate::domain::shell_new::ShellNewContent::Data(bytes),
        }
    }

    /// Submits the transfer to the already resolved paste destination after checking
    /// eligibility (#873 / #1501).
    ///
    /// The latter half common to the 3 routes (`CF_HDROP` / our own virtual data /
    /// FileGroupDescriptor). The destination may be a cloud as long as it is a writable FS (the
    /// same condition as the external drop; a read-only archive (nested archives, and anything
    /// other than ZIP) / pseudo file system is rejected by `evaluate_drop` with `DestReadOnly`).
    /// Returns the `JobId` if submitted. `tag_keys` is the table of source keys of the paste
    /// origin (for deriving keys for tag following #1319, #2069). `CF_HDROP` /
    /// FileGroupDescriptor are local physical paths, so `source_keys(None, …)`; for our own
    /// virtual data pass the `VirtualClipboardSource::tag_keys` fixed at the time of the copy.
    #[allow(clippy::too_many_arguments)]
    fn submit_clipboard_paste(
        state: &mut WindowState,
        window: HWND,
        dest: PasteDest,
        is_move: bool,
        src_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        paths: Vec<PathBuf>,
        names: Vec<String>,
        undo_src_dir: Option<PathBuf>,
        tag_keys: TagSourceKeys,
        paste_follow_up: PasteFollowUp,
    ) -> Option<crate::application::job_manager::JobId> {
        use crate::presentation::components::toast_notification::ToastOptions;

        let PasteDest { dest, fs: dest_fs } = dest;
        // A synthetic view with no real entities (search #482 / tag aggregation #1318) cannot be a
        // paste destination (the same reason as the blank-area drop rejection in
        // `resolve_drop_target`). The menu side is disabled under the same condition too
        // (`CommandContext::has_real_dest`), and this is the last line of defense.
        //
        // **What is checked is the destination itself**, not the active pane's current folder
        // (#1501). For a paste into a selected folder, even if the current folder is a synthetic
        // view (`search://`) the destination row points to a real entity of the base FS, so
        // deciding on the current folder would refuse an operation that would succeed if pressed.
        let is_synthetic_listing = dest.is_synthetic_view();
        let target_dir = dest.fs_boundary_path();

        // The paste origin is a single FS on all 3 routes (`CF_HDROP` is local; our own virtual
        // data is the cut source's FS).
        let sources = TransferSource::all_from(paths, names, &src_fs);
        let eligible = if is_synthetic_listing {
            DropEligibility::DestReadOnly
        } else {
            evaluate_drop(is_move, &sources, &target_dir, dest_fs.as_ref())
        };
        match eligible {
            DropEligibility::Eligible => {}
            // A paste into the same folder effectively does nothing. As with D&D, give up silently.
            DropEligibility::Redundant => return None,
            _ => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(crate::fl!(
                        "toast-clipboard-paste-failed"
                    )));
                }
                return None;
            }
        }

        state.ui.current_op_label = Some(OpLabel::new(if is_move {
            crate::fl!("progress-operation-move")
        } else {
            crate::fl!("progress-operation-copy")
        }));
        Self::submit_transfer(
            state,
            is_move,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            paste_follow_up,
        )
    }

    /// The completion handling of a move job submitted by a paste (#873). Call it **only when the
    /// move of all top-level items has been confirmed** (the decision is
    /// [`paste_move_completed`]).
    ///
    /// Writes `CFSTR_PERFORMEDDROPEFFECT = DROPEFFECT_MOVE` back to the cut-source app and
    /// reports that "the move, including deleting the original, was completed on the paste
    /// side". The source app does not delete by itself and only clears its cut display, so there
    /// is no double deletion. If it was our own cut (#872), the dimmed display is cleared here as
    /// well (the same behavior as Explorer).
    ///
    /// The write-back can fail, but its return value is not looked at. `SetData` succeeds when the
    /// cut-source app's data object is **alive** (measured: it succeeds against a shell-made data
    /// object of the same type as Explorer's), and fails when static data that has gone through
    /// `OleFlushClipboard` is on the clipboard. The latter is the case where the source app is
    /// already gone and there is no one to tell, so a failure does no real harm (only the dimmed
    /// display is cleared).
    ///
    /// The cut generation of the moved set (`paths`) is removed from the clipboard history
    /// (#1433). The original location is gone, so if kept, choosing it would only be a row that
    /// fails with "not found".
    pub(in crate::presentation::windows::window_state) fn finish_paste_move(
        state: &mut WindowState,
        data: &windows::Win32::System::Com::IDataObject,
        paths: &[PathBuf],
    ) {
        crate::presentation::itemviews::clipboard::set_performed_drop_effect(
            data,
            windows::Win32::System::Ole::DROPEFFECT_MOVE,
        );
        state.ui.clipboard.history_mut().consume_cut(paths);
        if state.ui.clipboard.clear_cut() {
            Self::invalidate_all_list_views(state);
        }
    }

    /// Redraws the list views of all content panes (#872). Used to reflect the dimmed display
    /// when the cut display is applied / cleared. The left tree has no decoration of its own, so
    /// it is excluded.
    pub fn invalidate_all_list_views(state: &WindowState) {
        for pane in &state.ui.pane_manager.panes {
            if let Some(lv) = pane.active_tab().list_view.as_ref() {
                lv.invalidate();
            }
        }
    }

    /// The source of a non-local (cloud / archive) → external drag (#597) / clipboard copy
    /// (#874). Only when the selection is on a non-local FS, returns the entry group for delayed
    /// rendering (the FS, the handle of the entry list, and the top-level items to delete from
    /// the original). Local is excluded (`None`) because the `CF_HDROP` route
    /// (`drag_source_local_paths`) handles it.
    ///
    /// **It does not query the FS here (#1521).** The list view's model already holds the kind and
    /// size, so it does not fire a `get_item` per selected item. Only a selection that contains a
    /// folder needs the recursive enumeration underneath, and [`EntrySet::spawn`] does that on a
    /// background thread — the thread of the side that called `GetData` ends up waiting, and the
    /// UI thread does not stall. If no folder is contained there is not a single round trip
    /// ([`EntrySet::ready`]).
    ///
    /// The flattened form (directory descriptors + file descriptors with relative paths) is in
    /// [`collect_entries`](crate::presentation::itemviews::virtual_data_object::collect::collect_entries).
    /// When the enumeration fails, the descriptor request fails (formerly this returned `None`
    /// here and fell back to the manual internal D&D, but whether the collection succeeds is not
    /// known at the start).
    ///
    /// `main_hwnd` is where a collection failure is notified
    /// ([`handle_virtual_entries_failed`](Self::handle_virtual_entries_failed)).
    #[allow(clippy::type_complexity)]
    pub fn drag_source_virtual_entries(
        state: &WindowState,
        main_hwnd: HWND,
    ) -> Option<(
        std::sync::Arc<dyn crate::domain::FileSystem>,
        std::sync::Arc<crate::presentation::itemviews::virtual_data_object::collect::EntrySet>,
        Vec<(PathBuf, String)>,
    )> {
        let (src_fs, top) = Self::selected_virtual_source(state)?;
        // Return to the caller as the items (top-level) to delete from the original when an
        // external move completes.
        let items = top
            .iter()
            .map(|e| (e.path.clone(), e.name.clone()))
            .collect();
        let entries = Self::entry_set_for(&src_fs, top, main_hwnd);
        Some((src_fs, entries, items))
    }

    /// Returns the non-local (cloud / archive) selection as the top-level items for delayed
    /// rendering (the first half of
    /// [`drag_source_virtual_entries`](Self::drag_source_virtual_entries)). `None` if the
    /// selection is local, a Shell listing, the Recycle Bin, or empty. It does not query the FS
    /// (#1521).
    fn selected_virtual_source(
        state: &WindowState,
    ) -> Option<(
        std::sync::Arc<dyn crate::domain::FileSystem>,
        Vec<crate::presentation::itemviews::virtual_data_object::collect::SourceItem>,
    )> {
        let active_index = state.ui.pane_manager.active_pane_index();
        let src_fs = state.ui.pane_manager.panes[active_index].get_current_fs();
        if is_same_filesystem(src_fs.as_ref(), state.services.file_system.as_ref()) {
            return None;
        }
        // Do not make a virtual stream from a Shell listing or the Recycle Bin (#2408).
        // `ShellFileSystem` has no `open_read`, and a row is either a real path (which
        // `drag_source_local_paths` receives) or an internal representation.
        let current_path = state.ui.pane_manager.panes[active_index].get_current_path();
        if current_path.is_shell() || current_path.is_recycle_bin() {
            return None;
        }
        let top = Self::selected_virtual_sources(state);
        if top.is_empty() {
            return None;
        }
        Some((src_fs, top))
    }

    /// Builds the descriptor set for delayed rendering from the top-level items (#1521).
    fn entry_set_for(
        src_fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
        top: Vec<crate::presentation::itemviews::virtual_data_object::collect::SourceItem>,
        main_hwnd: HWND,
    ) -> std::sync::Arc<crate::presentation::itemviews::virtual_data_object::collect::EntrySet>
    {
        use crate::domain::FileType;
        use crate::presentation::itemviews::virtual_data_object::collect::EntrySet;

        // If the selection is only files whose kind is settled, no collection is needed (it is
        // settled on the spot with zero round trips). If even one folder / ambiguous kind is
        // mixed in, send it to a background thread.
        let files_only = top
            .iter()
            .all(|e| matches!(e.file_type, FileType::File | FileType::Archive));
        if files_only {
            // Assemble the descriptors through **the same single path as the collection route**
            // (`into_entry`). If the fields were filled directly here, the handling of the name
            // and size of an item that is converted on export (#1874) would go into only one of
            // the routes — the same Google Doc would land under different names for a files-only
            // selection (this arm) and a selection mixed with folders.
            EntrySet::ready(
                top.into_iter()
                    .map(|e| e.into_entry(src_fs.as_ref(), false))
                    .collect(),
            )
        } else {
            EntrySet::spawn(src_fs.clone(), top, Some(main_hwnd.0 as isize))
        }
    }

    /// Converts the selected items into the input of the collection (relative name = display
    /// name).
    ///
    /// The target rule is the same as [`get_selected_items`](Self::get_selected_items) (if the
    /// focus is the tree, the selected node; if it is the list, the checked set / focused row).
    /// The difference is that it carries the kind and size together, which are the very values the
    /// list model received at enumeration = no extra query to the FS is needed (#1521). A tree
    /// node is always a folder (its size is not put in the descriptor).
    fn selected_virtual_sources(
        state: &WindowState,
    ) -> Vec<crate::presentation::itemviews::virtual_data_object::collect::SourceItem> {
        use crate::presentation::itemviews::virtual_data_object::collect::SourceItem;

        match state.ui.layout_state.last_focused_pane {
            FocusedPane::TreeView => TreeController::get_tree_selected_path_with_name(state)
                .map(|(path, name)| {
                    vec![SourceItem {
                        path,
                        rel_dir: String::new(),
                        name,
                        size: 0,
                        file_type: crate::domain::FileType::Directory,
                        // A tree node is always a folder = it cannot be a target of conversion
                        // (#1874).
                        subkind: None,
                    }]
                })
                .unwrap_or_default(),
            FocusedPane::ListView => state.ui.pane_manager.panes
                [state.ui.pane_manager.active_pane_index()]
            .get_selected_file_items()
            .into_iter()
            .map(|item| SourceItem::new(item, String::new()))
            .collect(),
        }
    }

    /// Deletes the original after a non-local (cloud) → external app move completes (#597
    /// Phase 4). Only for a writable FS, submits to the standard delete job (FS-aware,
    /// asynchronous, Undo-integrated). A read-only FS (archive) does nothing (fixed to copy).
    /// `items` is the top-level set fixed when the drag started.
    ///
    /// Called from both the synchronous fallback route (when `run_virtual_file_drag` is true) and
    /// the `AppMessage::VirtualMoveDelete` route on asynchronous transfer completion.
    pub fn submit_virtual_move_delete(
        state: &mut WindowState,
        window: HWND,
        src_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        items: Vec<(PathBuf, String)>,
    ) {
        if src_fs.as_writable().is_none() || items.is_empty() {
            return;
        }
        let (paths, names) = unzip_items(items);
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-move")));
        Self::submit_delete(
            state,
            TransferSource::all_from(paths, names, &src_fs),
            TagSourceKeys::default(),
            window,
            false,
            // The contents of the source have already been carried to the destination (#1434; the
            // reason is in `submit_delete`).
            false,
        );
    }

    /// The handler for `AppMessage::VirtualEntriesFailed` (failure to collect virtual entries,
    /// #1521).
    ///
    /// The collection runs on a background thread, so success or failure is not known at the time
    /// the drag starts / the item is placed on the clipboard. Only the fact of failure is
    /// conveyed here (the drop / paste fails on the other side as well).
    pub fn handle_virtual_entries_failed(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!(
                "toast-virtual-entries-failed"
            )));
        }
    }

    /// The handler for `AppMessage::VirtualMoveDelete` (the request to delete the original, from
    /// an asynchronous transfer completion).
    pub fn handle_virtual_move_delete(
        state: &mut WindowState,
        window: HWND,
        payload: crate::presentation::itemviews::virtual_data_object::VirtualMoveDeletePayload,
    ) {
        Self::submit_virtual_move_delete(state, window, payload.fs, payload.items);
    }

    /// Removes the original files after an external move completes (#589). As the user setting
    /// dictates, it **permanently deletes** (not via the Recycle Bin) the originals that remain at
    /// the source after the move. The source is local only (guaranteed by
    /// `drag_source_local_paths`), so it deletes directly with `std::fs`. A failure is only
    /// logged (the display is left to the automatic refresh by the watcher).
    pub fn remove_moved_out_sources(paths: &[PathBuf]) {
        for path in paths {
            let result = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
            if let Err(e) = result {
                log::warn!(
                    "failed to delete the original after external move: {} ({e})",
                    path.display()
                );
            }
        }
    }

    /// Resolves the target directory and the destination FS from the drop destination.
    ///
    /// A point on a view ([`DropDestination::View`]) — tree: the node under the cursor. List: if
    /// it is a folder row, that folder; if a file or blank area, the current directory.
    /// A tab ([`DropDestination::Tab`], #1730) — the location that the tab has open.
    ///
    /// **Both the allowed/denied cursor and the submission go through this one place.** If the
    /// destination were derived separately, either the transfer would run while the cursor showed
    /// "denied", or nothing would happen after "allowed" was shown.
    ///
    /// Only a drop that grabbed a pin inside the pinned section means a **reorder** rather than a
    /// transfer ([`ResolvedDrop::PinnedReorder`], #1899). It is split here because the material
    /// for the decision (whether a pin was grabbed, and above or below which pin it landed) is
    /// exactly the same as resolving the destination, and if the same leading guard were
    /// distributed to 4 places, one would be left behind when an entry point is added.
    ///
    /// A drop onto a tag node of the tree (`tag://{id}`) is likewise not a transfer but a **tag
    /// assignment** ([`ResolvedDrop::TagAssign`], #1770). The same place splits it for the same
    /// reason.
    fn resolve_drop_target(
        state: &mut WindowState,
        target: DropDestination,
    ) -> Option<ResolvedDrop> {
        let (target, x, y) = match target {
            DropDestination::View { view, x, y } => (view, x, y),
            DropDestination::Tab {
                pane_index,
                tab_index,
            } => {
                return Self::resolve_tab_drop_target(state, pane_index, tab_index)
                    .map(|(dest, fs)| ResolvedDrop::Transfer(dest, fs));
            }
            DropDestination::RegisteredFolder { index, generation } => {
                return Self::resolve_registered_folder_drop_target(state, index, generation)
                    .map(|(dest, fs)| ResolvedDrop::Transfer(dest, fs));
            }
        };

        // Is the tree the target?
        if let Some(tv) = state.ui.tree_view_state.view.as_ref()
            && tv.get_handle() == target
        {
            // If a drag that grabbed a pin is over a pin row, this is a reorder, not a transfer
            // (#1899).
            if let Some(reorder) = Self::pinned_reorder_at(state, target, x, y) {
                return Some(ResolvedDrop::PinnedReorder(reorder));
            }
            let node = tv.node_at(x, y)?;
            // If a drag that grabbed a pin is over something **other than** a pin row inside the
            // section (the heading, or the children of an expanded pin = real folders), do not let
            // it drop anywhere (#1899). If this were passed through, merely releasing the button
            // while carrying up or down across an expanded pin would **move the grabbed pin's
            // target into that child folder** — the rule that only reordering happens inside the
            // section would break only when a pin is expanded. The cursor becomes "denied", and
            // releasing does nothing.
            //
            // It does not apply to a drag that is not armed (files from outside), so a transfer to
            // a pin's child folder works as before.
            if state.ui.pinned_drag_source.as_ref().is_some_and(|s| {
                s.view == target && TreeController::is_within_pinned_section(state, node)
            }) {
                return None;
            }
            let vpath = state.ui.tree_view_state.item_map.get(&node)?.clone();
            // A tag node of the "Tags" section (`tag://{id}`, #1318) has no real destination, and a
            // drop means **assigning that tag** (#1770). The heading (`tag://`) is not made a
            // destination because it is not determined which tag to attach — it would also end up
            // rejected by `evaluate_drop` as a read-only pseudo file system, but stop it here so
            // the decision is not split into 2 systems.
            if let VirtualPath::TagQuery { id } = &vpath {
                return Some(ResolvedDrop::TagAssign(crate::domain::tag::TagId::new(
                    id.clone(),
                )));
            }
            if crate::presentation::utils::is_tag_root(&vpath) {
                return None;
            }
            let active_idx = state.ui.pane_manager.active_pane_index();
            let dest_fs = state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .navigator
                .resolve_fs(&vpath)
                .ok()?;
            return Some(ResolvedDrop::Transfer(vpath, dest_fs));
        }

        // Is a list pane the target?
        let pane_count = state.ui.pane_manager.panes.len();
        for idx in 0..pane_count {
            let handle = state.ui.pane_manager.panes[idx]
                .active_tab()
                .list_view
                .as_ref()
                .map(|lv| lv.get_handle());
            if handle != Some(target) {
                continue;
            }
            let folder_idx = state.ui.pane_manager.panes[idx]
                .active_tab()
                .list_view
                .as_ref()
                .and_then(|lv| lv.folder_index_at(x, y));
            let dest_fs = state.ui.pane_manager.panes[idx].get_current_fs();
            let pane = &state.ui.pane_manager.panes[idx];
            let dest = match folder_idx {
                Some(i) => {
                    let item = pane.active_tab().list_view.as_ref()?.item_at(i)?;
                    // The destination of a folder row is built **from the current folder and the
                    // row** (`child_location_of`). Merely doing `from_string` on `item.path` turns
                    // a connection file system's item path (`/home/alice/sub`) into a `Physical`
                    // and loses the source's scheme — the boundary form is the same so the
                    // transfer succeeds, and only the tag following (#1319) flows to a key such as
                    // `file:///home/…` that nobody points at. The same function also holds the
                    // convention of flat-ID clouds (GD's `gdrive://{id}`).
                    crate::application::navigator::child_location_of(
                        pane.get_current_path(),
                        &item.name,
                        &item.path,
                    )?
                }
                None => {
                    // Reject a blank-area drop onto a synthetic view with no real entities (search
                    // #482 / tag aggregation #1318) (a direct drop onto a folder row is allowed
                    // because it is a real path)
                    if pane.get_current_path().is_synthetic_view() {
                        return None;
                    }
                    pane.get_current_path().clone()
                }
            };
            return Some(ResolvedDrop::Transfer(dest, dest_fs));
        }
        None
    }

    /// The destination label shown in the drop description (the "Move to dstA" beside the cursor,
    /// #2745). `None` if there is no destination.
    ///
    /// The classification goes through the same
    /// [`resolve_drop_target`](Self::resolve_drop_target) as the allowed/denied cursor and the
    /// submission. If derived separately, a mismatch such as showing "Move" yet doing a tag
    /// assignment would occur. Only the extraction of the name is split by the shape of the
    /// destination (tree / listing / tab / folder bar).
    ///
    /// **It does not query the FS.** It is called on every DragOver, so inserting a display-name
    /// query such as `Tab::get_name` / `navigator.get_display_name` would freeze the UI on a NAS.
    /// For a tab, use the heading the strip is currently displaying, and if the heading cannot be
    /// obtained build it from the path alone.
    pub fn drop_label_at(
        state: &mut WindowState,
        target: DropDestination,
    ) -> Option<crate::presentation::components::specs::DropLabel> {
        use crate::presentation::components::specs::DropLabel;

        let safe = |s: String| crate::domain::suspicious_name::display_safe(&s).into_owned();
        // The display text of the node that a point on the tree points to.
        let tree_node_name = |state: &WindowState, x: i32, y: i32| -> Option<String> {
            let tv = state.ui.tree_view_state.view.as_ref()?;
            tv.node_text(tv.node_at(x, y)?)
        };

        match Self::resolve_drop_target(state, target)? {
            ResolvedDrop::PinnedReorder(_) => Some(DropLabel::Reorder),
            ResolvedDrop::TagAssign(_) => {
                let DropDestination::View { x, y, .. } = target else {
                    return None;
                };
                tree_node_name(state, x, y).map(|n| DropLabel::AssignTag(safe(n)))
            }
            ResolvedDrop::Transfer(dest, _) => {
                let name = match target {
                    DropDestination::View { view, x, y } => {
                        if state
                            .ui
                            .tree_view_state
                            .view
                            .as_ref()
                            .is_some_and(|tv| tv.get_handle() == view)
                        {
                            tree_node_name(state, x, y)?
                        } else {
                            let pane_index = state.ui.pane_manager.panes.iter().position(|p| {
                                p.active_tab()
                                    .list_view
                                    .as_ref()
                                    .is_some_and(|lv| lv.get_handle() == view)
                            })?;
                            let pane = &state.ui.pane_manager.panes[pane_index];
                            let row = pane.active_tab().list_view.as_ref().and_then(|lv| {
                                lv.folder_index_at(x, y).and_then(|i| lv.item_at(i))
                            });
                            match row {
                                Some(item) => item.name,
                                None => Self::tab_caption_or_path(
                                    state,
                                    pane_index,
                                    pane.active_tab_index(),
                                    &dest,
                                ),
                            }
                        }
                    }
                    DropDestination::Tab {
                        pane_index,
                        tab_index,
                    } => Self::tab_caption_or_path(state, pane_index, tab_index, &dest),
                    DropDestination::RegisteredFolder { index, generation } => {
                        crate::presentation::windows::window_state::FolderBarController::label(
                            state, index, generation,
                        )
                        .unwrap_or_else(|| Self::path_label(&dest))
                    }
                };
                Some(DropLabel::Into(safe(name)))
            }
        }
    }

    /// The heading on the strip for tab `tab_index` of pane `pane_index`. If it cannot be obtained,
    /// build it from `path` alone.
    ///
    /// **A tab that is enumerating does not use the strip's heading.** The heading is not updated
    /// until the enumeration completes, while the current location (= the destination) advances to
    /// the new folder with the first batch, so showing the old folder name would disagree with the
    /// transfer destination. While enumerating, look up the custom name (#1437) first, then the
    /// name derived from the path.
    fn tab_caption_or_path(
        state: &WindowState,
        pane_index: usize,
        tab_index: usize,
        path: &VirtualPath,
    ) -> String {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return Self::path_label(path);
        };
        let listing = pane
            .tabs
            .get(tab_index)
            .is_some_and(|t| t.in_flight_listing.is_some());
        if listing {
            return pane
                .custom_caption(path)
                .unwrap_or_else(|| Self::path_label(path));
        }
        pane.tab_control
            .as_ref()
            .and_then(|tc| tc.caption(tab_index))
            .unwrap_or_else(|| Self::path_label(path))
    }

    /// A display name built from the path alone (does not query the FS). Section heading → last
    /// component name → address-bar notation.
    fn path_label(path: &VirtualPath) -> String {
        crate::presentation::utils::section_display_name(path)
            .or_else(|| path.file_name().filter(|n| !n.is_empty()))
            .unwrap_or_else(|| path.address_bar_path())
    }

    /// The **identity key** to which a tag is attached by an internal D&D (a selection-derived
    /// source) (#1770).
    ///
    /// If there is a frozen source (#902), the key held there; otherwise
    /// [`TagController::drag_source_keys`] from the focused selection. **It is not derived from
    /// the transfer's item list (FS boundary form)** — the reason is in that doc. The
    /// allowed/denied cursor and the submission go through the same function (the same
    /// convention as #1252).
    ///
    /// `frozen` is the frozen source that the caller holds. The submission side has already taken
    /// it out with `take()`, so re-reading from `state` here would behave as if there had been no
    /// freeze.
    fn drag_tag_keys(state: &WindowState, frozen: Option<&FrozenDragSource>) -> Vec<String> {
        match frozen {
            Some(f) => f.tag_keys.clone(),
            None => TagController::drag_source_keys(state),
        }
    }

    /// The identity keys to which tags are attached for a set of `CF_HDROP` local paths (an
    /// external drop, or an OLE drag that originated from this instance) (#1770). They do not
    /// pass through a listing, so the item path itself is read as the location (the same
    /// `source_keys(None, …)` as the external drop for transfer following).
    fn external_tag_keys(paths: &[PathBuf]) -> Vec<String> {
        crate::application::tag_follow::source_keys(
            None,
            paths.iter().map(|p| {
                (
                    p.as_path(),
                    p.file_name().and_then(|n| n.to_str()).unwrap_or_default(),
                )
            }),
        )
        .into_values()
        .collect()
    }

    /// Whether a drop onto that destination is a **tag assignment** (#1770).
    ///
    /// `external_drop_target` consults it before showing the drop-time menu of a right-button
    /// drag (Copy / Move / Shortcut). An assignment has no such 3 choices — rather than showing a
    /// menu where every choice ends up as an assignment, it is more natural to assign directly
    /// without showing it. The decision goes through the same
    /// [`resolve_drop_target`](Self::resolve_drop_target) as the submission.
    pub fn drop_assigns_tag(state: &mut WindowState, target: DropDestination) -> bool {
        matches!(
            Self::resolve_drop_target(state, target),
            Some(ResolvedDrop::TagAssign(_))
        )
    }

    /// At the drag start point, records the grabbed node if it is a pin in the tree (#1899). If it
    /// is not a pin, writes `None` — it is decided afresh here each time a drag starts, so the
    /// arming of a previous drag never lingers. Returns `true` if it was recorded.
    ///
    /// The caller has already single-selected the grabbed node (the `DragDetect` branch of
    /// `WM_LBUTTONDOWN`), so here the view's selected node is read.
    pub fn arm_pinned_drag(state: &mut WindowState, view: HWND) -> bool {
        state.ui.pinned_drag_source = Self::pinned_drag_source_of(state, view);
        state.ui.pinned_drag_source.is_some()
    }

    /// Disarms at the end of a drag (#1899). If the disarming is missed, "dragging from Explorer
    /// while a pin is selected" turns into a reorder (a `CF_HDROP` drag does not declare its
    /// source).
    pub fn disarm_pinned_drag(state: &mut WindowState) {
        state.ui.pinned_drag_source = None;
    }

    /// Whether `view` is the tree and its selected node is a pin directly under the pinned
    /// section (#1899).
    ///
    /// The **same derivation** as the arming ([`Self::arm_pinned_drag`]). At the drag start point,
    /// a pin row must be allowed to be grabbed even if the grabbed row is of a kind that cannot be
    /// a transfer source (a drive root, a synthetic container), so this is consulted before the
    /// arming.
    pub fn is_pinned_row_selected(state: &WindowState, view: HWND) -> bool {
        Self::pinned_drag_source_of(state, view).is_some()
    }

    /// A [`PinnedDragSource`] if `view` is the tree and its selected node is directly under the
    /// pinned section.
    fn pinned_drag_source_of(state: &WindowState, view: HWND) -> Option<PinnedDragSource> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        if tv.get_handle() != view {
            return None;
        }
        let node = tv.selected_node()?;
        if !TreeController::is_pinned_section_node(state, node) {
            return None;
        }
        let url = state
            .ui
            .tree_view_state
            .item_map
            .get(&node)?
            .to_canonical_url();
        Some(PinnedDragSource { view, url })
    }

    /// If the drag in progress is a reorder inside the pinned section, `(the row to draw the
    /// insertion line at, whether it is the bottom edge, the insertion position)` (#1899).
    ///
    /// It holds only when all 3 conditions are met: (1) it is recorded that a pin was grabbed at
    /// the drag start point, (2) the drop target is **that** tree, (3) the position under the
    /// cursor is a pin row directly under the pinned section.
    ///
    /// **Children inside an expanded pin (real folder nodes) are not included** — only the rows
    /// directly under the section are "records". But those are not made transfer destinations
    /// either: while a pin is grabbed, [`Self::resolve_drop_target`] rejects the whole subtree of
    /// the section (otherwise, merely releasing while carrying across an expanded pin would move
    /// a real folder). It does not apply to a drag that is not armed.
    ///
    /// The drawing (the insertion line) and the allowed/denied decision and submission go through
    /// **this one place**. If derived separately, the position where the line appears and the
    /// position where it actually goes in would disagree.
    fn pinned_drop_slot_at(
        state: &WindowState,
        view: HWND,
        x: i32,
        y: i32,
    ) -> Option<(usize, bool, PinnedReorder)> {
        let armed = state.ui.pinned_drag_source.as_ref()?;
        if armed.view != view {
            return None;
        }
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let (row, node, below) = tv.node_half_at(x, y)?;
        if !TreeController::is_pinned_section_node(state, node) {
            return None;
        }
        let hovered = state
            .ui
            .tree_view_state
            .item_map
            .get(&node)?
            .to_canonical_url();
        let order = state.services.cloud_fs.pinned_folder_manager()?.get();
        let reorder = pinned_reorder_from(&order, &armed.url, &hovered, below)?;
        Some((row, below, reorder))
    }

    /// Only the insertion position of [`Self::pinned_drop_slot_at`] (consulted from the
    /// destination resolution).
    fn pinned_reorder_at(state: &WindowState, view: HWND, x: i32, y: i32) -> Option<PinnedReorder> {
        Self::pinned_drop_slot_at(state, view, x, y).map(|(_, _, reorder)| reorder)
    }

    /// Only the drawing position of [`Self::pinned_drop_slot_at`] (consulted from the view that
    /// shows the insertion line, #1899).
    ///
    /// The view does not know "whether a pin was grabbed" (only `WindowState` does), so the
    /// decision between a row frame and an insertion line is asked of this function.
    pub fn pinned_insertion_row(
        state: &WindowState,
        view: HWND,
        x: i32,
        y: i32,
    ) -> Option<(usize, bool)> {
        Self::pinned_drop_slot_at(state, view, x, y).map(|(row, below, _)| (row, below))
    }

    /// Applies the reorder (#1899). Saving the config, the Jump List, the tree, and following in
    /// the `pinned://` listing and Home share exactly the same cleanup as adding or removing a pin
    /// (`pin.rs`).
    fn apply_pinned_reorder(state: &mut WindowState, reorder: PinnedReorder) {
        Self::reorder_pin(state, &reorder.source_url, reorder.slot);
    }

    /// The destination of a folder bar button ([`DropDestination::RegisteredFolder`], #1431).
    ///
    /// The registration index arrives paired with the generation at which it was counted, and if
    /// the list changed during the drag it is rejected (because the same index could point to a
    /// different folder). The FS is resolved with the active pane's navigator, the same as the
    /// transfer to a registered folder (`finish_registered_transfer`) and a tree node. Even if a
    /// synthetic view (a search result, a tag listing) has been registered, it is not made a
    /// destination.
    fn resolve_registered_folder_drop_target(
        state: &mut WindowState,
        index: usize,
        generation: u64,
    ) -> Option<(VirtualPath, std::sync::Arc<dyn crate::domain::FileSystem>)> {
        let path = crate::presentation::windows::window_state::FolderBarController::resolve(
            state, index, generation,
        )?;
        if path.is_synthetic_view() {
            return None;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        let fs = state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&path)
            .ok()?;
        Some((path, fs))
    }

    /// The destination of a direct drop onto a tab (#1730). Looks up the current location and FS
    /// from **that tab's** navigator.
    ///
    /// The active tab's FS (`Pane::get_current_fs`) cannot be substituted — a background tab may
    /// have a different FS open, and transferring with a pair of "the path from the background
    /// tab, the FS from the active tab" would write to a completely different place.
    ///
    /// Rejecting only search results (#482) is enough. Read-only destinations (nested archives,
    /// and archives other than ZIP) and the synthetic listings of pseudo roots (`drives://` /
    /// `cloud://` / `pinned://` / `onedrive-root://` / `home://` …) all have an FS without
    /// `as_writable()`, so `evaluate_drop` rejects them with `DestReadOnly` = they are left to the
    /// existing gatekeeper. Only for search results does
    /// [`SearchFileSystem`](crate::infrastructure::search_filesystem) **delegate** `as_writable()`
    /// **to the base FS** and so answer "writable", and the destination path becomes `search://…`
    /// with no real entity (the same reason that a blank-area drop on a listing is rejected).
    fn resolve_tab_drop_target(
        state: &WindowState,
        pane_index: usize,
        tab_index: usize,
    ) -> Option<(VirtualPath, std::sync::Arc<dyn crate::domain::FileSystem>)> {
        let tab = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)?
            .tabs
            .get(tab_index)?;
        let path = tab.navigator.get_current_path();
        if path.is_synthetic_view() {
            return None;
        }
        Some((path.clone(), tab.navigator.get_current_fs()))
    }

    /// Transfers the selected items to one of the registered folders
    /// (`IDM_*_TO_REGISTERED_FOLDER`).
    ///
    /// The dialog is opened by posting (#1942). **The target is fixed from the selection at the
    /// moment of the press and carried along** — enumeration and watching continue to be
    /// delivered while the list is open, so re-reading the selection after closing could transfer
    /// something different (the convention of [`ModalDialogKind`]).
    ///
    /// The target and the source FS are decided **as a pair per item** by
    /// [`Self::selection_transfer_sources_with_tag_keys`] (#1545 / #1644 / #2079) — the same route
    /// as copy / move ([`Self::handle_transfer_paths`]). Previously only this entry point took the
    /// target from `get_selected_items` (the lossy-form node path for the tree) and took the FS
    /// unconditionally from the active pane's current folder, so if a Google Drive / SFTP node was
    /// selected in the tree while the pane stayed local, a bare ID / canonical URL was submitted to
    /// the local FS, and a row of a cross-FS aggregated listing (`tag://{id}`) was submitted to a
    /// read-only section pseudo file system.
    ///
    /// **Real harm occurs only for rows of a cross-FS aggregated listing.** No entry point in the
    /// current UI reaches the tree branch — the key bindings `Ctrl+K` / `Ctrl+M` are fixed to
    /// `Scope::List` (nothing happens in the tree), and the command palette folds the palette away
    /// before executing and returns the focus to the listing
    /// (`OmnibarController::execute_selected_command` → `restore_path_mode` → `lv.set_focus()`
    /// synchronously raises `ILVN_GOT_FOCUS`), so at dispatch time `last_focused_pane` is always
    /// `ListView` (confirmed on a real machine in #2079; even when executing from the palette with
    /// the focus on the tree, the listing's cursor row is the target). The tree branch is aligned
    /// with the convention of #1545 so as not to revert to the old form when an entry point is
    /// added.
    ///
    /// What was aligned is **only the resolution of the target and FS**; the source-side
    /// gatekeepers are not aligned with the entry points of copy / move. What takes effect in the
    /// common part [`registered_transfer_sources`](Self::registered_transfer_sources) is the
    /// refusal to move the root of a synced folder (#2440; a copy goes through), and the
    /// Recycle Bin rows and the non-file-system rows of a Shell listing (#2408) that the source
    /// resolution declines. The refusal of a root that copy / move lets through at the entry point
    /// (#1164) and the refusal of a read-only source for a move (#1328) never existed at this
    /// entry point and have not been added now (whether to add gatekeepers to an entry point that
    /// only chooses the destination from the registered folders is a separate decision). The
    /// destination-side refusal (a synthetic view, #2256) is in
    /// [`finish_registered_transfer`](Self::finish_registered_transfer), after the destination is
    /// decided.
    pub fn handle_transfer_to_registered_folder(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
    ) {
        let Some((active_index, sources, tag_keys)) =
            Self::registered_transfer_sources(state, window, is_move)
        else {
            return;
        };
        Self::post_modal(
            window,
            ModalDialogKind::TransferToRegisteredFolder {
                is_move,
                active_index,
                sources,
                tag_keys,
            },
        );
    }

    /// Transfers the selected items to the folder chosen in the registered folders' hierarchical
    /// menu (the cascade destination menu, #1359) (`copy-to-folder-menu` /
    /// `move-to-folder-menu`).
    ///
    /// The fixing of the target and the source-side gatekeepers come from the same single place as
    /// [`handle_transfer_to_registered_folder`](Self::handle_transfer_to_registered_folder)
    /// ([`registered_transfer_sources`](Self::registered_transfer_sources)), and the
    /// destination-side refusal and the submission come from the same
    /// [`finish_registered_transfer`](Self::finish_registered_transfer) — which gatekeepers exist
    /// and which do not (#1164 / #1328) is as in the doc of the list dialog side, and this entry
    /// point has no gatekeeper of its own. The only difference is how the destination is chosen
    /// (the list dialog or the hierarchical popup). The popup runs a modal loop, so like the
    /// dialog it is opened by posting (#1942).
    pub fn handle_transfer_to_cascade_menu(state: &mut WindowState, window: HWND, is_move: bool) {
        let Some((active_index, sources, tag_keys)) =
            Self::registered_transfer_sources(state, window, is_move)
        else {
            return;
        };
        Self::post_modal(
            window,
            ModalDialogKind::TransferCascadeMenu {
                is_move,
                active_index,
                sources,
                tag_keys,
            },
        );
    }

    /// Fixes the target of a transfer to a registered folder (the list dialog / the cascade
    /// destination menu, #1359). When it does not transfer (no target, a move that includes a
    /// synced-folder root, zero registrations, or the source cannot be built), it notifies and
    /// returns `None`. The source cannot be built either because the target's FS cannot be looked
    /// up (signed out, connection lost #1545, or the service of a synthetic-listing row cannot be
    /// resolved #1644), or because the place cannot be a source (Recycle Bin rows, non-file-system
    /// rows of a Shell listing, #2408) ([`SourceResolveFailure`]).
    fn registered_transfer_sources(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
    ) -> Option<(
        usize,
        Vec<crate::domain::file_system::TransferSource>,
        TagSourceKeys,
    )> {
        // If the selection is empty, return silently (including a state where the cursor is only
        // on `..`, #1274). This is placed before the check for registered folders so as not to say
        // "no registered folders" when there is no target.
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return None;
        }
        // The root of a synced folder cannot be moved (#2440). A copy goes through.
        if is_move && Self::synced_root_selection(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-synced-root-not-movable"),
            );
            LayoutController::restore_focus(state);
            return None;
        }
        if state.services.registered_folder_manager.get().is_empty() {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-no-registered-folders"
                )));
            }
            LayoutController::restore_focus(state);
            return None;
        }
        // Resolve the target and the source FS as a pair per item. The destination is merely chosen
        // from the registered folders, so the placement is always `Flat` (hierarchy-preserving
        // copy and flatten copy do not exist at this entry point).
        // When the source could not be built — the target's FS cannot be looked up (for the tree,
        // signed out or connection lost #1545; for a synthetic listing, the service of that row
        // cannot be resolved #1644), or the place cannot be a source (Recycle Bin rows, non-file-
        // system rows of a Shell listing, #2408) — fall to the merge point (#2115).
        let (sources, tag_keys) = match Self::selection_transfer_sources_scoped_with_tag_keys(
            state,
            TransferPlacement::Flat,
        ) {
            Ok(sources_and_keys) => sources_and_keys,
            Err(failure) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return None;
            }
        };
        Some((state.ui.pane_manager.active_pane_index(), sources, tag_keys))
    }

    /// Opens the list of registered folders as the transfer destination (the delivery target of
    /// [`ModalDialogKind::TransferToRegisteredFolder`], #1942).
    ///
    /// The borrow is split into 3 segments "before opening / during the modal / after closing"
    /// (the same shape as `popup_host`).
    ///
    /// `sources` is the item list that the posting side resolved down to each item's source FS and
    /// boundary-form path (#2079). The FS is not looked up again here — using the pane's current
    /// folder after closing would throw it to an FS different from the target decided at posting
    /// (the accident form of #1545). Only the destination FS is resolved with the navigator of the
    /// pane at `active_index`.
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_transfer_to_registered_folder(
        window: HWND,
        is_move: bool,
        active_index: usize,
        sources: Vec<TransferSource>,
        tag_keys: TagSourceKeys,
    ) {
        // --- 1. Before opening: take out the needed values and close the borrow ---
        let Some((h_font, manager, dialog_service)) = (unsafe { popup_host::state_of(window) })
            .map(|state| {
                (
                    state.ui.theme_state.h_font.unwrap_or_default(),
                    state.services.registered_folder_manager.clone(),
                    state.services.dialog_service.clone(),
                )
            })
        else {
            return;
        };
        let action_label = Some(if is_move {
            crate::fl!("dialog-registered-folders-btn-move")
        } else {
            crate::fl!("dialog-registered-folders-btn-copy")
        });

        // --- 2. During the modal: zero borrows of `WindowState` ---
        let (selected_path, _changed) =
            dialog_service.show_registered_folder_dialog(window, manager, h_font, action_label);

        // --- 3. After closing: re-take the borrow and continue ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        use crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick;
        let dest = match selected_path {
            Some(RegisteredFolderPick::Path(path)) => {
                Some(crate::domain::virtual_path::VirtualPath::from_string(&path))
            }
            // "Browse Tree…" (#1359). With the same target, only the way of choosing the
            // destination is switched to the hierarchical popup. It is posted rather than opened
            // directly here so that the dialog's modal loop is left before entering the popup's
            // modal loop (not nested).
            Some(RegisteredFolderPick::Cascade) => {
                Self::post_modal(
                    window,
                    ModalDialogKind::TransferCascadeMenu {
                        is_move,
                        active_index,
                        sources,
                        tag_keys,
                    },
                );
                return;
            }
            None => None,
        };
        Self::finish_registered_transfer(
            state,
            window,
            is_move,
            active_index,
            sources,
            tag_keys,
            dest,
        );
    }

    /// The common part after the destination of a transfer to a registered folder (the list
    /// dialog / the cascade destination menu, #1359) has been decided. If `dest` is `None`
    /// (closed without choosing), it only restores the focus.
    ///
    /// The destination FS is resolved with the navigator of the pane at `active_index` (the source
    /// FS was already fixed at posting, #2079). The rejection of a synthetic view, the redundancy
    /// check, and the submission are in this one place for both entry points.
    pub(crate) fn finish_registered_transfer(
        state: &mut WindowState,
        window: HWND,
        is_move: bool,
        active_index: usize,
        sources: Vec<TransferSource>,
        tag_keys: TagSourceKeys,
        dest: Option<crate::domain::virtual_path::VirtualPath>,
    ) {
        let Some(vp) = dest else {
            LayoutController::restore_focus(state);
            return;
        };
        // A synthetic view with no real entities (search #482 / tag aggregation #1318) cannot be a
        // destination. The decision is drawn from the same single place as `handle_transfer_paths`
        // / partial extraction (`open_partial_extract`) (#2256).
        if vp.is_synthetic_view() {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-transfer-into-view"),
            );
            LayoutController::restore_focus(state);
            return;
        }
        let dest_fs_result = state.ui.pane_manager.panes[active_index]
            .active_tab_mut()
            .navigator
            .resolve_fs(&vp);

        match dest_fs_result {
            Ok(dest_fs) => {
                // Lower the destination to the FS boundary form (GD/Box use the trailing file_id,
                // SharePoint a raw URL, etc.). Unified in #778.
                let target_dir = vp.fs_boundary_path();

                if is_redundant_transfer(&sources, &target_dir, dest_fs.as_ref()) {
                    LayoutController::restore_focus(state);
                    return;
                }

                state.ui.current_op_label = Some(OpLabel::new(if is_move {
                    crate::fl!("progress-operation-move")
                } else {
                    crate::fl!("progress-operation-copy")
                }));
                let undo_src_dir = Self::selection_src_parent(state);
                Self::submit_transfer(
                    state,
                    is_move,
                    sources,
                    vp,
                    dest_fs,
                    window,
                    undo_src_dir,
                    tag_keys,
                    PasteFollowUp::default(),
                );
            }
            Err(e) => {
                log::error!("Failed to resolve destination filesystem: {}", e);
            }
        }

        LayoutController::restore_focus(state);
    }

    /// Starts duplicating the selected items (or the cursor row if none) (`B` /
    /// `IDM_FILE_DUPLICATE`).
    ///
    /// **The unique-name resolution is not done here** (#1087). The check is a call to `exists` /
    /// `resolve_existing`, which on a cloud FS becomes synchronous HTTP via `block_on_async`.
    /// Moreover, the search eliminates the existing `foo~1`, `foo~2` … one at a time, so **the more
    /// times the same item is duplicated, the more round trips there are**. Running it on the UI
    /// thread would freeze the window until the input dialog appears, and against an unresponsive
    /// server it would not return until the timeout.
    ///
    /// The resolution is sent to the [`DuplicateNameResolveJob`] on the Concurrent lane, and the
    /// input dialog is opened after receiving the completion notification
    /// (`AppMessage::DuplicateNameResolved`) ([`Self::handle_duplicate_name_resolved`]). The same
    /// shape as the `.lnk` target resolution (#1054).
    ///
    /// Unlike new-file creation (#1079), the resolution cannot be entrusted wholesale to the job,
    /// because the duplicate name is the **initial value of the input dialog** (when there is a
    /// single target).
    ///
    /// If there is no `JobManager` (tests, headless), the resolution cannot be submitted, so it
    /// does nothing.
    ///
    /// **The targets are the selected (checked) items, or the 1 cursor row if none** (#1427).
    /// Previously it did not look at the checks and always used the cursor row, so only 1 item was
    /// duplicated even with several checked. The rule uses as is the one held by
    /// [`Pane::get_selected_file_items`] — the same single place as delete, compress, batch
    /// rename, etc., and the exclusion of `..` (`ParentDir`) is included there (#1274). If `..`
    /// were let through, the operation would duplicate the parent folder itself, and moreover the
    /// duplicate would go not to the current folder but to the **grandparent folder** (because the
    /// local FS's [`duplicate_item`] does not use `dest_dir` and derives the duplicate destination
    /// from `src.parent()`). It is not self-containing, so it completes with neither an error nor
    /// a toast, and the duplicate does not appear in the current listing (#1103).
    ///
    /// **In a search result (`search://`) the duplicate destination differs per item** (#2261). It
    /// duplicates not to the current location (a synthetic location that points nowhere) but to
    /// each item's original parent folder ([`search_hit_parent`]). If even one parent cannot be
    /// decided, nothing is submitted.
    /// A cross-FS tag aggregation (`tag://{id}`) is rejected as before (#2256).
    ///
    /// [`Pane::get_selected_file_items`]: crate::presentation::components::pane::Pane::get_selected_file_items
    /// [`DuplicateNameResolveJob`]: crate::application::job_manager::DuplicateNameResolveJob
    /// [`duplicate_item`]: crate::domain::WritableFileSystem::duplicate_item
    /// [`search_hit_parent`]: crate::application::navigator::search_hit_parent
    pub fn handle_duplicate_file(state: &mut WindowState, active_idx: usize) {
        // Discard the immediately preceding resolution if it is unfinished (for any pane. Only one
        // wait is held, so even if left it would be discarded on the receiving side). This prevents
        // input dialogs from opening one after another later on rapid repeated presses.
        //
        // **Do this before taking the target** (#1103 review). Even on a path that ends as a
        // no-op — `..`, no target, no pane — a keystroke has happened, so a stale wait must not be
        // left. If left, when on a slow cloud FS the cursor is moved to `..` and duplicate is
        // pressed while the name of a normal item is being resolved, neither
        // `in_flight_duplicate_name` nor `view_id` has changed, so the old result passes the 2
        // stale checks of [`Self::handle_duplicate_name_resolved`], breaks the contract that "no
        // dialog opens for `..`", and the previous item's duplicate dialog opens later.
        if let Some((_, old)) = state.ui.in_flight_duplicate_name.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(old);
        }
        let Some(pane) = state.ui.pane_manager.panes.get(active_idx) else {
            LayoutController::restore_focus(state);
            return;
        };
        // The target is **this pane's** selection (or the cursor row if none). Do not use
        // `Self::get_selected_items`, which branches on the focus side — when the tree has the
        // focus its target is a tree node, and pairing that with `pane.get_current_fs()` below
        // would create the "mix-up of target and FS" of #1545 (duplicate has always been fixed to
        // the pane).
        //
        // In a search result (`search://`) the destination must be built per item (#2261), so take
        // it as a `FileItem` (keeping `relative_dir`).
        let current = pane.get_current_path().clone();
        let file_items = pane.get_selected_file_items();
        if file_items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let (view_id, fs) = (pane.active_tab().view_id, pane.get_current_fs());
        // The duplicate destination is "the folder currently open". With GD's flat-ID path
        // (`gdrive://{id}`), `src.parent()` cannot derive the destination, so the current
        // directory is passed explicitly. It is held per item because a duplicate from a search
        // result has a different parent folder per item (#2261) — in a normal view all items get
        // the same value.
        let items: Vec<(PathBuf, String, VirtualPath)> =
            if matches!(current, VirtualPath::Search { .. }) {
                // Search result view: the duplicate destination is each item's parent folder
                // (#2261). If even one cannot be decided, submit nothing and abort — duplicating
                // only some silently into a different folder would make the selected set and what
                // was actually duplicated diverge (the same "all or nothing" as
                // `sources_writable_or_warn`).
                //
                // Do the read-only check (a search based on an archive, etc., #1328) **first**. An
                // item directly under an archive has no parent in its boundary path, so its
                // destination cannot be decided, and in the reverse order "cannot identify the
                // parent" would appear before the real reason (read-only). The reason this uses
                // that check directly rather than `real_dest_or_warn` is that the latter rejects a
                // synthetic view (`is_synthetic_view()`) first — a search result would always stop
                // there.
                if !Self::writable_or_warn(state, &fs) {
                    return;
                }
                let Some(items) = Self::search_duplicate_targets(&current, file_items) else {
                    Self::warn_and_restore(state, crate::fl!("toast-duplicate-parent-unknown"));
                    return;
                };
                items
            } else {
                // If the duplicate destination is read-only (an archive, etc.), it cannot be
                // created (#1328). Reject it **before** firing the unique-name resolution job — if
                // passed through, it would open even the dialog that asks for the name and only
                // then fail.
                //
                // A synthetic view such as a cross-FS tag aggregation (`tag://{id}`) is rejected
                // the same way (#2256).
                if !Self::real_dest_or_warn(state, active_idx, &fs) {
                    return;
                }
                file_items
                    .into_iter()
                    .map(|item| (item.path, item.name, current.clone()))
                    .collect()
            };
        let Some(jm) = state.services.job_manager.as_ref() else {
            LayoutController::restore_focus(state);
            return;
        };
        let job_id = jm.request_resolve_duplicate_name(DuplicateNameResolveRequest {
            pane_index: active_idx,
            view_id,
            items,
            fs,
            series: None,
        });
        state.ui.in_flight_duplicate_name = Some((active_idx, job_id));
    }

    /// Builds the duplicate destination in a search result view per selected item (#2261). The
    /// derivation of the destination itself is left to
    /// [`search_hit_parent`](crate::application::navigator::search_hit_parent), and here only the
    /// rule **"if even one cannot be decided, give up on the whole"** (`None`) is held — a pure
    /// function carved out of `handle_duplicate_file` so that unit tests can verify the
    /// destination assembly directly.
    fn search_duplicate_targets(
        current: &VirtualPath,
        items: Vec<crate::domain::FileItem>,
    ) -> Option<Vec<(PathBuf, String, VirtualPath)>> {
        items
            .into_iter()
            .map(|item| {
                crate::application::navigator::search_hit_parent(current, &item)
                    .map(|dest| (item.path, item.name, dest))
            })
            .collect()
    }

    /// Receives the unique duplicate name resolved by the background job and submits the duplicate
    /// (#1087 / #1427).
    ///
    /// **The name is asked for only when there is a single target.** With several, no dialog is
    /// shown and it is created as is with the resolved name (`foo~1.txt`). Stacking a question per
    /// item does not work as an operation, and asking for one name for the lot could not be handed
    /// out to several created items — the same shape as rename switching to batch rename on a
    /// multi-selection (#43): the number of targets decides the mode.
    ///
    /// A stale result is discarded. The check has the same 2 stages as the `.lnk` target
    /// resolution (#1054):
    ///
    /// 1. It must match the `JobId` held at submission (if it does not match, a **newer** request
    ///    is running, so return without touching anything so as not to break that wait).
    /// 2. The submitting tab must still be that pane's active tab. A tab switch is
    ///    `refresh_pane()` = `NavKind::Replace`, so it is outside what navigation cancels, and
    ///    without this, if the user switched or closed the tab before the resolution completed, the
    ///    dialog would open in front of a user looking at a different tab.
    ///
    /// The destination FS and folder use what the payload carries and are not looked up again from
    /// the active pane at receipt. Even if the active pane has moved elsewhere by completion, it
    /// duplicates **to the submitting location**.
    ///
    /// **The result of a serial-number resolution (approved, #2677) is not subjected to this
    /// check.** The user has finished confirming the name and the number of duplicates in the
    /// dialog, and while waiting for the resolution can switch tabs or start duplicating another
    /// item. Discarding there would make the approved duplicate vanish without any notice (the
    /// resolution job does not appear in the progress). The listing from which the destination,
    /// FS, and source keys are built is carried by the payload, so the pane's state at receipt is
    /// not needed.
    pub fn handle_duplicate_name_resolved(
        state: &mut WindowState,
        window: HWND,
        mut payload: crate::application::job_manager::DuplicateNameResolvedPayload,
    ) {
        // The result of a serial-number resolution (#2677). The dialog that asked for the name and
        // the number of duplicates doubled as the approval, so the approval is not obtained again
        // here — passing it through `confirm_duplicate` would stack the `before_copy` confirmation
        // because the count is plural, and the convention (#1924) that "the name input doubles as
        // the approval" for a single duplicate would change depending on the number of duplicates.
        // It is not on the wait (`in_flight_duplicate_name`) either, so that is not touched.
        if let Some(listing) = payload.approved_listing.take() {
            if !payload.items.is_empty() {
                Self::submit_duplicate(
                    state,
                    window,
                    payload.items,
                    payload.fs,
                    payload.pane_index,
                    Some(listing),
                );
            }
            return;
        }
        if state.ui.in_flight_duplicate_name.map(|(_, id)| id) != Some(payload.job_id) {
            return;
        }
        let current_view = state
            .ui
            .pane_manager
            .panes
            .get(payload.pane_index)
            .map(|pane| pane.active_tab().view_id);
        state.ui.in_flight_duplicate_name = None;
        if current_view != Some(payload.view_id) {
            return;
        }

        match Self::confirm_duplicate(state, payload.items) {
            DuplicateApproval::Approved(items) => {
                Self::submit_duplicate(state, window, items, payload.fs, payload.pane_index, None)
            }
            // Confirmation for several items (#1924). `MessageBoxW` also delivers `AppMessage`
            // inside the OS, so post it just like the name input (#1957).
            DuplicateApproval::AskConfirm(items) => Self::post_modal(
                window,
                ModalDialogKind::DuplicateConfirm {
                    items,
                    fs: payload.fs,
                    pane_index: payload.pane_index,
                },
            ),
            // The single item where the name input doubles as the approval (#1924). That dialog
            // runs its own modal loop, so post it here rather than opening it (#1942).
            DuplicateApproval::AskName(item) => Self::post_modal(
                window,
                ModalDialogKind::DuplicateName {
                    item: Box::new(item),
                    fs: payload.fs,
                    pane_index: payload.pane_index,
                },
            ),
            DuplicateApproval::Declined => LayoutController::restore_focus(state),
        }
    }

    /// The tag-following plan for a duplicate (#1319). In a normal view the duplicate source and
    /// destination are the same folder (the submitting pane's current location), but the
    /// destination is held **per item** (#2261) — because a duplicate from a search result has a
    /// different parent folder per item.
    ///
    /// `fs` is **the same** FS as the one passed to the job (#2073). The results
    /// (`TransferUndoInfo::item_src_fs`) come back via `DuplicateJob::fs`, so the table's key is
    /// also built from that same value — looking it up again from the pane would derive from the
    /// same material twice.
    ///
    /// The listing from which the source keys are built is `listing` if passed, otherwise the
    /// submitting pane's current location. Only the serial-number case (#2677) passes it, because
    /// between approval and submission the pane may be looking at a different place.
    fn duplicate_tag_follow(
        state: &WindowState,
        pane_index: usize,
        listing: Option<&VirtualPath>,
        fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
        items: &[crate::application::job_manager::DuplicateItem],
    ) -> Option<crate::application::tag_follow::TagFollowPlan> {
        let store = state.ui.tags.store()?;
        if store.is_empty() {
            return None;
        }
        let listing = match listing {
            Some(listing) => listing,
            None => state
                .ui
                .pane_manager
                .panes
                .get(pane_index)?
                .get_current_path(),
        };
        Some(crate::application::tag_follow::TagFollowPlan::Duplicate {
            sources: crate::application::tag_follow::TagSourceKeys::single_fs(
                fs.clone(),
                crate::application::tag_follow::source_keys(
                    Some(listing),
                    items
                        .iter()
                        .map(|i| (i.source.as_path(), i.display_name.as_str())),
                ),
            ),
            dest_dirs: items
                .iter()
                .map(|i| (i.source.clone(), i.dest_dir.clone()))
                .collect(),
        })
    }

    /// **Obtains the approval for a duplicate and fixes the name** (#1427 / #1924).
    ///
    /// **This is the one place that issues the approval.** A duplicate does not go through the
    /// transfer merge point ([`Self::submit_transfer_with_policy`]), so the pre-operation
    /// confirmation (#1484) is also handled here. The form looks as if it changes with the count,
    /// but what decides it is not the count but **whether a dialog that doubles as the approval
    /// appears**.
    ///
    /// - **1 item**: ask for the name in an input dialog. That doubles as the approval, so the
    ///   `before_copy` confirmation is not stacked — for the same reason that no dedicated toggle
    ///   is placed on extract / compress, stacking would ask the same question twice
    ///   (`configuration.md` 1.19). **That dialog runs its own modal loop, so it is not opened
    ///   here; this returns [`DuplicateApproval::AskName`] and has it posted** (#1942). The
    ///   judgment not to submit when it is closed (canceled), emptied, or confirmed with the
    ///   original name is made by the delivery target ([`Self::open_duplicate_name`]) with the same
    ///   rule — the last of these is the existing contract "if the duplicate's file name is the
    ///   same as the source's, do nothing".
    /// - **Several items**: the name is not asked for and the resolved name (`foo~1.txt`) is used
    ///   as is, so there is no dialog that doubles as the approval. Only when `before_copy` is on
    ///   does it ask "Duplicate N items?" (#1924; until then **only the side with many items
    ///   started without confirmation**). This is a `MessageBoxW`, but since it **delivers an
    ///   already posted `AppMessage` to the same thread's `wnd_proc` inside the OS**, it came to be
    ///   handled like `run_modal_loop` (#1957) — it returns [`DuplicateApproval::AskConfirm`] and
    ///   has it posted. The toggle consulted is the copy one because a duplicate is treated as a
    ///   copy internally — the progress label (`progress-operation-copy`), `copy_acl`, and the tag
    ///   following's `is_move: false` are all so. **The default is off = the current behavior**, so
    ///   the duplicates of users who have not touched the setting do not change.
    fn confirm_duplicate(
        state: &WindowState,
        items: Vec<crate::application::job_manager::DuplicateItem>,
    ) -> DuplicateApproval {
        let [single] = items.as_slice() else {
            if items.is_empty() {
                return DuplicateApproval::Declined;
            }
            if !state.confirmation_policy().before(ConfirmableOp::Copy) {
                return DuplicateApproval::Approved(items);
            }
            return DuplicateApproval::AskConfirm(items);
        };
        DuplicateApproval::AskName(single.clone())
    }

    /// Confirms a duplicate of several items and submits it if approved (the delivery target of
    /// [`ModalDialogKind::DuplicateConfirm`], #1957).
    ///
    /// The borrow has 3 segments (the same shape as `popup_host`). The approval decision remains
    /// in the one place [`Self::confirm_duplicate`], and here it only asks and submits.
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn confirm_duplicate_and_submit(
        window: HWND,
        items: Vec<crate::application::job_manager::DuplicateItem>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pane_index: usize,
    ) {
        // --- 1. Before opening ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. During the modal: zero borrows ---
        // Build the wording only after it has been decided to show it (the same practice as
        // [`Self::transfer_confirm_text`]). The destination is not written — the duplicate
        // destination is always the same folder as the target, and writing it would not be
        // information to choose by.
        let title = crate::fl!("confirm-duplicate-title");
        let message = crate::fl!("confirm-duplicate", count = items.len().to_string());
        let confirmed = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if !confirmed {
            LayoutController::restore_focus(state);
            return;
        }
        Self::submit_duplicate(state, window, items, fs, pane_index, None);
    }

    /// Opens the input dialog for the duplicate name (the delivery target of
    /// [`ModalDialogKind::DuplicateName`], #1942).
    ///
    /// The borrow has 3 segments (the same shape as `popup_host`). **The conditions for not
    /// submitting are as in the convention of [`Self::confirm_duplicate`]** — closed, emptied, or
    /// confirmed with the original name.
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_duplicate_name(
        window: HWND,
        item: crate::application::job_manager::DuplicateItem,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pane_index: usize,
    ) {
        // --- 1. Before opening ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        // --- 2. During the modal: zero borrows ---
        let answer = ctx
            .dialog_service
            .show_duplicate_name_dialog(
                window,
                crate::fl!("op-duplicate-title").as_str(),
                &item.new_name,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_duplicate_name_dialog failed: {}", e);
                None
            })
            .filter(|(name, _)| name != &item.display_name && !name.is_empty());
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some((new_name, count_text)) = answer else {
            LayoutController::restore_focus(state);
            return;
        };
        // A duplicate count that cannot be read returns here without starting a job (handled the
        // same as the split size).
        let Some(count) = crate::application::unique_name::parse_duplicate_count(&count_text)
        else {
            Self::warn_and_restore(
                state,
                crate::fl!(
                    "toast-duplicate-invalid-count",
                    count = count_text,
                    max = crate::application::unique_name::MAX_DUPLICATE_COUNT.to_string()
                ),
            );
            return;
        };
        if count > 1 {
            Self::request_duplicate_series(state, item, new_name, count, fs, pane_index);
            return;
        }
        let items = vec![crate::application::job_manager::DuplicateItem { new_name, ..item }];
        Self::submit_duplicate(state, window, items, fs, pane_index, None);
    }

    /// When the number of duplicates is 2 or more, fires the job that resolves the names of the
    /// 2nd and later ones (#2677).
    ///
    /// The 2nd and later are numbered from `first_name` with `~N`, but the vacancy check becomes
    /// synchronous HTTP on a cloud FS, so it is not decided on the UI thread (the same reason as
    /// #1087). It fires the same [`DuplicateNameResolveJob`] as the first resolution in **serial
    /// mode**, and receives the result (with the approved mark) in
    /// [`Self::handle_duplicate_name_resolved`] and submits.
    ///
    /// **It is not put on the wait (`in_flight_duplicate_name`).** That one is the wait for "a
    /// resolution whose dialog has not been opened yet", and is discarded by rapid repeated
    /// presses, a pane move, or a tab switch. The serial-number case is a resolution after the
    /// approval was already given in the dialog, so if it were discarded by an operation made while
    /// waiting for the resolution (the dialog is closed, and the user can do other things), the
    /// approved duplicate would silently vanish. Instead, the listing from which the source keys
    /// are built (the pane's current location) is noted **here** and carried by the payload — the
    /// pane at receipt may already be looking at a different place. Here it is right after the
    /// dialog was closed, so it is the same place as when it was opened.
    ///
    /// [`DuplicateNameResolveJob`]: crate::application::job_manager::DuplicateNameResolveJob
    fn request_duplicate_series(
        state: &mut WindowState,
        item: crate::application::job_manager::DuplicateItem,
        first_name: String,
        count: usize,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pane_index: usize,
    ) {
        let Some((view_id, listing)) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| (pane.active_tab().view_id, pane.get_current_path().clone()))
        else {
            LayoutController::restore_focus(state);
            return;
        };
        let Some(jm) = state.services.job_manager.as_ref() else {
            LayoutController::restore_focus(state);
            return;
        };
        jm.request_resolve_duplicate_name(DuplicateNameResolveRequest {
            pane_index,
            view_id,
            items: vec![(item.source, item.display_name, item.dest_dir)],
            fs,
            series: Some(crate::application::job_manager::DuplicateSeries {
                first_name,
                count,
                listing,
            }),
        });
        // Tell the built-in command sequence (#1536) that the name-input modal has a continuation.
        // This resolution does not go through the generic route's bookkeeping, so without telling
        // it the confirmation would be counted as a cancel and the following steps would stop (PR
        // #2693 review P2).
        super::super::CommandSequenceController::on_continuation_submitted(state);
        LayoutController::restore_focus(state);
    }

    /// Submits an approved duplicate (#1427). `listing` is the listing from which the tag-following
    /// source keys are built, and only the serial-number case (#2677) passes the value from the
    /// time of approval ([`Self::duplicate_tag_follow`]).
    fn submit_duplicate(
        state: &mut WindowState,
        window: HWND,
        items: Vec<crate::application::job_manager::DuplicateItem>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pane_index: usize,
        listing: Option<VirtualPath>,
    ) {
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-copy")).with_target(summarize_targets(
                &items
                    .iter()
                    .map(|i| i.display_name.clone())
                    .collect::<Vec<_>>(),
                None,
            )),
        );
        // The path of a created item is built by the job with `join_child(dest_dir, new_name)` and
        // carried in the completion notification as results (the `Duplicate` record is fixed by
        // looking at it). It is not composed and recorded beforehand here because with a
        // multi-selection the success of each item is decided independently, and at submission it
        // is not decided what will be created.
        let pending =
            crate::presentation::windows::window_state::undo_controller::PendingDuplicate {
                fs: fs.clone(),
                items: items.clone(),
            };
        // A duplicate is a copy, so the created items also get the source's tags (#1319).
        //
        // The destination is the per-item `dest_dir` (#2261). The listing from which the source
        // keys are built may read the pane's **current location**. `view_id` is a per-tab id and
        // does not change with navigation, but at the moment the submitting pane moves
        // `NavigationController` discards `in_flight_duplicate_name` and cancels the resolution
        // job, so by the time the `job_id` check at the top has passed, "the same place as at
        // submission" is settled. The serial-number case (#2677) does not go through that check, so
        // it receives the listing from the time of approval as `listing`.
        let follow = Self::duplicate_tag_follow(state, pane_index, listing.as_ref(), &fs, &items);
        // A duplicate is a copy, so the permission adjustment also follows the copy-side setting
        // (#1583). The folder's modification time (#1486) does not apply to a duplicate — a
        // duplicate goes through the separate route `duplicate_item`, and the scope of that Issue
        // is also "copy / move".
        //
        // **For the same reason this does not go through the transfer merge point
        // (`submit_transfer_with_policy`) either.** The pre-operation confirmation (#1484) does not
        // depend on the merge point; [`Self::confirm_duplicate`] handles it (#1924) — for 1 item
        // the name input doubles as the approval, and for several it consults `before_copy` and
        // asks. The reason the gatekeeper was put into the approval function rather than added here
        // is to keep "the approval is issued in one place". Also, tag following (#1319) is meant to
        // be placed at the per-verb merge point, so this route has separate provisions (the
        // `register_tag_follow` a few lines below). The list of routes that do not go through the
        // merge point is in the comment at the top of the body of `submit_transfer_with_policy`,
        // and `tests/transfer_convergence_test.rs` binds it.
        let copy_acl = super::transfer_policy(state).copy_acl;
        let job_id = Self::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardDuplicate(pending)),
            |jm| jm.request_duplicate_items(items, fs, Some(window.into()), copy_acl),
        );
        if let (Some(id), Some(plan)) = (job_id, follow) {
            UndoController::register_tag_follow(state, id, plan);
        }
        LayoutController::restore_focus(state);
    }

    /// Decides the compress target, FS, and destination directory as a set (#1545 / #2086 /
    /// #2106).
    ///
    /// When the active pane has a cross-FS aggregated listing (`pinned://` / `tag://{id}`) open,
    /// it delegates to [`Self::cross_fs_listing_compress_target`]. The rows of the listing each
    /// point to a real entity on a different FS, so letting the pane's current FS represent the
    /// target's FS as `selection_operation_target` does would always look at the read-only section
    /// pseudo file system and refuse.
    ///
    /// Otherwise it follows the convention of [`Self::selection_operation_target`] (the target and
    /// FS are a pair), and the destination is the pane's current folder for a listing selection,
    /// and the node's parent for a tree selection (#2086).
    fn compress_target(state: &mut WindowState) -> Result<CompressTarget, CompressRefusal> {
        if state.ui.layout_state.last_focused_pane == FocusedPane::ListView {
            let active_idx = state.ui.pane_manager.active_pane_index();
            let current = state.ui.pane_manager.panes[active_idx]
                .get_current_path()
                .clone();
            if crate::application::navigator::is_cross_fs_listing(&current) {
                return Self::cross_fs_listing_compress_target(state);
            }
            if Self::is_shell_listing(&current) {
                return Self::shell_listing_compress_target(state);
            }
        }

        let (items, fs) = Self::selection_operation_target(state).ok_or(
            CompressRefusal::Unresolvable(SourceResolveFailure::TreeNode),
        )?;
        if items.is_empty() {
            // A state where the cursor is only on `..` arrives here (#1274).
            return Err(CompressRefusal::Empty);
        }

        // If the target FS has no compression capability (a cloud, etc.), gracefully report that
        // it is unavailable before showing the archive-name input dialog (#468). This avoids the
        // raw I/O error at job execution ("File system does not support compression operations").
        if fs.as_compressible().is_none() {
            return Err(CompressRefusal::Unsupported);
        }

        // As with the create / duplicate operations, pass the FS boundary path (see
        // `handle_create_dir`). The archive is created on the same FS as the target, so the
        // destination directory is not the active pane's current folder but the target's parent —
        // the pane's current folder for a listing selection, and the node's parent for a tree
        // selection (#2086).
        let dest_dir = match state.ui.layout_state.last_focused_pane {
            FocusedPane::ListView => {
                let active_idx = state.ui.pane_manager.active_pane_index();
                state.ui.pane_manager.panes[active_idx]
                    .get_current_path()
                    .fs_boundary_path()
            }
            FocusedPane::TreeView => {
                let vpath = TreeController::get_tree_selected_vpath(state).ok_or(
                    CompressRefusal::Unresolvable(SourceResolveFailure::TreeNode),
                )?;
                let parent = tree_node_parent_location(&vpath).ok_or(CompressRefusal::NoParent)?;
                parent.fs_boundary_path()
            }
        };

        Ok((items, fs, dest_dir))
    }

    /// Decides the compress target from a Shell listing (`shell:Desktop`, etc., excluding the
    /// Recycle Bin) (#2414).
    ///
    /// The pane's FS is `ShellFileSystem` (no compression capability), so the rows are resolved to
    /// the local FS with [`Self::shell_listing_sources`], the same as a transfer (#2408), and
    /// compressed on that local FS. `shell:Desktop` mixes the user's and the public desktops, and
    /// the current location is not a place to put an archive (`::{GUID}`), so the destination is
    /// **the rows' parent** — if the parents of all rows do not agree,
    /// [`CompressRefusal::Scattered`] (the same rule as
    /// [`Self::cross_fs_listing_compress_target`]). The name is the real name (see the doc of
    /// [`Self::shell_listing_sources`]).
    fn shell_listing_compress_target(
        state: &mut WindowState,
    ) -> Result<CompressTarget, CompressRefusal> {
        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            return Err(CompressRefusal::Empty);
        }
        let sources =
            Self::shell_listing_sources(state, &items).map_err(CompressRefusal::Unresolvable)?;
        let fs = state.services.file_system.clone();
        if fs.as_compressible().is_none() {
            return Err(CompressRefusal::Unsupported);
        }

        let first_parent = sources[0]
            .path
            .parent()
            .ok_or(CompressRefusal::NoParent)?
            .to_path_buf();
        for src in &sources {
            match src.path.parent() {
                None => return Err(CompressRefusal::NoParent),
                Some(parent) if parent != first_parent => return Err(CompressRefusal::Scattered),
                Some(_) => {}
            }
        }

        let items = sources.into_iter().map(|s| (s.path, s.name)).collect();
        Ok((items, fs, first_parent))
    }

    /// Decides the compress target from a cross-FS aggregated listing (`pinned://` /
    /// `tag://{id}`) (#2106).
    ///
    /// The archive is read and written by `CompressJob` with the single `src_fs`
    /// (`request_compress_items` discards the destination FS), so it cannot be submitted unless all
    /// rows are on the same FS. And the rows of a cross-FS aggregated listing are real entities in
    /// separate places, so there is no destination equivalent to the "current folder" of an
    /// ordinary listing selection — only when the parent folders of all rows agree on one can that
    /// be made the destination and compressed.
    ///
    /// Restoring the row's path with `to_string_lossy` → [`VirtualPath::from_string`] is the same
    /// round trip as [`Self::cross_fs_listing_sources`] (#1644), and **here it is lossless**. The
    /// rows of these 2 listings are built with `from_string` from **UTF-8 strings**, the keys of
    /// `pinned_folders` (config) / `tags.toml` (`build_pinned_children` /
    /// `TagAggregateFileSystem::item_for_key`), so a name that cannot be turned into a string, such
    /// as one with a lone surrogate, was never on them in the first place.
    fn cross_fs_listing_compress_target(
        state: &mut WindowState,
    ) -> Result<CompressTarget, CompressRefusal> {
        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            return Err(CompressRefusal::Empty);
        }
        let sources =
            Self::cross_fs_listing_sources(state, &items).map_err(CompressRefusal::Unresolvable)?;
        if sources.iter().any(|s| s.fs.as_compressible().is_none()) {
            return Err(CompressRefusal::Unsupported);
        }

        let mut parents = Vec::with_capacity(items.len());
        for (path, _, _, _) in &items {
            let vpath = VirtualPath::from_string(&path.to_string_lossy());
            parents.push(tree_node_parent_location(&vpath).ok_or(CompressRefusal::NoParent)?);
        }

        let first_parent = parents[0].clone();
        let first_fs = sources[0].fs.clone();
        let scattered = parents.iter().any(|p| *p != first_parent)
            || sources
                .iter()
                .any(|s| !is_same_filesystem(s.fs.as_ref(), first_fs.as_ref()));
        if scattered {
            return Err(CompressRefusal::Scattered);
        }

        let dest_dir = first_parent.fs_boundary_path();
        let items = sources.into_iter().map(|s| (s.path, s.name)).collect();
        Ok((items, first_fs, dest_dir))
    }

    /// The entry point of compress (#866 / #1454 / #1478 / #1650 / #2086 / #2106). After passing
    /// the gatekeeper it posts the request (#1942).
    ///
    /// The target, FS, and destination are decided as a set by [`Self::compress_target`] (the
    /// convention of #1545). For the rows of a cross-FS aggregated listing (`pinned://` /
    /// `tag://{id}`) it looks up each row's real FS, and only when the parents of all rows agree on
    /// one is that made the destination (#2106). Otherwise the archive is created on the same FS as
    /// the target (`request_compress_items` in `submit_compress` also uses the target's FS as the
    /// destination FS), so the destination directory for a tree selection is **the node's
    /// parent** — not the active pane's current folder (which may be on a different FS).
    ///
    /// The entry points of `IDM_FILE_COMPRESS` are only the key fixed to `Scope::List` and the
    /// command palette, and the palette returns the focus to the listing before executing, so
    /// currently no entry point reaches the tree branch (the same reason as #2079). Aligning it to
    /// the convention anyway is to prevent a recurrence when an entry point is added.
    pub fn handle_compress_paths(state: &mut WindowState, window: HWND) {
        let (items, fs, dest_dir) = match Self::compress_target(state) {
            Ok(target) => target,
            // A resolution failure goes to the merge point (#2115) — unlike the other reasons, the
            // guidance wording comes from `SourceResolveFailure::message`.
            Err(CompressRefusal::Unresolvable(failure)) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
            Err(refusal) => {
                // A reason for refusing is conveyed with a toast
                // ([`CompressRefusal::toast_message`]). Even for a reason that returns silently
                // (the cursor is only on `..`, etc.), the focus is returned to the listing — the
                // normal state right after opening a folder arrives here, so if it were not
                // restored when coming from the menu, it would look like "the operation is
                // disabled merely because the menu was closed" (#1274).
                if let Some(message) = refusal.toast_message() {
                    use crate::presentation::components::toast_notification::ToastOptions;
                    if let Some(toast) = &mut state.ui.toast_manager {
                        toast.show(ToastOptions::warning(message));
                    }
                }
                LayoutController::restore_focus(state);
                return;
            }
        };

        // The initial format selection is the one chosen last time (#866). The setting is re-read
        // every time — if `WindowState` held a copy, the first time right after changing the
        // setting would stay at the old value (the same convention as `new_tab_location`). The
        // level (#1454) is also taken from the same single load. If read separately from the
        // format, a mismatched combination would be seen only when the setting was rewritten in
        // between.
        let (initial_format, initial_level) = state
            .services
            .config_repository
            .as_ref()
            .map(|repo| {
                let config = repo.load();
                (config.last_compress_format(), config.last_compress_level())
            })
            .unwrap_or_default();

        // The default name is based on the real name (`FileItem.name`) of the first selected file.
        // The path-derived `file_name()` is avoided because it becomes the file_id on GD. The
        // extension is removed and the name is `<stem>.<extension of the selected format>`. If it
        // would equal the name of a selected item, `default_archive_name` avoids it by inserting
        // `~1` (because if the destination = an input, the input is erased).
        let base_name = std::path::Path::new(&items[0].1)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| items[0].1.clone());
        let selected_names: Vec<String> = items.iter().map(|(_, name)| name.clone()).collect();
        let default_name = crate::domain::archive_format::default_archive_name(
            &base_name,
            initial_format,
            &selected_names,
            fs.name_equivalence(),
        );

        Self::post_modal(
            window,
            ModalDialogKind::Compress {
                request: Box::new(CompressRequest {
                    paths: items.into_iter().map(|(path, _)| path).collect(),
                    selected_names,
                    dest_dir,
                    fs,
                    initial_format,
                    initial_level,
                    default_name,
                }),
            },
        );
    }

    /// Opens the compress dialog and submits the job once confirmed (the delivery target of
    /// [`ModalDialogKind::Compress`], #1942).
    ///
    /// The borrow has 3 segments (the same shape as `popup_host`). The target, the destination's
    /// parent, and the FS were fixed at the moment of the press and carried along, so the
    /// selection is not re-read after closing.
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_compress_dialog(window: HWND, request: CompressRequest) {
        // --- 1. Before opening ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        // --- 2. During the modal: zero borrows ---
        let choice = ctx
            .dialog_service
            .show_compress_dialog(
                window,
                crate::fl!("op-compress-title").as_str(),
                &request.default_name,
                request.initial_format,
                request.initial_level,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_compress_dialog failed: {}", e);
                None
            })
            // Allow an empty name only for separate compression. The **name part of the name field
            // is not used**, so there remains a path where the user reads it as "unused" and clears
            // it, and rejecting that would silently do nothing. (As for the extension, even if
            // empty it just falls back to the format combo, so it is no problem.)
            .filter(|choice| choice.separate || !choice.name.is_empty());
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(choice) = choice {
            Self::submit_compress(state, request, choice);
        }
        LayoutController::restore_focus(state);
    }

    /// Turns the confirmed compress content into jobs. The checks of the destination and the key
    /// are also done here.
    fn submit_compress(state: &mut WindowState, request: CompressRequest, choice: CompressChoice) {
        let CompressRequest {
            paths,
            selected_names,
            dest_dir,
            fs,
            initial_format,
            initial_level,
            default_name: _,
        } = request;
        let name_case = fs.name_equivalence();
        let CompressChoice {
            name: archive_name,
            format: chosen_format,
            level,
            password,
            separate,
        } = choice;
        // A hand-typed extension takes priority over the combo selection (the convention of
        // `resolve_for_name`). **The same applies to separate compression** — the name part of the
        // name field is no longer used, but an extension typed there keeps taking effect as a
        // format specification (splitting the convention by mode would make it two).
        let format = ArchiveFormat::resolve_for_name(&archive_name, chosen_format);

        // **Build the list of jobs to submit first.** Single mode is 1 job; separate compression
        // (#1478) is as many as there are items. The destination check, the key check, and the
        // submission from here on are all performed on this one list, so no separate rule can arise
        // per mode.
        //
        // Each element is `(source, destination, the source's display names)`. The display names
        // are held for the target summary of the operation label (#2018) — in separate compression
        // **each job has a different target**, so unless they are paired here, `paths` and
        // `selected_names` would have to be matched up again by index later.
        let plans: Vec<(Vec<PathBuf>, PathBuf, Vec<String>)> = if separate {
            let names = crate::domain::archive_format::separate_archive_names(
                &selected_names,
                format,
                name_case,
            );
            paths
                .iter()
                .cloned()
                .zip(selected_names.iter().cloned())
                .zip(names)
                .map(|((src, src_name), name)| (vec![src], dest_dir.join(name), vec![src_name]))
                .collect()
        } else {
            vec![(
                paths.clone(),
                dest_dir.join(&archive_name),
                selected_names.clone(),
            )]
        };

        // **Do not submit if the destination is the input itself.** The writing side truncates the
        // destination with `File::create(dest)` (`ArchiveWriter::create` for 7z) before scanning,
        // so if destination = input, it is read after becoming empty and the contents vanish. A
        // collision of the default value is avoided by `default_archive_name`, but a path where the
        // name is typed by hand remains, so it is closed here. The comparison follows the FS's name
        // rule (`NameEquivalence`) — if on Windows local `BACKUP.ZIP` and `backup.zip` were seen as
        // different, a difference in case would slip through.
        //
        // The destinations of separate compression are chosen by `separate_archive_names` so as not
        // to overlap the selected items, so they are not rejected here, but **the check goes
        // through the same single line in both modes** — to guarantee that no path that bypasses
        // this exists when the way names are decided is changed later.
        if plans.iter().any(|(_, dest, _)| {
            paths
                .iter()
                .any(|src| name_case.key(src) == name_case.key(dest))
        }) {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-compress-dest-is-source"
                )));
            }
            return;
        }

        // **Do not submit if the key and the format do not fit together** (#1650). The password
        // field is disabled by following the format combo, but an extension typed directly into the
        // name field takes priority over the format selection, so a path remains where the user
        // types `backup.tar` while a key is entered. Silently writing a plaintext archive here
        // would be a harmful failure, since the user believes it has been encrypted.
        let options = match CompressOptions::new(format, Some(password), level) {
            Ok(options) => options,
            Err(_) => {
                use crate::presentation::components::toast_notification::ToastOptions;
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(crate::fl!(
                        "toast-compress-password-unsupported",
                        format = format.label()
                    )));
                }
                return;
            }
        };

        // Remember it as the next initial selection. The convention is that config reads and writes
        // are done from the UI thread. **Only the format and the compression level are
        // remembered** — not writing the key to the settings file is a convention since #1397.
        //
        // The level is remembered only **when that format actually let the user choose it**
        // (#1454). TAR has no compression and its field is disabled, so the level fixed there is
        // not one the user chose. If it were remembered, the next time ZIP is opened the initial
        // selection would move on its own away from "the value that was selected before making a
        // TAR".
        let level_to_remember = format.offers_level(level).then_some(level);
        let format_changed = format != initial_format;
        let level_changed = level_to_remember.is_some_and(|l| l != initial_level);
        if (format_changed || level_changed)
            && let Some(repo) = state.services.config_repository.as_ref()
        {
            let mut config = repo.load();
            config.last_compress_format = Some(format.config_key().to_string());
            if let Some(level) = level_to_remember {
                config.last_compress_level = Some(level.config_key().to_string());
            }
            if let Err(e) = repo.save(&config) {
                log::warn!("failed to save the compress format / level: {e}");
            }
        }

        for (srcs, dest, src_names) in plans {
            // Set up the target summary (#2018) **here for each job**. If set once outside the
            // loop, the `take()` of `with_job_manager_history` would consume it at the first job,
            // and the 2nd and later jobs of separate compression (#1478) would have no label. It is
            // placed after the 2 early returns above (destination = input / key-format mismatch)
            // for the same reason: if set before the checks, the label would remain when rejected,
            // and the next job submitted without a label would call itself "Compress" (the same
            // trap that `submit_transfer_with_policy` avoids by clearing it before the confirmation
            // dialog).
            let archive_name = dest
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            state.ui.current_op_label = Some(
                OpLabel::new(crate::fl!("progress-operation-compress"))
                    .with_target(summarize_targets(&src_names, Some(&archive_name))),
            );
            let (src_fs, dest_fs, options) = (fs.clone(), fs.clone(), options.clone());
            Self::with_job_manager(state, move |jm| {
                jm.request_compress_items(srcs, src_fs, dest, dest_fs, options)
            });
        }
    }

    /// Extract (#1275 / #1364). **The merge point of the verb is this one**, and it splits in 2
    /// depending on where the target is.
    ///
    /// - An archive file is selected (an ordinary folder) … extract the whole archive with
    ///   [`ExtractJob`].
    /// - **Inside an archive is open** (`archive://`) … take out only the selected items (#1364).
    ///   It asks for the extract destination and then delegates to the existing copy processing,
    ///   so **it works for a multi-selection and for folders**.
    ///
    /// It is made a branch rather than adding entry points because `U`, the command palette, and
    /// the context menu all point to the same verb (the same shape as #1672). If made a separate
    /// command, fixing only one of them would leave the other behind.
    ///
    /// For the whole-archive side, the target, FS, and default extract destination are decided as
    /// a set by [`Self::extract_target`]. For an archive row of a cross-FS aggregated listing
    /// (`tag://{id}`), the row's real FS is looked up (#2113) — letting the pane's current FS
    /// represent it used to look at the read-only section pseudo file system and refuse with "not
    /// supported".
    ///
    /// [`ExtractJob`]: crate::application::job_manager::jobs::ExtractJob
    pub fn handle_extract_paths(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();
        // **Look at the route that takes out from inside an archive first** (#1364). The archive FS
        // has no compression capability, so if it went on to the `as_compressible()` below it would
        // end with "not supported".
        if current.is_in_archive() {
            Self::extract_from_open_archive(state, window, &current);
            return;
        }

        let (path, active_fs, initial_dest) = match Self::extract_target(state) {
            Ok(target) => target,
            // A resolution failure goes to the merge point (#2115) — unlike the other reasons, the
            // guidance wording comes from `SourceResolveFailure::message`.
            Err(ExtractRefusal::Unresolvable(failure)) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
            Err(refusal) => {
                // A reason for refusing is conveyed with a toast
                // ([`ExtractRefusal::toast_message`]). Even for a reason that returns silently (the
                // target is not exactly 1 item), the focus is returned to the listing (the same as
                // #1274).
                if let Some(message) = refusal.toast_message() {
                    use crate::presentation::components::toast_notification::ToastOptions;
                    if let Some(toast) = &mut state.ui.toast_manager {
                        toast.show(ToastOptions::warning(message));
                    }
                }
                LayoutController::restore_focus(state);
                return;
            }
        };

        // The initial value of the checkbox is the previous choice (#1364). The convention is that
        // settings reads and writes are done from the UI thread.
        let initially_checked = state
            .services
            .config_repository
            .as_ref()
            .is_some_and(|repo| repo.load().last_extract_skip_single_root());

        Self::post_modal(
            window,
            ModalDialogKind::Extract {
                request: Box::new(ExtractRequest::WholeArchive {
                    path,
                    active_fs,
                    active_idx,
                    initial_dest,
                    initially_checked,
                }),
            },
        );
    }

    /// Decides the target, FS, and default extract destination of extracting a whole archive as a
    /// set (#2113).
    ///
    /// When the focus is on the listing and the active pane has a cross-FS aggregated listing
    /// (`pinned://` / `tag://{id}`) open, it delegates to
    /// [`Self::cross_fs_listing_extract_target`]. Otherwise, as before, the 1 selected item and
    /// the pane's current FS, and the default extract destination is the current folder (= the
    /// folder where the archive sits).
    ///
    /// The focus condition is added for the same reason as [`Self::compress_target`] — the
    /// cross-FS branch takes its target from the listing's selection, so if it were entered even
    /// when the tree has the focus, the listing's cursor row would be extracted while the
    /// gatekeeper for the unmarked case (`MarkTarget::ListOnlyInArchive` classifies the outside of
    /// an archive as "follows the focus") has been bypassed.
    ///
    /// The `as_compressible()` gatekeeper is in the one place after the two routes merge —
    /// `ExtractJob` requires the compression capability of the source (archive) side FS, so on
    /// either route it is checked on **the FS that holds the archive**.
    fn extract_target(state: &mut WindowState) -> Result<ExtractTarget, ExtractRefusal> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .clone();
        let list_focused = state.ui.layout_state.last_focused_pane == FocusedPane::ListView;
        let (path, fs, initial_dest) =
            if list_focused && crate::application::navigator::is_cross_fs_listing(&current) {
                Self::cross_fs_listing_extract_target(state)?
            } else if list_focused && Self::is_shell_listing(&current) {
                Self::shell_listing_extract_target(state)?
            } else {
                let paths = Self::get_selected_paths(state);
                if paths.len() != 1 {
                    return Err(ExtractRefusal::Empty);
                }
                let fs = state.ui.pane_manager.panes[active_idx].get_current_fs();
                (paths[0].clone(), fs, current.to_input_default())
            };

        if fs.as_compressible().is_none() {
            return Err(ExtractRefusal::Unsupported);
        }
        Ok((path, fs, initial_dest))
    }

    /// Makes an archive row of a Shell listing (`shell:Desktop`, etc., excluding the Recycle Bin)
    /// the extract target (#2414).
    ///
    /// The pane's FS is `ShellFileSystem` (no compression capability), so the row is resolved to
    /// the local FS with [`Self::shell_listing_sources`], the same as a transfer (#2408). The
    /// default extract destination is **the archive's parent** — the current location is
    /// `::{GUID}` and cannot be the initial value of the extract destination (the same convention
    /// as [`Self::cross_fs_listing_extract_target`]).
    fn shell_listing_extract_target(
        state: &mut WindowState,
    ) -> Result<ExtractTarget, ExtractRefusal> {
        let items = Self::pane_selection_entries(state);
        if items.len() != 1 {
            return Err(ExtractRefusal::Empty);
        }
        let mut sources =
            Self::shell_listing_sources(state, &items).map_err(ExtractRefusal::Unresolvable)?;
        let source = sources.remove(0);
        let initial_dest = source
            .path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok((source.path, source.fs, initial_dest))
    }

    /// Makes an archive row of a cross-FS aggregated listing (`pinned://` / `tag://{id}`) the
    /// extract target (#2113).
    ///
    /// The rows are real entities in separate places, so the FS is looked up per row with
    /// [`Self::cross_fs_listing_sources`] (`Unresolvable` if it cannot be resolved). The default
    /// extract destination is **the folder where the archive sits** — the same convention as
    /// taking out from inside an archive ([`Self::extract_from_open_archive`]), and the current
    /// location (`tag://t1`) is a non-writable place so it cannot be the initial value.
    /// `ExtractJob` writes with `src_fs`, so this default is on the same FS as the archive.
    ///
    /// Archive rows appear only in `tag://{id}` (`pinned://` carries only folders), but the branch
    /// is decided in the one place
    /// [`is_cross_fs_listing`](crate::application::navigator::is_cross_fs_listing) and is not
    /// split further by the kind of listing.
    fn cross_fs_listing_extract_target(
        state: &mut WindowState,
    ) -> Result<ExtractTarget, ExtractRefusal> {
        let items = Self::pane_selection_entries(state);
        if items.len() != 1 {
            return Err(ExtractRefusal::Empty);
        }
        let mut sources =
            Self::cross_fs_listing_sources(state, &items).map_err(ExtractRefusal::Unresolvable)?;
        let source = sources.remove(0);

        // The row's path comes from a TOML string, so the `to_string_lossy` → `from_string` round
        // trip is lossless (see the doc of `cross_fs_listing_compress_target`).
        let vpath = VirtualPath::from_string(&items[0].0.to_string_lossy());
        let initial_dest = tree_node_parent_location(&vpath)
            .map(|p| p.to_input_default())
            .unwrap_or_default();

        Ok((source.path, source.fs, initial_dest))
    }

    /// Takes out only the selected items from the archive that is open (#1364).
    ///
    /// It asks for the extract destination and then **delegates to the existing copy processing**.
    /// The whole-archive extract ([`ExtractJob`]) is not widened into a partial extract because the
    /// per-format crates can stream only by "opening the archive once and going sequentially from
    /// the start" (#1275) and have no entry point that writes out only the chosen ones. With a
    /// copy, the browsing-side provider can be used as is, and progress, Undo, overwrite
    /// confirmation, and tag following ride the existing route.
    ///
    /// # Always ask, rather than using the opposite pane
    ///
    /// A copy (`IDM_EDIT_COPY`) silently carries to the opposite side's current folder when there
    /// are 2 panes, but this one **always asks for the extract destination**. "Extract" starts as
    /// an operation that decides where to take things out, so if where it goes changed depending on
    /// the contents of the opposite pane, it would not be known before the operation where it
    /// comes out.
    ///
    /// # A single root is not stripped
    ///
    /// The whole-archive extract has "if the contents are a single folder, do not create that
    /// level" (#1364), but this does not. Since the user names the items, silently stripping the
    /// chosen folder goes against their intent — if there is a level they want to get rid of, they
    /// can enter it and select again.
    ///
    /// [`ExtractJob`]: crate::application::job_manager::jobs::ExtractJob
    fn extract_from_open_archive(state: &mut WindowState, window: HWND, current: &VirtualPath) {
        // The target is **only the listing's selection** (the same convention as the whole-archive
        // extract). The tree can point to a folder outside the archive, so taking from it here
        // would turn "extract" into a copy of a different place.
        let items = Self::pane_selection_entries(state);
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        let src_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();
        let sources = Self::same_fs_sources(&items, &src_fs);

        // The default extract destination is **the folder where the archive file sits**. The
        // current location (inside the archive) cannot be the initial value (anything other than
        // ZIP, and nested archives, are read-only, and even for ZIP it is not the default extract
        // destination). Even for a nested archive, it goes back to the outermost one that has a
        // real entity.
        let initial_dest = current
            .outermost_physical_path()
            .and_then(|p| p.parent())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        Self::post_modal(
            window,
            ModalDialogKind::Extract {
                request: Box::new(ExtractRequest::FromOpenArchive {
                    sources,
                    active_idx,
                    initial_dest,
                }),
            },
        );
    }

    /// Asks for the extract destination and executes (the delivery target of
    /// [`ModalDialogKind::Extract`], #1942).
    ///
    /// The borrow has 3 segments (the same shape as `popup_host`). Only the dialog shown differs
    /// between extracting a whole archive and taking out from inside an archive; the way the
    /// segments are split is the same.
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_extract_dialog(window: HWND, request: ExtractRequest) {
        match request {
            ExtractRequest::WholeArchive {
                path,
                active_fs,
                active_idx,
                initial_dest,
                initially_checked,
            } => unsafe {
                Self::open_whole_archive_extract(
                    window,
                    path,
                    active_fs,
                    active_idx,
                    &initial_dest,
                    initially_checked,
                )
            },
            ExtractRequest::FromOpenArchive {
                sources,
                active_idx,
                initial_dest,
            } => unsafe { Self::open_partial_extract(window, sources, active_idx, &initial_dest) },
        }
    }

    /// Asks for the extract destination of a whole archive and submits the [`ExtractJob`].
    ///
    /// [`ExtractJob`]: crate::application::job_manager::jobs::ExtractJob
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    unsafe fn open_whole_archive_extract(
        window: HWND,
        path: PathBuf,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        active_idx: usize,
        initial_dest: &str,
        initially_checked: bool,
    ) {
        // --- 1. Before opening ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        // --- 2. During the modal: zero borrows ---
        let chosen = ctx
            .dialog_service
            .show_extract_dialog(
                window,
                crate::fl!("toolbar-unpack").as_str(),
                initial_dest,
                initially_checked,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_extract_dialog failed: {}", e);
                None
            })
            .filter(|(p, _)| !p.is_empty());
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some((dest_path_str, skip_single_root)) = chosen {
            // Remember it as the next initial value (the same practice as compress's
            // `last_compress_format`). It is written only when it changed so as not to rewrite the
            // settings file on every press.
            if skip_single_root != initially_checked
                && let Some(repo) = state.services.config_repository.as_ref()
            {
                let mut config = repo.load();
                config.last_extract_skip_single_root = Some(skip_single_root);
                if let Err(e) = repo.save(&config) {
                    log::warn!("failed to save the extract options: {e}");
                }
            }
            let options = crate::domain::archive_format::ExtractOptions { skip_single_root };
            // Expanding an alias and rejecting a synthetic view (#2256) are common to the
            // destination dialogs (#2706).
            let Some(vp) = Self::dest_location_or_warn(state, window, &dest_path_str) else {
                LayoutController::restore_focus(state);
                return;
            };
            let dest_fs_result = state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .navigator
                .resolve_fs(&vp);

            match dest_fs_result {
                Ok(dest_fs) => {
                    // Lower the destination to the FS boundary form (GD/Box use the trailing
                    // file_id, SharePoint a raw URL, etc.). Unified in #778.
                    let dest_path = vp.fs_boundary_path();
                    let archive_name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    state.ui.current_op_label = Some(
                        OpLabel::new(crate::fl!("progress-operation-extract")).with_target(
                            summarize_targets(&[archive_name], Some(&vp.address_bar_path())),
                        ),
                    );
                    Self::with_job_manager(state, |fs| {
                        fs.request_extract_items(path, active_fs, dest_path, dest_fs, options)
                    });
                }
                Err(e) => {
                    log::error!("Failed to resolve destination filesystem: {}", e);
                }
            }
        }
        LayoutController::restore_focus(state);
    }

    /// Asks where to take out from the archive that is open and submits it as a copy (#1364).
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    unsafe fn open_partial_extract(
        window: HWND,
        sources: Vec<TransferSource>,
        active_idx: usize,
        initial_dest: &str,
    ) {
        // --- 1. Before opening ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        let dialog_service = ctx.dialog_service.clone();
        // --- 2. During the modal: zero borrows ---
        // The extract destination is a folder location, so open it with the entry point that has
        // completion (#2317; the same as the whole-archive extract destination).
        let dest_path_str = dialog_service
            .show_folder_input_dialog(
                window,
                crate::fl!("toolbar-unpack").as_str(),
                initial_dest,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_folder_input_dialog failed: {}", e);
                None::<String>
            })
            .filter(|p| !p.is_empty());
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(dest_path_str) = dest_path_str else {
            LayoutController::restore_focus(state);
            return;
        };

        // Expanding an alias and rejecting a synthetic view are common to the destination dialogs
        // (#2706).
        let Some(dest) = Self::dest_location_or_warn(state, window, &dest_path_str) else {
            LayoutController::restore_focus(state);
            return;
        };

        let dest_fs = match state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&dest)
        {
            Ok(fs) => fs,
            Err(e) => {
                log::error!("Failed to resolve destination filesystem: {}", e);
                LayoutController::restore_focus(state);
                return;
            }
        };

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("op-extract-title")));
        // The Undo source is inside the archive and cannot be restored to. **It is a copy, so there
        // is no need to restore either** (the undo holds on the side that removes what was created
        // at the destination).
        //
        // **The source is looked up fixed to the listing.** The target is taken only from the
        // listing, so a form that looks up only the source from the focus location is not left
        // (no entry point reaches it currently — the doc of `selection_src_parent_for`, #2087).
        let undo_src_dir = Self::selection_src_parent_for(state, FocusedPane::ListView);
        // The listing rows have not dropped the archive-internal path, so it can be built from the
        // listing.
        let src_listing = Self::selection_listing_for(state, FocusedPane::ListView);
        let tag_keys = crate::application::tag_follow::source_keys_of(
            Some(&src_listing),
            sources
                .iter()
                .map(|s| (&s.fs, s.path.as_path(), s.name.as_str())),
        );
        Self::submit_transfer(
            state,
            false,
            sources,
            dest,
            dest_fs,
            window,
            undo_src_dir,
            tag_keys,
            PasteFollowUp::default(),
        );
        LayoutController::restore_focus(state);
    }

    /// Resolves the input of the destination dialogs (copy / move, link creation, whole-archive
    /// extract, partial extract) into a destination location (#2706). The confirmation of all 4
    /// entry points goes through here.
    ///
    /// In order: expanding a folder alias (#1461) → parsing into a [`VirtualPath`] → rejecting a
    /// synthetic view (search #482 / tag aggregation #1318). If it fails, it notifies and returns
    /// `None` (restoring the focus is up to the caller). The rule is [`Self::expand_dest_input`].
    fn dest_location_or_warn(state: &WindowState, window: HWND, raw: &str) -> Option<VirtualPath> {
        let sources = crate::presentation::location_alias_sources::AppAliasSources::new(
            state.services.registered_folder_manager.get(),
        );
        let dest = match Self::expand_dest_input(raw, &sources) {
            Ok(dest) => dest,
            Err(e) => {
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window,
                    &crate::fl!("error-title-default"),
                    &e,
                );
                return None;
            }
        };
        let vp = VirtualPath::from_string(&dest);
        if vp.is_synthetic_view() {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-transfer-into-view"),
            );
            return None;
        }
        Some(vp)
    }

    /// Expands the folder alias in the input of a destination dialog (#2706).
    ///
    /// - **Whitespace**: the destination field keeps the contract of not trimming leading and
    ///   trailing whitespace (a name can have whitespace). The trimmed value is used only for the
    ///   alias decision and expansion, and if it is not an alias **the input is returned as is**
    ///   (as in #1894, normalization does not widen the downstream branches).
    /// - **A non-matching alias form** (`/nosuch`, or `~` when home cannot be resolved) is stopped
    ///   with
    ///   [`AppError::LocationAliasNotFound`](crate::domain::error::AppError::LocationAliasNotFound).
    ///   A navigation destination (Goto) falls to root-relative, but a destination involves
    ///   writing, and the transfer / extract jobs create a nonexistent destination along with its
    ///   parents — `/nosuch` would be silently created at the root of the process's current drive,
    ///   and `~` under the cwd. To write it root-relative, start with `\`.
    fn expand_dest_input(
        raw: &str,
        sources: &impl crate::application::location_alias::AliasSources,
    ) -> Result<String, crate::domain::error::AppError> {
        use crate::application::location_alias::{AliasOutcome, alias_form_name, expand};
        let trimmed = raw.trim();
        match expand(trimmed, sources)? {
            AliasOutcome::Expanded(path) => Ok(path),
            AliasOutcome::NotAlias => match alias_form_name(trimmed) {
                // A bare `/$` is a forgotten label. Reporting it as an alias named "$" would not
                // get the point across.
                Some("$") => Err(crate::domain::error::AppError::VolumeLabelNotFound(
                    String::new(),
                )),
                Some(name) => Err(crate::domain::error::AppError::LocationAliasNotFound(
                    name.to_string(),
                )),
                None => Ok(raw.to_string()),
            },
        }
    }

    /// Takes out exactly 1 target for split / join (#868).
    ///
    /// Both target a **single file**, and directories and `..` are dropped (the exclusion of `..`
    /// itself is done centrally by
    /// [`Pane::get_selected_file_items`](crate::presentation::components::pane::Pane::get_selected_file_items);
    /// #1274). The tree selection is not looked at because the target's size and real name are
    /// needed — the tree points only to folders.
    fn single_selected_file(state: &WindowState) -> Option<crate::domain::FileItem> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let mut items = state.ui.pane_manager.panes[active_idx]
            .get_selected_file_items()
            .into_iter()
            .filter(|item| !item.is_dir());
        let first = items.next()?;
        // With 2 or more the target cannot be decided, so do nothing (the same convention as
        // extract #1275).
        items.next().is_none().then_some(first)
    }

    /// Whether the active pane's current folder can be used as the output destination of split /
    /// join (#868).
    ///
    /// **`as_writable()` alone is not enough.** `SearchFileSystem::as_writable()` for a search
    /// result location (`search://`) delegates to the base FS and returns true, but that is a
    /// collection of several real folders and has no real entity to be a write destination (the
    /// same judgment as `has_real_dest` of #873). If passed, it would try to write to the invalid
    /// path `search://…/<name>.001`.
    ///
    /// Compress (#866) does not fall into the same hole because `SearchFileSystem` does **not
    /// delegate** `as_compressible()`, while split / join, which use only generic reads and writes,
    /// need to check it themselves.
    ///
    /// The menu side is also grayed out by `needs_real_dest_target` of `command_registry`, but a
    /// key assigned in `[keybindings]` throws `WM_COMMAND` directly, so this is the last line of
    /// defense.
    fn can_write_to_current(
        state: &WindowState,
        fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> bool {
        let active_idx = state.ui.pane_manager.active_pane_index();
        fs.as_writable().is_some()
            && !state.ui.pane_manager.panes[active_idx]
                .get_current_path()
                .is_synthetic_view()
    }

    /// The "last line of defense" for write-type operations. If `fs` does not support writing, it
    /// shows a warning toast and returns false (#1328).
    ///
    /// Call it **before showing a confirmation dialog or an input dialog**. For delete and rename
    /// with an archive (read-only) open, without this the operation would proceed through the
    /// dialog as usual, reach the job layer's `unsupported_write_err`, and then fail with an I/O
    /// error.
    ///
    /// The menu, the command bar, and the palette are grayed out beforehand by
    /// `needs_writable_target` / `needs_writable_real_dest` of `command_registry`, but a key
    /// assigned in `[keybindings]` throws `WM_COMMAND` directly and so does not go through there
    /// (the same relationship as [`Self::can_write_to_current`] for split / join).
    ///
    /// The decision is only the presence of `as_writable()` and does **not look at** "whether it is
    /// an archive". With #1477 ZIP (a physical archive) became writable
    /// (`ArchiveFileSystem::as_writable()` is `Some`), and this opened automatically without
    /// changing anything. Nested archives and anything other than ZIP are rejected as before.
    pub(in crate::presentation::windows::window_state) fn writable_or_warn(
        state: &mut WindowState,
        fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> bool {
        if fs.as_writable().is_some() {
            return true;
        }
        Self::warn_and_restore(state, crate::fl!("toast-readonly-location"));
        false
    }

    /// The "last line of defense" for creation. If the pane at `pane_index` has a synthetic view as
    /// its current location (a search result, a tag aggregation, etc.,
    /// `VirtualPath::is_synthetic_view()`), it shows a warning toast and returns false. If it is
    /// not a synthetic view, [`Self::writable_or_warn`] checks whether it is read-only (an archive,
    /// etc.) (#2256).
    ///
    /// **The synthetic-view check comes first.** `as_writable()` of a tag aggregation
    /// (`tag://{id}`) returns `None`, so calling `writable_or_warn` first would show "read-only"
    /// and the wording meant for synthetic views (`toast-synthetic-view-not-writable`) would not
    /// appear. `SearchFileSystem::as_writable()` of a search result (`search://`) delegates to the
    /// base FS and returns true — that is a collection of several real folders and has no real
    /// entity to be a write destination — so `writable_or_warn` alone is not enough there either.
    /// If passed, an invalid canonical URL such as `search://…/<name>` / `tag://…` would be handed
    /// to the base FS as is. The judgment is the same as [`Self::can_write_to_current`] (for split
    /// / join).
    ///
    /// **The caller passes the pane to target as `pane_index`.** If the active pane were looked up
    /// again inside, at an entry point like `handle_create_file` where the caller receives the
    /// target pane as the `active_idx` argument, the target of the decision would shift.
    ///
    /// **Duplicate (`handle_duplicate_file`) does not use this** (#2261). In a search result the
    /// duplicate destination is decided as each item's parent folder, and the current location
    /// being a synthetic view is itself not a reason to forbid a duplicate — so it calls only
    /// `writable_or_warn` directly. Always rejecting a synthetic view is a rule only for creation
    /// (where the destination is the current location itself).
    ///
    /// The menu side is also grayed out by `needs_writable_real_dest` /
    /// `needs_duplicatable_target` of `command_registry`, but a `[keybindings]` key throws
    /// `WM_COMMAND` directly and so does not go through there.
    fn real_dest_or_warn(
        state: &mut WindowState,
        pane_index: usize,
        fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> bool {
        if state.ui.pane_manager.panes[pane_index]
            .get_current_path()
            .is_synthetic_view()
        {
            Self::warn_and_restore(state, crate::fl!("toast-synthetic-view-not-writable"));
            return false;
        }
        Self::writable_or_warn(state, fs)
    }

    /// [`Self::writable_or_warn`] for a selection whose items each have their own source FS
    /// (#1644).
    ///
    /// If **even one** is not writable it warns and returns false. A move involves deleting the
    /// source, so if even 1 item that cannot be deleted is mixed in, the move of that selection
    /// does not hold (the same rule as `SrcReadOnly` of `evaluate_drop`). It does not "move only
    /// the writable items" — the set the user chose and what actually moves would diverge.
    pub(super) fn sources_writable_or_warn(
        state: &mut WindowState,
        sources: &[TransferSource],
    ) -> bool {
        if sources.iter().all(|s| s.fs.as_writable().is_some()) {
            return true;
        }
        Self::warn_and_restore(state, crate::fl!("toast-readonly-location"));
        false
    }

    /// Shows a warning toast and returns the focus to the listing (for the early returns of the
    /// write-type guards and split / join).
    pub(super) fn warn_and_restore(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }

    /// Tells the user that the source could not be built (the FS cannot be looked up, or the place
    /// cannot be a source, [`SourceResolveFailure`]) and returns the focus to the listing (#2115).
    ///
    /// The **only outlet** for transfer, link creation, transfer to a registered folder, delete,
    /// compress, extract, rename, and lift. If each entry point held its own wording, a silent
    /// no-op would come back when an entry point is added (delete and compress actually were so).
    /// It is made a modal because that is the presentation that transfer (#1545) was already
    /// using, and because it can also be observed from unit tests through `with_modal_pump`. D&D is
    /// excluded — the allowed/denied state is shown by the cursor (`drop_effect_at`), and the
    /// submission side's policy is to silently ignore anything other than Eligible.
    pub(super) fn notify_source_resolve_failure(
        state: &mut WindowState,
        window: HWND,
        failure: &SourceResolveFailure,
    ) {
        crate::presentation::error_notification::ErrorPresenter::post_message(
            window,
            &crate::fl!("error-title-default"),
            &failure.message(),
        );
        LayoutController::restore_focus(state);
    }

    /// Splits the selected file into parts of the specified size (#868).
    ///
    /// The parts are created in the **current folder** as `<name>.001`, `.002`, … and the original
    /// file is left as it is. The dialog is opened by posting (#1942).
    pub fn handle_split_file(state: &mut WindowState, window: HWND) {
        let Some(item) = Self::single_selected_file(state) else {
            Self::warn_and_restore(state, crate::fl!("toast-split-needs-single-file"));
            return;
        };

        let active_idx = state.ui.pane_manager.active_pane_index();
        // Pass the FS boundary path (the same convention as compress #866).
        let dest_dir = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .fs_boundary_path();
        let active_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();

        // For a place that cannot be written to (inside an archive, a search result, etc.), report
        // that it is unavailable before showing the dialog (#468).
        if !Self::can_write_to_current(state, &active_fs) {
            Self::warn_and_restore(state, crate::fl!("toast-split-unsupported"));
            return;
        }

        Self::post_modal(
            window,
            ModalDialogKind::Split {
                request: Box::new(SplitRequest {
                    item,
                    dest_dir,
                    active_fs,
                }),
            },
        );
    }

    /// Asks for the split conditions and submits the job (the delivery target of
    /// [`ModalDialogKind::Split`], #1942).
    ///
    /// The borrow has 3 segments (the same shape as `popup_host`).
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_split_dialog(window: HWND, request: SplitRequest) {
        use crate::domain::split_size::{DEFAULT_PRESET_INDEX, PRESETS, parse_split_size};

        let SplitRequest {
            item,
            dest_dir,
            active_fs,
        } = request;

        // --- 1. Before opening ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        let initial_size = PRESETS[DEFAULT_PRESET_INDEX].display_with_note(
            PRESETS[DEFAULT_PRESET_INDEX]
                .note_key
                .map(crate::infrastructure::i18n::tr)
                .as_deref(),
        );
        let choices: Vec<String> = PRESETS
            .iter()
            .map(|p| {
                p.display_with_note(p.note_key.map(crate::infrastructure::i18n::tr).as_deref())
            })
            .collect();

        // --- 2. During the modal: zero borrows ---
        let chosen = ctx
            .dialog_service
            .show_split_dialog(
                window,
                crate::fl!("op-split-title").as_str(),
                &item.name,
                &initial_size,
                &choices,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_split_dialog failed: {}", e);
                None
            })
            .filter(|(name, _)| !name.is_empty());

        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some((base_name, size_text)) = chosen else {
            LayoutController::restore_focus(state);
            return;
        };

        // A size that cannot be read returns here without starting a job. If made a job, the
        // progress dialog would open for an instant and then fail, and what to fix would be hard
        // to convey.
        let Some(part_size) = parse_split_size(&size_text) else {
            Self::warn_and_restore(
                state,
                crate::fl!("toast-split-invalid-size", size = size_text.clone()),
            );
            return;
        };

        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-split"))
                .with_target(summarize_targets(std::slice::from_ref(&item.name), None)),
        );
        Self::with_job_manager(state, |jm| {
            jm.request_split_file(
                item.path, active_fs, dest_dir, base_name, item.size, part_size, size_text,
            )
        });
        LayoutController::restore_focus(state);
    }

    /// Joins the serial parts with the same base name as the selected part into 1 file (#868).
    ///
    /// Even if a middle part is selected, the join starts from `.001`. If the serial numbers have a
    /// gap, the job side stops with
    /// [`AppError::SplitPartsMissing`](crate::domain::error::AppError::SplitPartsMissing) (no
    /// half-finished file is created). The dialog is opened by posting (#1942).
    pub fn handle_join_files(state: &mut WindowState, window: HWND) {
        use crate::domain::split_size::parse_part_name;

        let Some(item) = Self::single_selected_file(state) else {
            Self::warn_and_restore(state, crate::fl!("toast-join-needs-single-file"));
            return;
        };

        // A name that is not a serial part returns here. The default output name cannot be made,
        // and even as a job the conclusion would be the same.
        let Some((base, _)) = parse_part_name(&item.name) else {
            Self::warn_and_restore(
                state,
                crate::fl!("toast-join-not-a-part", name = item.name.clone()),
            );
            return;
        };
        let default_name = base.to_string();

        let active_idx = state.ui.pane_manager.active_pane_index();
        let dest_dir = state.ui.pane_manager.panes[active_idx]
            .get_current_path()
            .fs_boundary_path();
        let active_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();

        if !Self::can_write_to_current(state, &active_fs) {
            Self::warn_and_restore(state, crate::fl!("toast-join-unsupported"));
            return;
        }

        Self::post_modal(
            window,
            ModalDialogKind::Join {
                first_part: item.name,
                default_name,
                dest_dir,
                active_fs,
            },
        );
    }

    /// Asks for the name after joining and submits the job (the delivery target of
    /// [`ModalDialogKind::Join`], #1942).
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_join_dialog(
        window: HWND,
        first_part: String,
        default_name: String,
        dest_dir: PathBuf,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) {
        // --- 1. Before opening ---
        let Some(ctx) = (unsafe { popup_host::state_of(window) })
            .map(|state| OperationContext::from_state(state))
        else {
            return;
        };
        // --- 2. During the modal: zero borrows ---
        let out_name = ctx
            .dialog_service
            .show_input_dialog(
                window,
                crate::fl!("op-join-title").as_str(),
                &default_name,
                ctx.history,
                ctx.font,
                ctx.history_manager,
                ctx.registered_folder_manager,
            )
            .unwrap_or_else(|e| {
                log::error!("show_input_dialog failed: {}", e);
                None::<String>
            })
            .filter(|name| !name.is_empty());
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(out_name) = out_name {
            state.ui.current_op_label = Some(
                OpLabel::new(crate::fl!("progress-operation-join"))
                    .with_target(summarize_targets(std::slice::from_ref(&out_name), None)),
            );
            Self::with_job_manager(state, |jm| {
                jm.request_join_files(first_part, active_fs, dest_dir, out_name)
            });
        }
        LayoutController::restore_focus(state);
    }

    pub fn handle_file_op_cancel(
        state: &mut WindowState,
        id: crate::application::job_manager::JobId,
    ) {
        if let Some(jm) = state.services.job_manager.as_ref() {
            jm.request_cancel(id);
        }
    }

    /// Restores the selected Recycle Bin items to their original locations (#563 / #1326).
    ///
    /// It does not start a job = it has no completion notification, so the recording into the
    /// history is also done here (#1784). If not recorded, the `Z` right after would undo the
    /// unrelated operation before it (the pillar of #541; the same failure as #1758 / #1765). It
    /// is recorded **only when it has been confirmed that something was actually restored** —
    /// `undelete` returns `Ok` even if the conflict dialog is canceled, so it is decided not by the
    /// return value but by the results ([`RestoreOutcome::restored_any`]).
    ///
    /// [`RestoreOutcome::restored_any`]: crate::domain::file_system::RestoreOutcome::restored_any
    pub fn handle_restore_items(state: &mut WindowState, window: HWND) {
        let paths = Self::get_selected_paths(state);
        if paths.is_empty() {
            // Restore the focus for the same reason as compress (#1274). In the Recycle Bin
            // listing too, a state where the cursor is only on `..` arrives here.
            LayoutController::restore_focus(state);
            return;
        }

        let active_idx = state.ui.pane_manager.active_pane_index();
        let active_fs = state.ui.pane_manager.panes[active_idx].get_current_fs();

        if let Some(shell_fs) = active_fs.as_shell_actionable() {
            let (outcome, result) = shell_fs.restore_items(&paths, Some(window.0 as isize));
            // Record also a run that restored only part and ended with `Err` — the part that was
            // restored has actually moved (#1764).
            if outcome.restored_any {
                UndoController::record_forward_opaque(state, file_op::RESTORE_ITEMS);
            }
            if let Err(e) = result {
                let title = crate::fl!("error-title-with-op", opname = "restore");
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window, &title, &e,
                );
            }
        }

        // This is the cleanup of a synchronous execution, a route that has no completion
        // notification (job_id / op_type). It does not consume the tree-derived submission record
        // (that is consumed when the corresponding job completes).
        Self::refresh_ui_after_op(state, window, None);
    }

    /// Restores all items of the Recycle Bin to their original locations (#1326).
    ///
    /// The target is everything in the Recycle Bin regardless of the selection, so unlike
    /// [`Self::handle_restore_items`] it does not look at the listing's selection. The enumeration
    /// of the targets and the restore run on the job's worker thread — the Recycle Bin can reach
    /// over 3300 items as measured (#1571), and enumerating on the UI thread would freeze it.
    ///
    /// The FS uses [`shell_fs`](crate::presentation::windows::window_state::Services) rather than
    /// the current folder, because the target is the Recycle Bin itself and does not depend on what
    /// the active pane has open.
    ///
    /// The history is recorded by the completion-notification side (#1784). The job carries the
    /// results in `TransferUndoInfo::changed_any`, and `UndoController::has_mutation_evidence`
    /// looks at only that — this command **can be run even with an empty Recycle Bin**, so using
    /// success as a proxy for an actual change would record into the history even when there is
    /// not a single item.
    pub fn handle_restore_all_items(state: &mut WindowState, window: HWND) {
        let shell_fs = state.services.shell_fs.clone();
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("progress-operation-restore-all")));
        Self::with_job_manager(state, |jm| {
            Some(jm.request_restore_all_items(shell_fs, Some(window.into())))
        });
        LayoutController::restore_focus(state);
    }

    /// Empties the Recycle Bin (#1326).
    ///
    /// The confirmation, progress, and completion sound are produced by the shell, so the app-side
    /// confirmation dialog is not stacked on top. It runs synchronously (on the UI thread) because
    /// the user does not do other operations while the shell's confirmation dialog is shown
    /// modally — if put on a job, only the confirmation dialog would float up from a different
    /// thread.
    ///
    /// It does not start a job = it has no completion notification, so the recording into the
    /// history is also done here (#1765).
    pub fn handle_empty_recycle_bin(state: &mut WindowState, window: HWND) {
        let shell_fs = state.services.shell_fs.clone();
        if let Some(shell) = shell_fs.as_shell_actionable() {
            let (outcome, result) = shell.empty_recycle_bin(Some(window.0 as isize));
            // It is a permanent deletion and cannot be undone. Only when it was actually emptied,
            // **record only the entry** (#1765). `SHEmptyRecycleBin` returns `Ok` even on cancel,
            // so it is decided by the results rather than the return value — if recorded even on
            // cancel, `Z` would be blocked by an operation that did nothing.
            if outcome.deleted_any {
                UndoController::record_forward_opaque(state, file_op::DELETE_ITEMS);
            }
            if let Err(e) = result {
                let title = crate::fl!("error-title-with-op", opname = "empty-recycle-bin");
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window, &title, &e,
                );
            }
        }

        // Do not leave the emptied Recycle Bin open as it was (it runs synchronously so no
        // completion notification comes). Re-enumerate **only when the Recycle Bin is open**. This
        // command can be run from anywhere (`enabled: always`), so re-enumerating unconditionally
        // would force an unrelated enumeration when the current location is SMB / a cloud —
        // `Path::exists()` was measured blocking for tens of seconds on SMB (#1198).
        if state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .get_current_path()
            .is_recycle_bin()
        {
            Self::refresh_ui_after_op(state, window, None);
        } else {
            LayoutController::restore_focus(state);
        }
    }

    /// Opens the restore screen of the Virtual Trash (#2714). It posts rather than opening — this
    /// is a context holding `&mut WindowState`, and running a modal loop would overlap the borrow
    /// that a re-entered `wnd_proc` creates (#1942).
    ///
    /// The behavior of opening the set-aside folder in the listing (this command's original
    /// behavior from #1434) was moved to the screen's "Open folder"
    /// ([`Self::open_virtual_trash_folder`]).
    pub fn handle_go_virtual_trash(_state: &mut WindowState, window: HWND) {
        Self::post_modal(window, ModalDialogKind::VirtualTrash);
    }

    /// Opens the Virtual Trash's set-aside folder (#1434) in the active pane (the restore screen's
    /// "Open folder").
    ///
    /// The set-aside folder is a local folder next to the exe, so the existence check may be done
    /// on the UI thread. When it does not exist yet (nothing has ever been set aside), it tells the
    /// user with a toast **without creating it**.
    pub fn open_virtual_trash_folder(state: &mut WindowState, window: HWND) {
        let dir = crate::infrastructure::app_paths::virtual_trash_dir();
        Self::open_virtual_trash_at(state, window, dir);
    }

    /// Restores the set-asides chosen on the restore screen to their original locations (#2714).
    /// One job per set-aside unit.
    ///
    /// The original FS is looked up with the active pane's navigator from the location recorded in
    /// the manifest. A unit that cannot be looked up, such as one whose connection is not
    /// registered (`ConnectionNotRegistered`), is **not submitted** and is reported together with
    /// the item names — the set-aside side is not touched, so it can be restored after connecting
    /// and reopening.
    ///
    /// No history context is attached. On completion it is recorded as `Opaque` (the real change
    /// of `RESTORE_ITEMS`, #1784) — there is no inverse operation that removes what was restored,
    /// but if not recorded, the `Z` right after would undo the unrelated operation before it (the
    /// pillar of #541).
    pub fn submit_virtual_trash_restore(
        state: &mut WindowState,
        window: HWND,
        groups: Vec<crate::presentation::components::virtual_trash::RestoreGroup>,
        local_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        for group in groups {
            let resolved = state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .navigator
                .resolve_fs(&group.location);
            let fs = match resolved {
                Ok(fs) => fs,
                Err(e) => {
                    let title = crate::fl!(
                        "virtual-trash-error-restore-title",
                        names = summarize_targets(&group.names, None)
                    );
                    crate::presentation::error_notification::ErrorPresenter::post_notify(
                        window, &title, &e,
                    );
                    continue;
                }
            };
            state.ui.current_op_label = Some(OpLabel::new(crate::fl!("op-restore-title")));
            if let Some(label) = state.ui.current_op_label.as_mut() {
                label.target = Some(summarize_targets(&group.names, None));
            }
            let local_fs = local_fs.clone();
            Self::with_job_manager(state, |jm| {
                jm.request_restore_virtual_trash(
                    group.items,
                    Vec::new(),
                    fs,
                    local_fs,
                    Some(window.into()),
                )
            });
        }
        LayoutController::restore_focus(state);
    }

    /// The restore screen's "Delete" and "Empty all" (#2714). The confirmation has been done.
    ///
    /// The contents of the Virtual Trash are not the user's real entities, so they are not recorded
    /// into the history (`DISCARD_VIRTUAL_TRASH` is not a recorded target). If recorded, the `Z`
    /// for the preceding deletion would be blocked by an unrelated cleanup.
    pub fn submit_virtual_trash_discard(
        state: &mut WindowState,
        window: HWND,
        targets: Vec<PathBuf>,
        root: PathBuf,
        local_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) {
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("op-discard-virtual-trash-title")));
        Self::with_job_manager(state, |jm| {
            jm.request_discard_virtual_trash(targets, root, local_fs, Some(window.into()))
        });
        LayoutController::restore_focus(state);
    }

    fn open_virtual_trash_at(state: &mut WindowState, window: HWND, dir: PathBuf) {
        if !dir.is_dir() {
            use crate::presentation::components::toast_notification::ToastOptions;
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!(
                    "toast-virtual-trash-not-created"
                )));
            }
            LayoutController::restore_focus(state);
            return;
        }
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_to_path(
            state,
            window,
            active_idx,
            VirtualPath::Physical(dir),
            Some(String::new()),
        );
    }

    /// Opens the Recycle Bin in the active pane (#1326).
    ///
    /// Navigates by the ordinary navigation route to the same destination as the tree's Recycle Bin
    /// node (`VirtualPath::Shell`). A second entry point so that restore can be reached even when
    /// the tree is hidden.
    pub fn handle_go_recycle_bin(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_to_path(
            state,
            window,
            active_idx,
            crate::domain::virtual_path::VirtualPath::Shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ),
            Some(String::new()),
        );
    }
}

/// Builds the location of the created folder (`name` under `parent`) from the real paths of each
/// level, `chain` (in order from nearest the parent, with the created folder at the end) (#1412 /
/// #1483).
///
/// `name` is of the form `a\b\c` for a hierarchy input of 1 item (#1365), and `chain` has the same
/// number of levels. The children are joined **one level at a time, with that level's real path**
/// — passing `a\b` whole to `join` would become a single name containing `\` on a connection file
/// system, and building the intermediate levels from names alone would let levels without a real
/// id mix into the ancestor chain on an id-based cloud (Google Drive / Box), so the destination
/// reached by going back with `..` or the breadcrumbs could not be enumerated.
///
/// When the number of levels does not match (a single creation whose name contains no
/// separator), the end is joined with the whole name.
pub(super) fn created_dir_location(
    parent: &VirtualPath,
    chain: &[PathBuf],
    name: &str,
) -> VirtualPath {
    let segments: Vec<&str> = name.split('\\').collect();
    if segments.len() == chain.len() {
        return segments
            .iter()
            .zip(chain)
            .fold(parent.clone(), |dir, (seg, actual)| {
                dir.child_for_listing_item(&actual.to_string_lossy(), seg)
            });
    }
    let last = chain
        .last()
        .map(|p| p.to_string_lossy())
        .unwrap_or_default();
    parent.child_for_listing_item(&last, name)
}

/// Unzips a list of `(path, display name)` into 2 lists in the same order (used on routes where all
/// items are on the same FS).
fn unzip_items(items: Vec<(PathBuf, String)>) -> (Vec<PathBuf>, Vec<String>) {
    items.into_iter().unzip()
}

/// Unzips the item list into `(list of paths, list of display names)` (for routes that do not need
/// the FS, such as shortcut creation).
fn unzip_sources(sources: &[TransferSource]) -> (Vec<PathBuf>, Vec<String>) {
    sources
        .iter()
        .map(|s| (s.path.clone(), s.name.clone()))
        .unzip()
}

/// The parent folder shared by the selected rows of a Shell listing (`shell:Desktop`, etc.)
/// (#2408 / #2414).
///
/// The rows are real paths, and `shell:Desktop` mixes the user's and the public desktops. `Some`
/// only when the parents of all rows agree; `None` if they split, a row has no parent, or there are
/// no rows (the rule is exactly [`common_parent`]).
fn shell_listing_common_parent(items: &[SelectionEntry]) -> Option<PathBuf> {
    let paths: Vec<PathBuf> = items.iter().map(|(p, _, _, _)| p.clone()).collect();
    common_parent(&paths)
}

/// Returns the parent when all elements of `paths` have the same parent directory. `None` when
/// empty, parentless, or the parents split. Used to fix the Undo restore destination of an
/// external drop's (#588) move (reversible only with a single parent).
fn common_parent(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut iter = paths.iter().map(|p| p.parent());
    let first = iter.next().flatten()?;
    if iter.all(|p| p == Some(first)) {
        Some(first.to_path_buf())
    } else {
        None
    }
}

/// The default copy/move decision for a drop without modifiers. Move if on the same FS and the same
/// volume (drive); otherwise copy. When the volume cannot be determined (non-local, etc.), move if
/// on the same FS.
///
/// **Looks at all sources** (#1644 review P2). A single selection can span several volumes — in a
/// cross-FS aggregated listing (`pinned://`) pins at `C:\…` and `D:\…` can be selected together,
/// and both are on the shared local FS so `same_fs` is true. If decided by the first item alone,
/// when the destination is `C:\dest` **the result changes with the order** (if C: is first, the
/// whole batch is a move = the sources of the D: items disappear too; if D: is first, a copy). If
/// even one is on a different volume, fall to copy.
///
/// The effect is decided as one for the whole selection (Explorer does the same). If move/copy were
/// mixed per item, the single effect that the allowed/denied cursor presents and the actual
/// operation would disagree.
fn default_is_move<'a>(
    same_fs: bool,
    srcs: impl IntoIterator<Item = &'a std::path::Path>,
    dst: &std::path::Path,
) -> bool {
    if !same_fs {
        return false;
    }
    let Some(dest_volume) = volume_of(dst) else {
        // If the destination's volume is unknown (non-local), it is the same FS, so move.
        return true;
    };
    srcs.into_iter().all(|p| match volume_of(p) {
        Some(v) => v.eq_ignore_ascii_case(&dest_volume),
        // A source whose volume cannot be determined is regarded as the same as the destination
        // (the same as before).
        None => true,
    })
}

/// Whether the move of a paste (#873) **has completed for all top-level items** (Win32-independent,
/// pure).
///
/// Even if the job result is `Ok`, it does not necessarily mean "everything was moved". The
/// streaming route returns `Ok(())` even if there is a conflict `Skipped` or a directory
/// `CopiedPartial`, and on the native route too a partial skip only shortens the actual
/// destination count while the job itself succeeds. On either route **only the top-level items
/// that were transferred completely** are put into `TransferUndoInfo.items`, so the count matching
/// the `top_level` at submission is the basis for "the destinations of all items were made".
///
/// In addition, `move_source_retained` (the intermediate state where deleting the source failed and
/// "it is copied but the source also remains") is rejected. In this state the move has not
/// completed, so completion must not be reported to the cut source.
///
/// An overwrite (`overwrote`) merely cannot be undone while the move itself holds, so it is not
/// looked at here (making `clean` a condition would make it impossible to report on an ordinary
/// overwriting paste).
///
/// When it cannot be determined (there is no `transfer_undo`), **do not report**. A miss only
/// leaves the cut source's display, but a mistaken report would treat even items that were not
/// moved as completed.
/// Whether the `path` / `fs` pair is a local physical folder (writable) (#882 / #884 / #1367).
/// [`FileOperationController::local_physical_dest_ok`] decides the current folder, and smart
/// paste decides the paste destination (which may be a selected folder), with this single
/// function. The Recycle Bin (`VirtualPath::Shell`) shares the local FS, so it is excluded on the
/// path-kind side.
fn is_local_physical_dest(
    path: &VirtualPath,
    fs: &std::sync::Arc<dyn crate::domain::FileSystem>,
    local_fs: &dyn crate::domain::FileSystem,
) -> bool {
    path.is_physical() && is_same_filesystem(fs.as_ref(), local_fs) && fs.as_writable().is_some()
}

pub(super) fn paste_move_completed(
    top_level: usize,
    info: Option<&crate::application::job_manager::TransferUndoInfo>,
) -> bool {
    match info {
        Some(i) => i.items.len() == top_level && !i.move_source_retained,
        None => false,
    }
}

/// The volume (drive) prefix string at the start of a path. `None` for anything other than a local
/// absolute path.
fn volume_of(p: &std::path::Path) -> Option<String> {
    use std::path::Component;
    match p.components().next() {
        Some(Component::Prefix(pre)) => Some(pre.as_os_str().to_string_lossy().to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::modal_pump::with_modal_pump;
    use std::path::Path;

    /// #1987: The transfer confirmation text opens up bidirectional control characters.
    ///
    /// `fl!` uses `set_use_isolating(false)` (`i18n.rs`), so it does not wrap inserted values in
    /// FSI/PDI. If `U+202E` stays in a name, **it reverses everything after it, including the
    /// destination path**, and the text reads "Move `photoexe.png` to `…\pmeT\`?", a sentence in
    /// which both the name and the destination are false. This is the last screen that decides
    /// whether the transfer is allowed, so it gets the same treatment as the overwrite
    /// confirmation and the delete confirmation.
    #[test]
    fn the_transfer_confirmation_opens_bidi_controls() {
        use crate::domain::FileSystem;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        // If uninitialized, `fl!` returns the message ID as is and `{$name}` is not expanded
        // (i.e. we cannot check which spelling was put in). If it is already initialized, the
        // error can be ignored.
        crate::tests::i18n::init_i18n();

        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let sources = TransferSource::all_from(
            vec![PathBuf::from("C:\\src\\photo\u{202E}gnp.exe")],
            vec!["photo\u{202E}gnp.exe".to_string()],
            &fs,
        );
        let (_, message) = FileOperationController::transfer_confirm_text(
            true,
            &sources,
            &VirtualPath::from_string("D:\\dest"),
        );
        assert!(message.contains("photo<U+202E>gnp.exe"), "{message}");
        assert!(
            !message.contains('\u{202E}'),
            "control character left in the text"
        );
    }

    /// The destination spelling is opened up too (PR#2070 review). A Windows folder name can
    /// contain `U+202E`, so a malicious current name can reverse how the confirmation text reads
    /// from the destination onward (for a lift, "delete the emptied folder"). It is checked in
    /// four combinations: plain transfer and lift, one item and several.
    #[test]
    fn the_transfer_confirmation_opens_bidi_controls_in_the_destination() {
        use crate::domain::FileSystem;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();

        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let dest = VirtualPath::from_string("D:\\dest\u{202E}pmet");
        let plain = TransferSource::all_from(
            vec![PathBuf::from("C:\\src\\a"), PathBuf::from("C:\\src\\b")],
            vec!["a".to_string(), "b".to_string()],
            &fs,
        );
        let lifted: Vec<TransferSource> = plain
            .iter()
            .cloned()
            .map(|s| s.with_descend(Some(Descend::Lift)))
            .collect();
        for sources in [&plain[..1], &plain[..], &lifted[..1], &lifted[..]] {
            let (_, message) = FileOperationController::transfer_confirm_text(true, sources, &dest);
            assert!(message.contains("dest<U+202E>pmet"), "{message}");
            assert!(
                !message.contains('\u{202E}'),
                "control character left in the destination: {message}"
            );
        }
    }

    /// [`FileOperationController::lifts_contents`] looks only at the sequence that carries
    /// [`Descend::Lift`] (#1439). `Flatten` and `None` are a flatten copy / a plain transfer and
    /// must not drag the lift confirmation along.
    #[test]
    fn lifts_contents_sees_only_the_lift_instruction() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let base = TransferSource::all_from(
            vec![PathBuf::from("C:\\src\\dir")],
            vec!["dir".to_string()],
            &fs,
        );

        let lift: Vec<TransferSource> = base
            .clone()
            .into_iter()
            .map(|s| s.with_descend(Some(Descend::Lift)))
            .collect();
        assert!(
            FileOperationController::lifts_contents(&lift),
            "a sequence carrying Lift should be true"
        );

        let flatten: Vec<TransferSource> = base
            .clone()
            .into_iter()
            .map(|s| s.with_descend(Some(Descend::Flatten { separator: '_' })))
            .collect();
        assert!(
            !FileOperationController::lifts_contents(&flatten),
            "a sequence carrying Flatten should be false"
        );

        assert!(
            !FileOperationController::lifts_contents(&base),
            "a sequence without descend should be false"
        );
    }

    /// The confirmation text of a lift (#1439) uses its own wording (`confirm-lift*`) (#1439).
    ///
    /// Fails when: the plain move wording (`confirm-transfer-move*`) is chosen (it does not
    /// convey that "the emptied folder is deleted").
    #[test]
    fn the_confirm_text_names_the_lift_when_a_source_lifts() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let dest = VirtualPath::from_string("C:\\dest");

        let one: Vec<TransferSource> = TransferSource::all_from(
            vec![PathBuf::from("C:\\src\\dir")],
            vec!["dir".to_string()],
            &fs,
        )
        .into_iter()
        .map(|s| s.with_descend(Some(Descend::Lift)))
        .collect();
        let (title, body) = FileOperationController::transfer_confirm_text(true, &one, &dest);
        assert_eq!(title, crate::fl!("confirm-lift-title"));
        assert!(body.contains("dir"), "{body}");
        assert!(body.contains("C:\\dest"), "{body}");

        let many: Vec<TransferSource> = TransferSource::all_from(
            vec![PathBuf::from("C:\\src\\a"), PathBuf::from("C:\\src\\b")],
            vec!["a".to_string(), "b".to_string()],
            &fs,
        )
        .into_iter()
        .map(|s| s.with_descend(Some(Descend::Lift)))
        .collect();
        let (title, body) = FileOperationController::transfer_confirm_text(true, &many, &dest);
        assert_eq!(title, crate::fl!("confirm-lift-title"));
        assert!(body.contains('2'), "{body}");
    }

    /// Making the shortcut creation plan (#882, #590) unique. The base name follows Explorer:
    /// "`<original name> - Shortcut.lnk`", and it must collide with neither an **existing
    /// `.lnk`** nor **the names already settled within the same operation**. The sequence number
    /// has to be settled before submission (so that Undo can identify the created items, the
    /// same policy as #541), so `fs.exists` alone is not enough and `taken` is checked too.
    #[test]
    fn plan_shortcuts_numbers_around_existing_and_planned() {
        use crate::tests::mocks::MockFileSystem;

        crate::tests::i18n::init_i18n();
        // The suffix comes from i18n (`shortcut-name-suffix`), so the expected values are built
        // from the same value.
        let suffix = crate::fl!("shortcut-name-suffix");
        let existing = format!("C:\\dir\\a.txt{suffix}.lnk");
        let fs = MockFileSystem::new(vec![existing.as_str()]);

        let targets = vec![
            (PathBuf::from("C:\\src\\a.txt"), "a.txt".to_string()),
            // One more with the same name. It does not exist yet, but `taken` avoids the collision.
            (PathBuf::from("C:\\other\\a.txt"), "a.txt".to_string()),
        ];
        let plan =
            FileOperationController::plan_shortcuts(&fs, std::path::Path::new("C:\\dir"), &targets);

        assert_eq!(
            plan,
            vec![
                (
                    PathBuf::from("C:\\src\\a.txt"),
                    PathBuf::from(format!("C:\\dir\\a.txt{suffix} (2).lnk")),
                ),
                (
                    PathBuf::from("C:\\other\\a.txt"),
                    PathBuf::from(format!("C:\\dir\\a.txt{suffix} (3).lnk")),
                ),
            ],
            "the sequence number should avoid both the existing `.lnk` and the planned ones"
        );
    }

    /// The numbering rule for file names made from a template (#884). The number goes **before
    /// the extension**.
    ///
    /// If it were appended at the end, the name would become `新しいテキスト ドキュメント.txt (2)`,
    /// the extension would change and the file association would be lost (Explorer gives
    /// `... (2).txt`). The pure function that does not touch i18n is verified directly — `fl!`
    /// returns the key string when the translation loader is uninitialized, so verifying with the
    /// base name included would make a single run of the test flaky depending on whether another
    /// test initialized the loader (PR #1067 review P2).
    #[test]
    fn unique_name_with_stem_inserts_counter_before_extension() {
        let stem = "新しいテキスト ドキュメント";
        let base = FileOperationController::unique_name_with_stem(stem, ".txt", |_| false);
        assert_eq!(base, "新しいテキスト ドキュメント.txt");

        // If the base and (2) already exist, it advances to (3).
        let taken = [base.clone(), format!("{stem} (2).txt")];
        let next = FileOperationController::unique_name_with_stem(stem, ".txt", |n| {
            taken.iter().any(|t| t == n)
        });
        assert_eq!(next, "新しいテキスト ドキュメント (3).txt");
    }

    /// It must not break even for a base name without an extension (`ShellNew` exists only under
    /// an extension key, so this does not happen in practice, but it shows that the naming rule
    /// does not depend on whether there is an extension).
    #[test]
    fn unique_name_with_stem_handles_dotless_extension() {
        let first = FileOperationController::unique_name_with_stem("Thing", "", |_| false);
        assert_eq!(first, "Thing");
        let second =
            FileOperationController::unique_name_with_stem("Thing", "", |n| n == first.as_str());
        assert_eq!(second, "Thing (2)");
    }

    /// The base name prefers `ShellNew\ItemName` (#884). The i18n "New …" is the fallback for
    /// when there is no `ItemName`.
    #[test]
    fn unique_template_name_prefers_registry_item_name() {
        use crate::domain::shell_new::{ShellNewContent, ShellNewTemplate};

        let template = ShellNewTemplate {
            extension: ".zip".to_string(),
            display_name: "圧縮 (zip 形式) フォルダー".to_string(),
            item_name: Some("新しい圧縮された (ZIP) フォルダー".to_string()),
            content: ShellNewContent::Data(vec![]),
        };
        assert_eq!(
            FileOperationController::unique_template_name(&template, |_| false),
            "新しい圧縮された (ZIP) フォルダー.zip",
            "use ItemName, not the menu display name (display_name)"
        );
    }

    /// The history of a template creation must keep the contents (#884, PR #1067 review P1).
    ///
    /// If it is recorded as `CreateKind::File`, Redo falls to `request_create_file` (creating an
    /// empty file), and a `.zip` or an Office template turns into 0 bytes on Undo → Redo. A mix-up
    /// on the `submit_forward` side is prevented by the compiler because the enumeration is
    /// exhaustive, but **which kind to record with** is not.
    #[test]
    fn template_create_record_keeps_template_for_redo() {
        use crate::domain::shell_new::{ShellNewContent, ShellNewTemplate};
        use crate::presentation::windows::window_state::undo_controller::CreateKind;
        use crate::tests::mocks::MockFileSystem;

        let template = ShellNewTemplate {
            extension: ".zip".to_string(),
            display_name: "圧縮 (zip 形式) フォルダー".to_string(),
            item_name: Some("新しい圧縮された (ZIP) フォルダー".to_string()),
            content: ShellNewContent::Data(vec![0x50, 0x4B, 0x05, 0x06]),
        };
        let record = FileOperationController::template_create_record(
            std::sync::Arc::new(MockFileSystem::new(vec![])),
            std::path::Path::new("C:\\dir"),
            std::path::Path::new("C:\\dir\\new.zip"),
            "new.zip",
            &template,
        );

        let OperationRecord::Create { kind, .. } = record else {
            panic!("must be recorded as a Create record");
        };
        match kind {
            CreateKind::FromTemplate {
                parent,
                template: kept,
            } => {
                assert_eq!(parent, PathBuf::from("C:\\dir"));
                assert_eq!(
                    kept.content,
                    ShellNewContent::Data(vec![0x50, 0x4B, 0x05, 0x06]),
                    "hold the whole template so that Redo can write back the same contents"
                );
            }
            _ => panic!("must be recorded as FromTemplate (otherwise Redo makes an empty file)"),
        }
    }

    /// The created item of a smart paste (#1367) is named with the format's base plus the
    /// extension, advanced to `(2)` on a collision, and the record holds **the pasted bytes
    /// themselves** in `FromTemplate` (Redo writes back the same contents).
    /// Destination check of a smart paste (#1367). Only a physical path on the local FS passes;
    /// another FS and a shell namespace that shares the local FS (the Recycle Bin and so on) are
    /// rejected.
    #[test]
    fn local_physical_dest_needs_local_fs_and_physical_path() {
        use crate::tests::mocks::MockFileSystem;

        let local: std::sync::Arc<dyn crate::domain::FileSystem> =
            std::sync::Arc::new(MockFileSystem::new(vec![]));
        let other: std::sync::Arc<dyn crate::domain::FileSystem> =
            std::sync::Arc::new(MockFileSystem::new(vec![]));
        let dir = VirtualPath::Physical(PathBuf::from(r"C:\dir"));
        assert!(is_local_physical_dest(&dir, &local, local.as_ref()));
        assert!(
            !is_local_physical_dest(&dir, &other, local.as_ref()),
            "never create into another FS (cloud, archive)"
        );
        assert!(
            !is_local_physical_dest(
                &VirtualPath::Shell("shell:RecycleBinFolder".to_string()),
                &local,
                local.as_ref()
            ),
            "reject a shell namespace that shares the local FS by its path kind"
        );
    }

    #[test]
    fn smart_paste_record_keeps_bytes_for_redo() {
        use crate::domain::shell_new::ShellNewContent;
        use crate::presentation::windows::window_state::undo_controller::CreateKind;
        use crate::tests::mocks::MockFileSystem;

        let template = FileOperationController::clipboard_content_template(
            "clip_20261018_090507".to_string(),
            ".txt",
            b"hello".to_vec(),
        );
        assert_eq!(
            FileOperationController::unique_template_name(&template, |_| false),
            "clip_20261018_090507.txt"
        );
        assert_eq!(
            FileOperationController::unique_template_name(&template, |n| n
                == "clip_20261018_090507.txt"),
            "clip_20261018_090507 (2).txt",
            "the second one in the same second advances the number"
        );

        let record = FileOperationController::template_create_record(
            std::sync::Arc::new(MockFileSystem::new(vec![])),
            std::path::Path::new(r"C:\dir"),
            std::path::Path::new(r"C:\dir\clip_20261018_090507.txt"),
            "clip_20261018_090507.txt",
            &template,
        );
        let OperationRecord::Create {
            kind: CreateKind::FromTemplate { template: kept, .. },
            ..
        } = record
        else {
            panic!("must be recorded as FromTemplate (with File, Redo makes 0 bytes)");
        };
        assert_eq!(kept.content, ShellNewContent::Data(b"hello".to_vec()));
    }

    /// The submission path of a new-folder creation must not contain `\` (#1086).
    ///
    /// On Windows, `dir.join(name)` inserts `\` into a URL / server-absolute path / ID chain too.
    /// The create API itself passes because the FS side absorbs the `\`, so even after a
    /// regression it only looks like "created" on a real machine (in the #1086 in-app
    /// verification, creation succeeded on SharePoint, OneDrive and Dropbox alike). **Only this
    /// test can catch the regression**, so it checks both the submission path and the recorded
    /// `created`.
    ///
    /// The comparison must always be done on **strings** (the trap of #958). A Windows `Path`
    /// splits `/` and `\` as the same separator, so `==` between `PathBuf`s makes
    /// `Folder1\新しいフォルダー` and `Folder1/新しいフォルダー` equal and cannot detect the
    /// regression (measured: the test passes even after going back to `dir.join`).
    #[test]
    fn create_dir_record_never_puts_backslash_in_fs_boundary_paths() {
        use crate::tests::mocks::MockFileSystem;

        // URLs of SharePoint / OneDrive / Dropbox, server-absolute paths of WebDAV / FTP / SFTP,
        // ID chains of Google Drive / Box — every family of "`/`-separated" paths that reach the
        // FS boundary.
        for dir in [
            "https://example.sharepoint.com/Shared%20Documents/Folder1",
            "/dav/docs",
            "gdrive://root/0B1a",
            "box://0",
        ] {
            let record = FileOperationController::create_dir_record(
                std::sync::Arc::new(MockFileSystem::new(vec![])),
                std::path::Path::new(dir),
                "新しいフォルダー",
            );

            let OperationRecord::Create { created, kind, .. } = record else {
                panic!("must be recorded as a Create record");
            };
            assert_eq!(
                created.to_string_lossy(),
                format!("{dir}/新しいフォルダー"),
                "the recorded created is joined with `/` (with `\\` it becomes %5C in Graph): {dir}"
            );
            assert!(matches!(kind, CreateKind::Dir { .. }));
        }
    }

    /// The parent to record is **the creation destination itself**, not one derived back from the
    /// created item (#1855).
    ///
    /// As long as the name has no separator the two coincide, so **a difference appears only with
    /// a name that contains a separator** — Google Drive allows `/` and `\` in item names, so if
    /// `a/b` is created under `gdrive://root/0B1a`, the created item is
    /// `gdrive://root/0B1a/a/b` and its `parent()` is `gdrive://root/0B1a/a` (a nonexistent id).
    /// Redo rebuilds `create_dir(parent, name)` from this parent, so if it went back to the
    /// derived-back form it would go to create in a place that does not exist.
    #[test]
    fn create_dir_record_records_the_parent_it_was_given() {
        use crate::tests::mocks::MockFileSystem;

        for (dir, name) in [
            ("gdrive://root/0B1a", "a/b"),
            ("box://0", "2026/08 の記録"),
            ("https://example.sharepoint.com/Shared%20Documents", "普通"),
        ] {
            let record = FileOperationController::create_dir_record(
                std::sync::Arc::new(MockFileSystem::new(vec![])),
                std::path::Path::new(dir),
                name,
            );
            let OperationRecord::Create {
                kind, name: rec, ..
            } = record
            else {
                panic!("must be recorded as a Create record");
            };
            assert_eq!(rec, name, "the name must be recorded as typed: {dir}");
            assert!(
                matches!(kind, CreateKind::Dir { parent } if parent == std::path::Path::new(dir)),
                "the parent of the creation destination must be recorded as is: {dir} / {name}"
            );
        }
    }

    /// A local physical path keeps the OS separator as before (the side that the #1086 fix must
    /// not change).
    #[test]
    fn create_dir_record_keeps_os_separator_for_local_paths() {
        use crate::tests::mocks::MockFileSystem;

        let record = FileOperationController::create_dir_record(
            std::sync::Arc::new(MockFileSystem::new(vec![])),
            std::path::Path::new("C:\\dir"),
            "新しいフォルダー",
        );
        let OperationRecord::Create { created, .. } = record else {
            panic!("must be recorded as a Create record");
        };
        assert_eq!(created.to_string_lossy(), "C:\\dir\\新しいフォルダー");
    }

    /// Builds a state that imitates a pane of search results (`search://`, #482) (#2256).
    ///
    /// The pane's FS is the **real `SearchFileSystem`**. The delegation of `as_writable()` to the
    /// base is exactly the reason why "`writable_or_warn` alone cannot reject search results", so
    /// imitating it with a stub would stay green even if the delegation broke (the same practice
    /// as `search_state` in `file_execute_controller.rs`). The current location is also advanced
    /// to `VirtualPath::Search`, as in production.
    fn search_state(base_fs: std::sync::Arc<crate::tests::mocks::MockFileSystem>) -> WindowState {
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::domain::virtual_path::SearchQuery;
        use crate::infrastructure::search_filesystem::SearchFileSystem;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;

        let mut state = create_test_state_with_fs(base_fs.clone());
        let query = SearchQuery::new("a");
        let search_fs = std::sync::Arc::new(SearchFileSystem::new(
            base_fs,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            query.clone(),
        ));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::Search {
                    base: Box::new(VirtualPath::from_physical(PathBuf::from("C:\\"))),
                    query: Box::new(query),
                },
                fs: search_fs,
                kind: NavKind::Push,
                target_name: None,
            });
        state
    }

    /// A new folder cannot be created in a search results location (#2256).
    ///
    /// `SearchFileSystem::as_writable()` delegates to the base FS, so `writable_or_warn` alone is
    /// true, and the invalid canonical URL `search://…` would be passed to the base as is.
    #[test]
    fn create_dir_request_refuses_a_search_view() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = search_state(base);

        assert!(
            FileOperationController::create_dir_request(&mut state, false).is_none(),
            "a new folder must not be creatable in a search results location"
        );
    }

    /// A new folder cannot be created in the cross-FS aggregated location of a tag
    /// (`tag://{id}`, #1318) (#2256).
    ///
    /// `TagAggregateFileSystem::as_writable()` is `None`, so `writable_or_warn` alone rejects it
    /// too — this is a regression test that it is not broken even though `real_dest_or_warn`
    /// checks for a synthetic view first. The reason for checking for a synthetic view first (the
    /// wording of the toast) is to be read together with
    /// `create_dir_request_refuses_a_search_view`.
    #[test]
    fn create_dir_request_refuses_a_tag_aggregate_view() {
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::TagColor;
        use crate::infrastructure::tag_aggregate_filesystem::TagAggregateFileSystem;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = create_test_state_with_fs(base);
        let store = Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        state.ui.tags = TagState::new(store.clone());

        let resolver = state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .location_resolver();
        let tag_fs = Arc::new(TagAggregateFileSystem::new(store, tag.clone(), resolver));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::TagQuery {
                    id: tag.as_str().to_string(),
                },
                fs: tag_fs,
                kind: NavKind::Push,
                target_name: None,
            });

        assert!(
            FileOperationController::create_dir_request(&mut state, false).is_none(),
            "a new folder must not be creatable in a tag aggregate location"
        );
    }

    /// No job to create a new file is submitted in a search results location (#2256).
    #[test]
    fn create_file_in_a_search_view_submits_nothing() {
        use crate::application::job_manager::JobManager;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = search_state(base.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier));

        FileOperationController::handle_create_file(&mut state, 0, HWND::default());

        assert!(
            state.ui.undo.pending.is_empty(),
            "no job must be submitted in a search results location (if one were, it would be registered with Undo)"
        );
        assert!(
            base.get_calls().is_empty(),
            "a create request must not reach the base FS: {:?}",
            base.get_calls()
        );
    }

    /// In a search results location, a name-resolution job is submitted with each item's original
    /// parent folder as the duplicate destination (#2261). The correctness of the destination
    /// construction itself is verified on its own by
    /// `search_duplicate_targets_resolve_each_item_under_its_own_parent` and by
    /// `search_hit_parent_*` of [`crate::application::navigator::item_location`], so here we only
    /// check that the execution goes through (is not refused).
    #[test]
    fn duplicate_in_a_search_view_resolves_under_each_items_parent() {
        use crate::application::job_manager::JobManager;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::MockListView;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = search_state(base.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier));

        let lv = MockListView::new();
        lv.model_items
            .lock()
            .unwrap()
            .push(crate::domain::FileItem::new(
                "a.txt".to_string(),
                PathBuf::from(r"C:\docs\a.txt"),
                crate::domain::FileType::File,
                0,
                None,
                0,
            ));
        lv.model_items
            .lock()
            .unwrap()
            .push(crate::domain::FileItem::new(
                "b.txt".to_string(),
                PathBuf::from(r"C:\other\b.txt"),
                crate::domain::FileType::File,
                0,
                None,
                0,
            ));
        *lv.item_count.lock().unwrap() = 2;
        lv.checked_indices.lock().unwrap().extend([0, 1]);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_some(),
            "a duplicate must be submitted even in a search results location as long as each item's parent is determined"
        );
    }

    /// The duplicate destination in a search results view is **each item's parent**, not the
    /// current location (`search://…`) (#2261). If the parent cannot be determined even for one
    /// item, the whole result is `None`.
    ///
    /// The test above checks the wiring of the submission, but it can only observe `in_flight` —
    /// a regression that passes the current location as the destination as is in the search
    /// branch (exactly the form this Issue fixed) fails only here.
    #[test]
    fn search_duplicate_targets_resolve_each_item_under_its_own_parent() {
        use crate::domain::virtual_path::SearchQuery;

        let file = |name: &str, path: &str| {
            crate::domain::FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                crate::domain::FileType::File,
                0,
                None,
                0,
            )
        };
        let search_over = |base: VirtualPath| VirtualPath::Search {
            base: Box::new(base),
            query: Box::new(SearchQuery::new("a")),
        };

        let current = search_over(VirtualPath::Physical(PathBuf::from(r"C:\")));
        let targets = FileOperationController::search_duplicate_targets(
            &current,
            vec![
                file("a.txt", r"C:\docs\a.txt"),
                file("a.txt", r"C:\other\a.txt"),
            ],
        )
        .expect("both parents are determined for a local base");
        assert_eq!(
            targets,
            vec![
                (
                    PathBuf::from(r"C:\docs\a.txt"),
                    "a.txt".to_string(),
                    VirtualPath::Physical(PathBuf::from(r"C:\docs")),
                ),
                (
                    PathBuf::from(r"C:\other\a.txt"),
                    "a.txt".to_string(),
                    VirtualPath::Physical(PathBuf::from(r"C:\other")),
                ),
            ]
        );

        // A search based on the Recycle Bin builds no destination (`search_hit_parent` is `None`),
        // so the whole result is `None`.
        let bin = search_over(VirtualPath::Shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        ));
        assert_eq!(
            FileOperationController::search_duplicate_targets(
                &bin,
                vec![file("a.txt", r"C:\$Recycle.Bin\S-1-5-21\$Ra.txt")],
            ),
            None
        );
    }

    /// In the cross-FS aggregated location of a tag (`tag://{id}`, #1318), unlike search results,
    /// no duplicate is submitted (#2261). The source FS differs per item, and there is no
    /// precedent for building the duplicate destination.
    #[test]
    fn duplicate_in_a_tag_view_is_still_refused() {
        use crate::application::job_manager::JobManager;
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::TagColor;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = create_test_state_with_fs(base.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier));

        let store = Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        state.ui.tags = TagState::new(store.clone());
        let resolver = state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .location_resolver();
        let tag_fs = Arc::new(
            crate::infrastructure::tag_aggregate_filesystem::TagAggregateFileSystem::new(
                store,
                tag.clone(),
                resolver,
            ),
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::TagQuery {
                    id: tag.as_str().to_string(),
                },
                fs: tag_fs,
                kind: NavKind::Push,
                target_name: None,
            });

        let lv = MockListView::new();
        lv.model_items
            .lock()
            .unwrap()
            .push(crate::domain::FileItem::new(
                "a.txt".to_string(),
                PathBuf::from(r"C:\docs\a.txt"),
                crate::domain::FileType::File,
                0,
                None,
                0,
            ));
        *lv.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "no duplicate name-resolution job must be submitted in a tag aggregate location"
        );
        assert!(
            base.get_calls().is_empty(),
            "a duplicate resolution request must not reach the base FS: {:?}",
            base.get_calls()
        );
    }

    /// Even in a search results view, no duplicate is submitted if an item's parent folder cannot
    /// be determined (#2261). It mixes in an item on a Google Drive base whose `relative_dir` is
    /// carried but whose `location()` cannot be built (when the server search lacks the location,
    /// per the contract of `search_hit_parent`).
    #[test]
    fn duplicate_in_a_search_view_refuses_when_a_parent_is_unknown() {
        use crate::application::job_manager::JobManager;
        use crate::application::navigator::{NavCommit, NavKind};
        use crate::domain::file_system::RelativeLocation;
        use crate::domain::virtual_path::SearchQuery;
        use crate::infrastructure::search_filesystem::SearchFileSystem;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let base = Arc::new(MockFileSystem::new(vec![]));
        let mut state = create_test_state_with_fs(base.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier));

        let gd_base = VirtualPath::from_string("gdrive://root:Google%20Drive");
        let query = SearchQuery::new("a");
        let search_fs = Arc::new(SearchFileSystem::new(
            base.clone(),
            gd_base.clone(),
            query.clone(),
        ));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::Search {
                    base: Box::new(gd_base),
                    query: Box::new(query),
                },
                fs: search_fs,
                kind: NavKind::Push,
                target_name: None,
            });

        let lv = MockListView::new();
        let mut item = crate::domain::FileItem::new(
            "a.txt".to_string(),
            PathBuf::from("gdrive://abc123"),
            crate::domain::FileType::File,
            0,
            None,
            0,
        );
        item.relative_dir = RelativeLocation::new(vec![std::sync::Arc::from("報告")], '/');
        lv.model_items.lock().unwrap().push(item);
        *lv.selected_index.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "no duplicate must be submitted when there is an item whose parent folder cannot be determined"
        );
    }

    /// A transfer to a bookmark is not submitted even if the dialog returns a search results
    /// location (#2256). If the `vp.is_synthetic_view()` guard of
    /// `open_transfer_to_registered_folder` were dropped, the invalid canonical URL `search://…`
    /// would be passed as is to the resolution of the destination FS.
    #[test]
    fn registered_folder_transfer_refuses_a_search_destination() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::SearchQuery;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_observing_dialogs,
        };
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(local.clone());
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let _rx = attach_listing_job_manager(&mut state);

        let lv = MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "a.txt".to_string(),
            PathBuf::from(r"C:\a.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        lv.checked_indices.lock().unwrap().push(0);
        *lv.item_count.lock().unwrap() = 1;
        let active_idx = state.ui.pane_manager.active_pane_index();
        state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .list_view = Some(Box::new(lv));

        state
            .services
            .registered_folder_manager
            .add(r"D:\dest".to_string());
        let search_dest = VirtualPath::Search {
            base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\x"))),
            query: Box::new(SearchQuery::new("a")),
        }
        .to_canonical_url();
        dialogs.push_registered_folder_result((
            Some(
                crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                    search_dest,
                ),
            ),
            false,
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });

        assert!(
            state.ui.undo.pending.is_empty(),
            "a search results location cannot be a destination, and no transfer job must be submitted"
        );
        assert!(
            local.get_calls().is_empty(),
            "a transfer resolution request must not reach the source FS: {:?}",
            local.get_calls()
        );
    }

    /// For the tests of a transfer to a bookmark, builds a state with one item marked in the
    /// list (#1359). The receiver it returns is the notification target of the enumeration job
    /// and is kept alive during the test.
    fn state_with_one_marked_file() -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
        std::sync::mpsc::Receiver<VirtualPath>,
    ) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_observing_dialogs,
        };
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(local.clone());
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        let rx = attach_listing_job_manager(&mut state);

        let lv = MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "a.txt".to_string(),
            PathBuf::from(r"C:\a.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        lv.checked_indices.lock().unwrap().push(0);
        *lv.item_count.lock().unwrap() = 1;
        let active_idx = state.ui.pane_manager.active_pane_index();
        state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .list_view = Some(Box::new(lv));
        state
            .services
            .registered_folder_manager
            .add(r"D:\dest".to_string());
        (state, local, dialogs, rx)
    }

    /// The common part (`finish_registered_transfer`), the same as in the dialog route, must
    /// submit the transfer to the folder chosen in the cascade destination menu (#1359). When no
    /// destination was chosen (`None`), nothing must be submitted.
    #[test]
    fn cascade_transfer_submits_to_the_chosen_folder() {
        let (mut state, _local, _dialogs, _rx) = state_with_one_marked_file();
        let (active_index, sources, tag_keys) =
            FileOperationController::registered_transfer_sources(
                &mut state,
                HWND::default(),
                false,
            )
            .expect("one marked item and a bookmark exist, so the target is determined");

        FileOperationController::finish_registered_transfer(
            &mut state,
            HWND::default(),
            false,
            active_index,
            sources.clone(),
            tag_keys.clone(),
            None,
        );
        assert!(
            state.ui.undo.pending.is_empty(),
            "nothing is submitted when closed without choosing"
        );

        FileOperationController::finish_registered_transfer(
            &mut state,
            HWND::default(),
            false,
            active_index,
            sources,
            tag_keys,
            Some(VirtualPath::from_string(r"D:\dest\sub\deeper")),
        );
        assert_eq!(
            state.ui.undo.pending.len(),
            1,
            "a transfer job must be submitted to the folder chosen in the hierarchy"
        );
    }

    /// The destination of the cascade destination menu must also refuse a synthetic view (the
    /// gatekeeper of #2256 sits in the common part).
    #[test]
    fn cascade_transfer_refuses_a_synthetic_view() {
        use crate::domain::virtual_path::SearchQuery;

        let (mut state, local, _dialogs, _rx) = state_with_one_marked_file();
        let (active_index, sources, tag_keys) =
            FileOperationController::registered_transfer_sources(
                &mut state,
                HWND::default(),
                false,
            )
            .expect("the target is determined");
        let search = VirtualPath::Search {
            base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\x"))),
            query: Box::new(SearchQuery::new("a")),
        };
        FileOperationController::finish_registered_transfer(
            &mut state,
            HWND::default(),
            false,
            active_index,
            sources,
            tag_keys,
            Some(search),
        );
        assert!(
            state.ui.undo.pending.is_empty(),
            "nothing is submitted to a synthetic view"
        );
        assert!(local.get_calls().is_empty(), "{:?}", local.get_calls());
    }

    /// `copy-to-folder-menu` must fix the target and post the cascade destination menu (#1359).
    ///
    /// The delivery destination is the modal loop of its own popup, which cannot be pumped from
    /// `with_modal_pump` (`cannot_pump` panics with the name). **That panic is used as the
    /// observation point for "it was posted"** — if it is not posted, there is no panic, and if
    /// a different kind is posted, the name does not match.
    #[test]
    #[should_panic(expected = "ModalDialogKind::TransferCascadeMenu")]
    fn the_cascade_command_posts_the_cascade_popup() {
        let (mut state, _local, _dialogs, _rx) = state_with_one_marked_file();
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_cascade_menu(s, w, false)
        });
    }

    /// "Browse Tree…" (#1359) of the bookmark dialog must post the cascade destination menu again
    /// with the same target. The observation point is the same as above (the panic of the
    /// delivery destination that cannot be pumped).
    #[test]
    #[should_panic(expected = "ModalDialogKind::TransferCascadeMenu")]
    fn the_dialog_cascade_choice_posts_the_cascade_popup() {
        let (mut state, _local, dialogs, _rx) = state_with_one_marked_file();
        dialogs.push_registered_folder_result((
            Some(crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Cascade),
            false,
        ));
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });
    }

    /// Extracting a whole archive is not submitted even if the dialog returns a search results
    /// location (#2256). If the `vp.is_synthetic_view()` guard of `open_whole_archive_extract`
    /// were dropped, the invalid canonical URL `search://…` would be passed as is to the
    /// resolution of the destination FS.
    #[test]
    fn whole_archive_extract_refuses_a_search_destination() {
        use crate::application::job_manager::JobManager;
        use crate::domain::virtual_path::SearchQuery;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        const ARCHIVE_ROW: &str = "C:\\pinned\\data.zip";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[],
            None,
        );
        select_single_archive_row(&mut state, "data.zip", ARCHIVE_ROW);
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier));

        let search_dest = VirtualPath::Search {
            base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\x"))),
            query: Box::new(SearchQuery::new("a")),
        }
        .to_canonical_url();
        dialogs.push_extract_result(Some((search_dest.as_str(), false)));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        // An extraction is not recorded in Undo, so it cannot be seen in `undo.pending`.
        // `current_op_label` is consumed by `take()` in `with_job_manager_history` at the same
        // time as the job submission, so it ends up `None` whether or not a job was submitted and
        // cannot tell them apart. We look at `processing_tasks_count`
        // ([`Self::record_job_submission`]), which only a submission increases synchronously —
        // waiting for the job to complete would freeze the correctly guarded side until the
        // deadline (the same reason as #2113).
        assert_eq!(
            state.ui.processing_tasks_count, 0,
            "a search results location cannot be a destination, and no extract job must be submitted"
        );
    }

    /// Submitting a new-file creation must not touch the FS at all from the UI thread (#1079).
    ///
    /// The old implementation ran `resolve_existing` / `exists` here to resolve a unique name,
    /// which became synchronous HTTP on a cloud FS and froze the UI for several seconds.
    /// Resolution is now the job's responsibility, so any FS call that appears on the submission
    /// route is a regression. The test `WindowState` has no `job_manager`, so **every call
    /// observable here is on the UI thread** (the job does not run).
    #[test]
    fn create_file_does_not_touch_filesystem_on_ui_thread() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;

        // A situation where the same name already exists (the old implementation would call
        // exists several times to number it).
        let fs = std::sync::Arc::new(MockFileSystem::new(vec![
            "C:\\New File",
            "C:\\New File (2)",
        ]));
        let mut state = create_test_state_with_fs(fs.clone());

        FileOperationController::handle_create_file(&mut state, 0, HWND::default());

        assert!(
            fs.get_calls().is_empty(),
            "the submission route must not touch the FS (it becomes synchronous HTTP on a cloud): {:?}",
            fs.get_calls()
        );
    }

    /// When a newly created item appears in the list, its row is selected and edit in place
    /// starts (#884).
    #[test]
    fn pending_inline_rename_starts_inline_edit_when_row_appears() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state();
        let lv = MockListView::new();
        let started = lv.inline_rename_at.clone();
        for (i, name) in ["..", "a.txt", "新しいテキスト ドキュメント.txt"]
            .iter()
            .enumerate()
        {
            lv.model_items.lock().unwrap().push(FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\{name}")),
                if i == 0 {
                    FileType::ParentDir
                } else {
                    FileType::File
                },
                0,
                None,
                0,
            ));
        }
        *lv.item_count.lock().unwrap() = 3;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_name(
            "新しいテキスト ドキュメント.txt".to_string(),
        ));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert_eq!(
            *started.lock().unwrap(),
            Some(2),
            "editing starts on the created item's row"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_inline_rename
                .is_none(),
            "the pending entry is used up (so editing does not start again on the next re-enumeration)"
        );
    }

    /// The created item of a smart paste (#1367), once it appears in the list, **only gets the
    /// cursor** and does not start editing. The original focus row (`..`) remains, so the cursor
    /// does not move with `select_after_op`, whose first candidate is the real entity path
    /// (confirmed on a real machine) — this guards the form that rides on this pending entry.
    #[test]
    fn pending_focus_selects_row_without_inline_edit() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state();
        let lv = MockListView::new();
        let started = lv.inline_rename_at.clone();
        let selected = lv.selected_index.clone();
        for (i, name) in ["..", "a.txt", "clip_20261018_090507.txt"]
            .iter()
            .enumerate()
        {
            lv.model_items.lock().unwrap().push(FileItem::new(
                name.to_string(),
                PathBuf::from(format!(r"C:\{name}")),
                if i == 0 {
                    FileType::ParentDir
                } else {
                    FileType::File
                },
                0,
                None,
                0,
            ));
        }
        *lv.item_count.lock().unwrap() = 3;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::focus_by_name(
            "clip_20261018_090507.txt".to_string(),
        ));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert_eq!(
            *selected.lock().unwrap(),
            Some(2),
            "the cursor moves to the created item's row"
        );
        assert_eq!(
            *started.lock().unwrap(),
            None,
            "edit in place does not start"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_inline_rename
                .is_none(),
            "the pending entry is used up"
        );
    }

    /// If the continuation target carries a path, editing starts on **the row of that path even
    /// when rows with the same name are lined up** (#1453).
    ///
    /// Search results (`search://`) and the cross-FS aggregation of tags flatten several
    /// folders, so rows with the same name are lined up as a matter of course. Searching by name
    /// alone would start editing on the first match (a same-named file in another folder), and
    /// the user would rename a different file thinking it was the neighboring row. A mutation
    /// that drops the path fails this test.
    #[test]
    fn a_pending_inline_edit_with_a_path_picks_that_row_among_same_named_ones() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state();
        let lv = MockListView::new();
        let started = lv.inline_rename_at.clone();
        for dir in ["A", "B"] {
            lv.model_items.lock().unwrap().push(FileItem::new(
                "index.js".to_string(),
                PathBuf::from(format!("C:\\{dir}\\index.js")),
                FileType::File,
                0,
                None,
                0,
            ));
        }
        *lv.item_count.lock().unwrap() = 2;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_item(
            "index.js".to_string(),
            PathBuf::from("C:\\B\\index.js"),
        ));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert_eq!(
            *started.lock().unwrap(),
            Some(1),
            "it is identified by the path, so editing starts on the 2nd row (C:\\B\\index.js)"
        );
    }

    /// The resolution of the icon / thumbnail must also be submitted for a row that first becomes
    /// visible through the cursor move to the newly created item (`ensure_visible`) (#1116). If a
    /// name that lines up at the end of a long list is created, the jump distance is large and
    /// the buffer (10 items) does not reach it. The seed at enumeration completion was submitted
    /// for the visible range before scrolling, so unless it is submitted here, the placeholder
    /// icon remains until the user scrolls by hand.
    #[test]
    fn pending_inline_rename_submits_role_resolve_for_revealed_row() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, icon_role_submitted, seed_list_with_viewport,
        };

        let mut state = create_test_state();
        // 100 existing items + the created item at the end (display index 100). The window is
        // only the first 10 rows.
        let mut items: Vec<FileItem> = (0..100)
            .map(|i| {
                let name = format!("f{i:03}.txt");
                FileItem::new(
                    name.clone(),
                    PathBuf::from(format!("C:\\{name}")),
                    FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        items.push(FileItem::new(
            "zebra.txt".to_string(),
            PathBuf::from("C:\\zebra.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        seed_list_with_viewport(&mut state, items, 10);
        assert!(
            !icon_role_submitted(&state, 100),
            "premise: outside the window (display index 100) is not submitted by the seed at enumeration completion"
        );
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_name("zebra.txt".to_string()));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert!(
            icon_role_submitted(&state, 100),
            "role resolution is submitted for the row revealed by the cursor-move scroll too (#1116)"
        );
    }

    /// The pending entry is not consumed while the created item is not yet in the list (#884).
    ///
    /// The order of the creation job's completion and the list update is not guaranteed. If it
    /// were consumed here, the pending entry would vanish in a re-enumeration that ran before the
    /// watch diff inserted the row, and editing would never start.
    #[test]
    fn pending_inline_rename_survives_until_the_row_shows_up() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state();
        let lv = MockListView::new();
        let started = lv.inline_rename_at.clone();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "a.txt".to_string(),
            PathBuf::from("C:\\a.txt"),
            FileType::File,
            0,
            None,
            0,
        ));
        *lv.item_count.lock().unwrap() = 1;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_name(
            "新しいテキスト ドキュメント.txt".to_string(),
        ));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 0);

        assert_eq!(*started.lock().unwrap(), None, "editing does not start");
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_inline_rename
                .is_some(),
            "the pending entry remains"
        );
    }

    /// Whether a creation destination is allowed (#882). A pseudo root must not be mistaken for a
    /// real folder.
    ///
    /// `drives://` is represented as `VirtualPath::Physical("drives://")`, so looking only at the
    /// path kind makes it look like "a local physical folder" (a `.lnk` cannot be created
    /// there). It is rejected only when we also check whether the FS is the local real-entity FS
    /// itself.
    #[test]
    fn shortcut_dest_rejects_pseudo_root_that_looks_physical() {
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::windows::window_state::NavigationController;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;

        let fs = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\", "C:\\test"]));
        let mut state = create_test_state_with_fs(fs);
        assert!(
            FileOperationController::local_physical_dest_ok(&state, 0),
            "a local real folder (C:\\) can be a creation destination"
        );

        // One level up from `C:\` is the drive list section (drives://, #656).
        NavigationController::go_up(&mut state, 0).expect("go_up should succeed");
        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &VirtualPath::Physical(PathBuf::from("drives://")),
            "premise: a pseudo root is also represented as Physical"
        );
        assert!(
            !FileOperationController::local_physical_dest_ok(&state, 0),
            "a location on a pseudo file system cannot be a creation destination"
        );
    }

    /// A selection that cannot be a link target is dropped from the plan (#882).
    ///
    /// `..` is the parent of the current location itself and not a creation target (the same
    /// hole was open in the permanent deletion of #862). A cloud synthetic path (`gdrive://{id}`
    /// and so on) is not accepted by `IShellLinkW::SetPath`. Both become an entry point to
    /// "no target is left at all = warn and no-op".
    #[test]
    fn plan_shortcuts_skips_parent_entry_and_non_local_targets() {
        use crate::tests::mocks::MockFileSystem;

        crate::tests::i18n::init_i18n();
        let fs = MockFileSystem::new(vec![]);
        let targets = vec![
            (PathBuf::from("C:\\"), "..".to_string()),
            (PathBuf::from("gdrive://file-id"), "cloud.txt".to_string()),
            (PathBuf::from("C:\\src\\ok.txt"), "ok.txt".to_string()),
        ];
        let plan =
            FileOperationController::plan_shortcuts(&fs, std::path::Path::new("C:\\dir"), &targets);

        let suffix = crate::fl!("shortcut-name-suffix");
        assert_eq!(
            plan,
            vec![(
                PathBuf::from("C:\\src\\ok.txt"),
                PathBuf::from(format!("C:\\dir\\ok.txt{suffix}.lnk")),
            )],
            "`..` and cloud items should be dropped, leaving only local real entities"
        );
    }

    /// Emptying the Recycle Bin (#1326) must reach **`shell_fs`**, not the current FS.
    ///
    /// The target is the Recycle Bin itself, so it can run even when an FS without shell
    /// capability, such as a cloud, is open (the command side is also enabled with `always`). An
    /// implementation that looks at the current FS would silently do nothing in that state —
    /// `empty_recycle_bin` is not a route that discards the return value, but whether it was
    /// called cannot be told apart unless it is recorded (#1123).
    #[test]
    fn empty_recycle_bin_goes_to_the_shell_fs_even_on_a_non_shell_current() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{CallLog, MockFileSystem};

        // A pair close to a real machine: the current FS has no shell capability, `shell_fs` does.
        let current = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let mut state = create_test_state_with_fs(current);
        let shell = std::sync::Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        state.services.shell_fs = shell.clone();

        FileOperationController::handle_empty_recycle_bin(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            shell.get_calls().contains(&CallLog::EmptyRecycleBin),
            "the request to empty the Recycle Bin did not reach shell_fs"
        );
    }

    /// Running delete in the Recycle Bin list (#1600) must reach the shell's permanent deletion.
    ///
    /// `ShellFileSystem` has no `as_writable()`, so if it flowed into the normal delete route
    /// (`submit_delete`), `writable_or_warn` would return with a warning toast and **nothing
    /// would happen**. What is checked here is "the shell-side deletion was called" and **that
    /// our own confirmation dialog is not stacked on top** — the shell's `delete` verb itself
    /// shows a confirmation (it is not suppressed even by `CMIC_MASK_FLAG_NO_UI`, measured), so
    /// showing one on the app side as well would ask the same question twice. It is observed
    /// through the queued result remaining unconsumed.
    ///
    /// Normal delete (`D` / `Delete`) is also permanent deletion. There is no point in sending an
    /// item that is already in the Recycle Bin to the Recycle Bin.
    #[test]
    fn deleting_inside_the_recycle_bin_goes_to_the_shell_delete_verb() {
        for permanent in [false, true] {
            let (mut state, dialogs, fs) = recycle_bin_list_state(VirtualPath::Shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ));
            dialogs.push_delete_confirm_result(true);

            if permanent {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths_permanently(s, w)
                });
            } else {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths(s, w)
                });
            }

            assert!(
                fs.get_calls()
                    .contains(&crate::tests::mocks::CallLog::RecycleBinDelete(vec![
                        PathBuf::from(RECYCLED_ITEM)
                    ])),
                "permanent={permanent}: the Recycle Bin deletion did not reach the shell ({:?})",
                fs.get_calls()
            );
            assert_eq!(
                dialogs.delete_confirm_results.lock().unwrap().len(),
                1,
                "permanent={permanent}: our own confirmation is stacked on the shell's"
            );
            // It is permanent deletion, so neither an Undo context nor a job is created.
            assert!(state.ui.undo.pending.is_empty());
            assert_eq!(state.ui.processing_tasks_count, 0);
        }
    }

    /// When an item in the Recycle Bin is permanently deleted, an **entry that cannot be undone**
    /// must be pushed onto the history (#1765).
    ///
    /// This route calls the shell API directly on the UI thread, i.e. it does not start a job, so
    /// it does not pass through `handle_completion`, which holds the recording rule (the #1758
    /// fix does not take effect). If nothing is pushed, the `Z` right after undoes **the
    /// unrelated previous operation** — the more irreversible the deletion, the less it may be
    /// allowed to jump over the history (a pillar of #541).
    ///
    /// **Put the gatekeeper on the submission side too** (the lesson of #1758). A test that looks
    /// only at the shell's return value lets a regression in the "push even on cancel" direction
    /// through (it is guarded together with the cancel test below).
    #[test]
    fn permanently_deleting_in_the_recycle_bin_records_an_unundoable_entry() {
        for permanent in [false, true] {
            let (mut state, dialogs, _fs) = recycle_bin_list_state(VirtualPath::Shell(
                crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
            ));
            dialogs.push_delete_confirm_result(true);
            // Create a state where there was a series that could be redone just before. It is
            // invalidated because this is a new forward operation.
            state.ui.undo.redo_stack.push(
                crate::presentation::windows::window_state::undo_controller::OperationRecord::Opaque {
                    op_type: file_op::COPY_ITEMS,
                }
                .into(),
            );

            if permanent {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths_permanently(s, w)
                });
            } else {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths(s, w)
                });
            }

            assert_eq!(
                state.ui.undo.undo_stack.len(),
                1,
                "permanent={permanent}: the permanent deletion in the Recycle Bin is not on the history"
            );
            assert!(
                !state.ui.undo.undo_stack[0].is_undoable(),
                "permanent={permanent}: a permanent deletion must be an entry that cannot be undone"
            );
            assert!(
                state.ui.undo.redo_stack.is_empty(),
                "permanent={permanent}: a new forward operation invalidates the redo series"
            );
        }
    }

    /// If the shell's confirmation is **canceled**, the history must not be polluted (#1765).
    ///
    /// `InvokeCommand` returns `Ok` for both "Yes" and "No" (measured), so pushing based on the
    /// return value alone would **block `Z` with an operation that did nothing** — it says
    /// "cannot be undone" although nothing happened in the first place. The decision is made on
    /// the results (the outcome of confirming against the real entity that it vanished).
    #[test]
    fn a_cancelled_recycle_bin_delete_leaves_the_history_alone() {
        use crate::tests::mocks::MockFileSystem;

        let (mut state, dialogs, fs) = recycle_bin_list_state_with_fs(
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string()),
            std::sync::Arc::new(
                MockFileSystem::new(vec![])
                    .shell_actionable()
                    .shell_delete_cancelled(),
            ),
        );
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            fs.get_calls()
                .contains(&crate::tests::mocks::CallLog::RecycleBinDelete(vec![
                    PathBuf::from(RECYCLED_ITEM)
                ])),
            "the shell's deletion itself was called (a cancel does not show in the return value)"
        );
        assert!(
            state.ui.undo.undo_stack.is_empty(),
            "the history was pushed although nothing vanished (the next Z gets blocked with \"cannot be undone\")"
        );
    }

    /// Even if some items are not found in the Recycle Bin and the result is `Err`, **what did
    /// vanish goes onto the history** (#1765).
    ///
    /// The `Result` and the results are separate matters (the lesson of #1764). If the record is
    /// dropped because of `Err`, nothing is left on the history although the real entities are
    /// gone, and the `Z` right after undoes the unrelated previous operation. The error is
    /// reported by a notification.
    #[test]
    fn a_partially_failed_recycle_bin_delete_still_records_what_vanished() {
        use crate::tests::mocks::MockFileSystem;

        let (mut state, dialogs, _fs) = recycle_bin_list_state_with_fs(
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string()),
            std::sync::Arc::new(
                MockFileSystem::new(vec![])
                    .shell_actionable()
                    .shell_delete_missing(1),
            ),
        );
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "the record of what vanished was dropped because of the failure"
        );
        assert!(
            !dialogs.error_calls.lock().unwrap().is_empty(),
            "the count of items not found was not reported to the user"
        );
    }

    /// Emptying the Recycle Bin pushes a record, and a cancel does not (#1765).
    ///
    /// `SHEmptyRecycleBin` returns a cancel as `HRESULT_FROM_WIN32(ERROR_CANCELLED)`, but the
    /// implementation folds it into success (to avoid an error modal on every cancel, #1326).
    /// **Unless it is turned into results before folding, nothing is left here to tell the two
    /// apart.**
    #[test]
    fn emptying_the_recycle_bin_records_only_when_it_actually_emptied() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{CallLog, MockFileSystem};

        for cancelled in [false, true] {
            let current = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\"]));
            let mut state = create_test_state_with_fs(current);
            let shell = MockFileSystem::new(vec![]).shell_actionable();
            let shell = std::sync::Arc::new(if cancelled {
                shell.shell_delete_cancelled()
            } else {
                shell
            });
            state.services.shell_fs = shell.clone();

            FileOperationController::handle_empty_recycle_bin(
                &mut state,
                HWND(std::ptr::null_mut()),
            );

            assert!(
                shell.get_calls().contains(&CallLog::EmptyRecycleBin),
                "cancelled={cancelled}: it did not reach the shell"
            );
            if cancelled {
                assert!(
                    state.ui.undo.undo_stack.is_empty(),
                    "the history was pushed although it was canceled"
                );
            } else {
                assert_eq!(
                    state.ui.undo.undo_stack.len(),
                    1,
                    "it was emptied but is not on the history (the Z right after undoes the previous operation)"
                );
                assert!(
                    !state.ui.undo.undo_stack[0].is_undoable(),
                    "the operation of emptying the Recycle Bin cannot be undone"
                );
            }
        }
    }

    /// Restoring the selected items pushes onto the history **only when something actually came
    /// back** (#1784).
    ///
    /// This route is a synchronous execution that does not start a job, so it does not pass
    /// through the completion notification, and the record has no choice but to be pushed here.
    /// If nothing is pushed, the `Z` right after undoes the unrelated previous operation (the
    /// same type as #1758 / #1765). Conversely, pushing unconditionally would block `Z` just by
    /// canceling the conflict dialog — `undelete` returns `Ok` even on a cancel, so the return
    /// value cannot tell them apart.
    #[test]
    fn restoring_selected_items_records_only_when_something_came_back() {
        use crate::tests::mocks::{CallLog, MockFileSystem};

        for restored in [true, false] {
            let shell = MockFileSystem::new(vec![]).shell_actionable();
            let shell = if restored {
                shell
            } else {
                shell.shell_restore_nothing()
            };
            let (mut state, _dialogs, fs) = recycle_bin_list_state_with_fs(
                VirtualPath::Shell(
                    crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
                ),
                std::sync::Arc::new(shell),
            );
            // Create a state where there was a series that could be redone just before. It is
            // invalidated only when something actually came back.
            state.ui.undo.redo_stack.push(
                crate::presentation::windows::window_state::undo_controller::OperationRecord::Opaque {
                    op_type: file_op::COPY_ITEMS,
                }
                .into(),
            );

            FileOperationController::handle_restore_items(&mut state, HWND(std::ptr::null_mut()));

            assert!(
                fs.get_calls()
                    .contains(&CallLog::RestoreItems(vec![PathBuf::from(RECYCLED_ITEM)])),
                "restored={restored}: it did not reach the shell (a cancel does not show in the return value)"
            );
            if restored {
                assert_eq!(
                    state.ui.undo.undo_stack.len(),
                    1,
                    "it came back but is not on the history (the Z right after undoes the previous operation)"
                );
                assert!(
                    !state.ui.undo.undo_stack[0].is_undoable(),
                    "a restore is an entry that cannot be undone (`Opaque`)"
                );
                assert!(
                    state.ui.undo.redo_stack.is_empty(),
                    "a new forward operation invalidates the redo series"
                );
            } else {
                assert!(
                    state.ui.undo.undo_stack.is_empty(),
                    "the history was pushed although not one item came back (the next Z gets blocked)"
                );
                assert_eq!(
                    state.ui.undo.redo_stack.len(),
                    1,
                    "if nothing happened, the redo series is not touched either"
                );
            }
        }
    }

    /// A **search result based on the Recycle Bin** (#1586) must also ride the same route
    /// (#1600).
    ///
    /// The rows of the search results hold a local physical path `C:\$Recycle.Bin\…`, so **the
    /// item side cannot tell that it is the Recycle Bin**. Unless it is put on
    /// `VirtualPath::is_recycle_bin`, which looks at the base as well, a discrepancy arises:
    /// items can be deleted in the list but not in the search results.
    #[test]
    fn deleting_from_a_recycle_bin_search_result_takes_the_same_path() {
        let base =
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string());
        let (mut state, _dialogs, fs) = recycle_bin_list_state(VirtualPath::Search {
            base: Box::new(base),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("report")),
        });

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            fs.get_calls()
                .contains(&crate::tests::mocks::CallLog::RecycleBinDelete(vec![
                    PathBuf::from(RECYCLED_ITEM)
                ])),
            "the deletion from the search results did not reach the shell ({:?})",
            fs.get_calls()
        );
    }

    /// When the tree has focus, it must not be routed to the shell route even if the Recycle Bin
    /// is open (#1600).
    ///
    /// The target then is the node selected in the tree (the Recycle Bin node itself), not an
    /// **item inside** the Recycle Bin. If it were routed, it would become "trying to delete a
    /// tree folder while the Recycle Bin is open goes looking inside the Recycle Bin".
    #[test]
    fn tree_focus_does_not_take_the_recycle_bin_delete_path() {
        use crate::domain::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let (mut state, dialogs, fs) = recycle_bin_list_state(VirtualPath::Shell(
            crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string(),
        ));

        // Select a folder **outside the Recycle Bin** in the tree. If only the focus is moved
        // without a selection, it returns early with zero targets and the difference between the
        // routes cannot be observed.
        let node = FileItem::new(
            "dir".to_string(),
            PathBuf::from(r"C:\dir"),
            FileType::Directory,
            0,
            None,
            0,
        );
        let tv = MockTreeView::new(vec![node]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from(r"C:\dir")));
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        dialogs.push_delete_confirm_result(false);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, crate::tests::mocks::CallLog::RecycleBinDelete(_))),
            "tree focus entered the Recycle Bin deletion route ({:?})",
            fs.get_calls()
        );
        // Check as far as that it fell to the normal deletion route (i.e. it got as far as the
        // confirmation dialog). Looking only at the fact that it was not called would stay green
        // even if it was a no-op with zero targets.
        assert_eq!(
            dialogs.delete_confirm_names.lock().unwrap().clone(),
            vec!["dir".to_string()],
            "the tree's target was not passed to the normal deletion route"
        );
    }

    /// The real-entity path of an item seen in the Recycle Bin list (the form of
    /// `SIGDN_DESKTOPABSOLUTEPARSING` that the shell returns).
    const RECYCLED_ITEM: &str = r"C:\$Recycle.Bin\S-1-5-21-1\$R0AK2OO.txt";

    /// Builds a state where "the Recycle Bin (or its search results) is open and one item is
    /// selected in the list".
    fn recycle_bin_list_state(
        current: VirtualPath,
    ) -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
        std::sync::Arc<crate::tests::mocks::MockFileSystem>,
    ) {
        use crate::tests::mocks::MockFileSystem;

        recycle_bin_list_state_with_fs(
            current,
            std::sync::Arc::new(MockFileSystem::new(vec![]).shell_actionable()),
        )
    }

    /// The version of [`recycle_bin_list_state`] in which the Recycle Bin's FS can be swapped
    /// (#1765).
    ///
    /// Used to create the state where the shell's confirmation was canceled (`Ok`, but not one
    /// real entity vanished).
    fn recycle_bin_list_state_with_fs(
        current: VirtualPath,
        fs: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
    ) -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
        std::sync::Arc<crate::tests::mocks::MockFileSystem>,
    ) {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(fs.clone());

        let items = vec![crate::domain::FileItem::new(
            "report.txt".to_string(),
            PathBuf::from(RECYCLED_ITEM),
            crate::domain::FileType::File,
            0,
            None,
            0,
        )];
        let lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        lv.set_model(Box::new(FileItemModel::new(items)));
        lv.checked_indices.lock().unwrap().push(0);

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(current);
        pane.active_tab_mut().list_view = Some(lv);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        (state, dialogs, fs)
    }

    /// "Restore" (#2714) on the restore screen does not submit a unit whose original FS cannot be
    /// resolved (an unregistered connection) — it only notifies, without touching the set-aside
    /// side. A unit that can be resolved (local; the positive control) is submitted in the same
    /// call. It fails when the former is submitted, or when the latter is stopped as well.
    #[test]
    fn virtual_trash_restore_skips_unresolvable_groups() {
        use crate::presentation::components::virtual_trash::RestoreGroup;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_observing_dialogs,
        };
        use crate::tests::mocks::MockFileSystem;

        let local = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let (mut state, _dialogs) = create_test_state_observing_dialogs(local.clone());
        let _rx = attach_listing_job_manager(&mut state);
        let before = state.ui.pending_op_labels.len();

        let unresolvable = RestoreGroup {
            location: VirtualPath::Sftp {
                host: "unregistered.invalid".into(),
                port: 22,
                user: "u".into(),
                path: "/home/u/a.txt".into(),
            },
            items: vec![(
                PathBuf::from("/home/u/a.txt"),
                PathBuf::from(r"C:\vt\20261018-120000-00000001\0\a.txt"),
            )],
            names: vec!["a.txt".into()],
        };
        FileOperationController::submit_virtual_trash_restore(
            &mut state,
            HWND(std::ptr::null_mut()),
            vec![unresolvable.clone()],
            local.clone(),
        );
        assert_eq!(
            state.ui.pending_op_labels.len(),
            before,
            "a unit that cannot be resolved was submitted"
        );

        let resolvable = RestoreGroup {
            location: VirtualPath::Physical(PathBuf::from(r"C:\dir\b.txt")),
            items: vec![(
                PathBuf::from(r"C:\dir\b.txt"),
                PathBuf::from(r"C:\vt\20261018-120000-00000002\0\b.txt"),
            )],
            names: vec!["b.txt".into()],
        };
        FileOperationController::submit_virtual_trash_restore(
            &mut state,
            HWND(std::ptr::null_mut()),
            vec![unresolvable, resolvable],
            local,
        );
        assert_eq!(
            state.ui.pending_op_labels.len(),
            before + 1,
            "a unit that can be resolved is submitted (positive control)"
        );
    }

    /// The source deletion of a move to an external location (#597) does not go through the
    /// Virtual Trash (#1434) — the contents have already been carried over, so setting them aside
    /// would double the transfer volume, and at the limit the move would end up as "copy only".
    /// The user's deletion (the positive control) sets aside under the same FS and the same
    /// policy. It fails when the former sets aside (reads the source).
    #[test]
    fn virtual_move_source_delete_bypasses_the_virtual_trash() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_observing_dialogs,
        };
        use crate::tests::mocks::{CallLog, MockFileSystem};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("virtual-trash");
        let make = || {
            let mock = MockFileSystem::new(vec![]);
            mock.set_virtual_trash_support(true);
            mock.set_read_data(PathBuf::from("/r/a.txt"), b"hello".to_vec());
            std::sync::Arc::new(mock)
        };
        let calls = |m: &MockFileSystem, pred: fn(&CallLog) -> bool| {
            m.calls.lock().unwrap().iter().any(pred)
        };
        let deleted: fn(&CallLog) -> bool = |c| matches!(c, CallLog::DeleteItems(_));
        let read: fn(&CallLog) -> bool = |c| matches!(c, CallLog::OpenRead(_));

        let local = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let (mut state, _dialogs) = create_test_state_observing_dialogs(local);
        let _rx = attach_listing_job_manager(&mut state);
        state
            .services
            .job_manager
            .as_ref()
            .unwrap()
            .set_virtual_trash(Some(crate::domain::virtual_trash::VirtualTrashPolicy {
                root: root.clone(),
                local_fs: std::sync::Arc::new(
                    crate::infrastructure::local_filesystem::LocalFileSystem::new(),
                ),
                retention_days: 7,
                max_bytes: 1024,
                verify: false,
            }));

        let moved = make();
        FileOperationController::submit_virtual_move_delete(
            &mut state,
            HWND(std::ptr::null_mut()),
            moved.clone(),
            vec![(PathBuf::from("/r/a.txt"), "a.txt".to_string())],
        );
        crate::tests::wait::until(|| calls(&moved, deleted), "source deletion");
        assert!(
            !calls(&moved, read),
            "the source of a move to an external location is not set aside"
        );

        let user = make();
        let user_fs: std::sync::Arc<dyn crate::domain::FileSystem> = user.clone();
        FileOperationController::submit_delete(
            &mut state,
            TransferSource::all_from(vec![PathBuf::from("/r/a.txt")], Vec::new(), &user_fs),
            TagSourceKeys::default(),
            HWND(std::ptr::null_mut()),
            false,
            true,
        );
        crate::tests::wait::until(|| calls(&user, deleted), "user deletion");
        assert!(
            calls(&user, read),
            "the user's deletion is set aside (positive control)"
        );
    }

    /// While the set-aside folder does not exist yet, the command that opens the Virtual Trash
    /// neither creates the folder nor issues a navigation request (#1434).
    #[test]
    fn open_virtual_trash_does_not_create_a_missing_folder() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::MockFileSystem;

        let fs = std::sync::Arc::new(MockFileSystem::new(vec!["C:\\"]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(fs);
        let missing = std::env::temp_dir().join(format!(
            "nf-vtrash-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        assert!(!missing.exists());

        FileOperationController::open_virtual_trash_at(
            &mut state,
            HWND(std::ptr::null_mut()),
            missing.clone(),
        );

        assert!(
            !missing.exists(),
            "a nonexistent set-aside folder must not be created"
        );
        assert!(dialogs.error_calls.lock().unwrap().is_empty());
    }

    /// Opening the Recycle Bin (#1326) must request **the same destination** as the Recycle Bin
    /// node of the tree.
    ///
    /// If it navigated to a different representation (such as the real-entity path
    /// `C:\$Recycle.Bin`), a list that cannot be restored would open, because there is no
    /// `undelete` verb there. A route that reaches a place but cannot restore is not a route.
    ///
    /// The enumeration itself is asynchronous (a job), so what is checked here is **the content
    /// of the request** (the destination and its FS) and that resolution did not fail and fall to
    /// an error dialog. The update of the current path happens at the completion of the
    /// enumeration, so it has not moved yet at this point.
    #[test]
    fn go_recycle_bin_requests_the_shell_namespace_location() {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::MockFileSystem;

        // Make the parsing name equivalent to the real machine's Recycle Bin "exist" (the test
        // state also installs the same mock as `shell_fs`, so the resolution target of
        // `shell://` becomes this as well).
        let fs = std::sync::Arc::new(
            MockFileSystem::new(vec!["C:\\", RECYCLE_BIN_PARSING_NAME]).shell_actionable(),
        );
        let (mut state, dialogs) = create_test_state_observing_dialogs(fs);

        FileOperationController::handle_go_recycle_bin(&mut state, HWND(std::ptr::null_mut()));
        let errors = dialogs.error_calls.lock().unwrap().clone();
        assert!(
            errors.is_empty(),
            "the Recycle Bin parsing name could not be resolved by the router and ended in an error: {:?}",
            errors
        );

        // Rebuild the request itself and pin that the form of the destination has not changed.
        let req = state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .prepare_set_path(VirtualPath::Shell(RECYCLE_BIN_PARSING_NAME.to_string()))
            .expect("the Recycle Bin parsing name should be resolvable");
        assert_eq!(
            req.path,
            VirtualPath::Shell(RECYCLE_BIN_PARSING_NAME.to_string()),
            "it should be requested with the same parsing name as the tree's Recycle Bin node"
        );
    }

    /// The decision to start an inline rename (#899). It splits three ways depending on what the
    /// focused row is.
    ///
    /// `..` means "neither edit in place nor a dialog (no-op)" — what it points at is the parent
    /// of the current location itself, not a rename target, and falling to the dialog would only
    /// bring up the rename UI of the parent folder. It also pins that **not even a start request
    /// is issued to the view**.
    #[test]
    fn inline_rename_start_decision_table() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::MockListView;

        // (row kind, expected decision, whether a start request is issued to the view, description)
        let cases: &[(FileType, InlineRenameStart, bool, &str)] = &[
            (
                FileType::ParentDir,
                InlineRenameStart::Ignored,
                false,
                "`..` is a no-op (and does not fall to the dialog either)",
            ),
            (
                FileType::File,
                InlineRenameStart::Started,
                true,
                "a normal file starts edit in place",
            ),
            (
                FileType::Directory,
                InlineRenameStart::Started,
                true,
                "a folder is also a target",
            ),
        ];

        for (file_type, expected, should_request, why) in cases {
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                "target".to_string(),
                PathBuf::from("C:\\dir\\target"),
                *file_type,
                0,
                None,
                0,
            ));
            assert_eq!(
                FileOperationController::start_inline_rename_at(&lv, 0, false),
                *expected,
                "{why}"
            );
            assert_eq!(
                lv.inline_rename_at.lock().unwrap().is_some(),
                *should_request,
                "{why} (whether a start request was issued to the view)"
            );
        }
    }

    /// When the focus is on the tree, `F2` **does not edit the focused row of the list** (#899
    /// review finding).
    ///
    /// The `F2` binding is `Scope::Any`, so it comes to this entry point even with tree focus.
    /// The list always keeps a focused row, so unless `last_focused_pane` is looked at, it would
    /// become "trying to rename a tree folder starts editing an item of the list instead". The
    /// target resolution rule is aligned with [`FileOperationController::get_selected_items`].
    #[test]
    fn inline_rename_ignores_list_row_when_tree_has_focus() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;
        use windows::Win32::Foundation::HWND;

        // (focus, whether a start request is issued to the list, description)
        let cases: &[(FocusedPane, bool, &str)] = &[
            (
                FocusedPane::TreeView,
                false,
                "with tree focus, the list is not edited (it goes to the dialog route)",
            ),
            (
                FocusedPane::ListView,
                true,
                "with list focus, the focused row is edited in place",
            ),
        ];

        for (focus, should_request, why) in cases {
            let mut state = create_test_state();
            state.ui.layout_state.last_focused_pane = *focus;

            // Create a state where the list keeps a focused row (this is why the mix-up happens).
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                "list-item.txt".to_string(),
                PathBuf::from("C:\\dir\\list-item.txt"),
                FileType::File,
                0,
                None,
                0,
            ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            // Note the observation handle before installing it (once it is put in a
            // `Box<dyn ...>`, its inside cannot be peeked at).
            let observed = lv.inline_rename_at.clone();
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert_eq!(observed.lock().unwrap().is_some(), *should_request, "{why}");
        }
    }

    /// Rename with tree focus (#1050). Only real-directory nodes are targets, and a pseudo node
    /// (a section heading, a Pinned item) is a **no-op** with any of `F2`, `R` and batch rename
    /// (`IDM_BATCH_RENAME`). The dimming of "Rename" and "Batch Rename" in the menu and the
    /// palette also matches the refusal at the merge point (#2461; if they disagreed, it would
    /// become "can be pressed but nothing happens").
    ///
    /// A Pinned item has the path of a real folder, so falling to the dialog route would allow
    /// renaming the pin's referent itself. That the target does not diverge across the entry
    /// points (edit in place / dialog / batch dialog) is pinned by "whether a start request is
    /// issued to the view", "whether the rename dialog is called" and "whether the batch rename
    /// dialog is called". The batch entry point had no gatekeeper until #2129, and the pin's
    /// referent could be batch-renamed from the menu bar / `[keybindings]`.
    #[test]
    fn tree_rename_targets_only_real_directory_nodes() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::presentation::command_registry;
        use crate::presentation::components::menu;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::StatusUiController;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::{MockFileSystem, MockTreeView};
        use std::sync::Arc;
        use windows::Win32::Foundation::HWND;

        let dir_item = |path: &str, name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::Directory,
                0,
                None,
                0,
            )
        };

        // (index of the node to select, whether edit in place starts, description)
        let cases: &[(usize, bool, &str)] = &[
            (0, false, "the \"Pinned\" section heading is not a target"),
            (
                1,
                false,
                "a Pinned item has a real folder's path but is not a target (and does not fall to the dialog either)",
            ),
            (2, false, "a root node is excluded even with a real path"),
            (3, true, "a folder in the real hierarchy is edited in place"),
        ];
        // The three of `F2` (the entry point of edit in place), `R` (the entry point of the
        // dialog) and batch (the explicit route of `IDM_BATCH_RENAME`) must give the same target
        // decision.
        type RenameEntry = (&'static str, fn(&mut WindowState, HWND));
        let entries: &[RenameEntry] = &[
            ("F2", FileOperationController::handle_inline_rename),
            ("R", FileOperationController::handle_rename_path),
            ("一括", FileOperationController::handle_batch_rename),
        ];

        for (entry_name, entry) in entries {
            for (selected, starts_inline, why) in cases {
                let (mut state, dialog_service) =
                    create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
                state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

                // Roots: [the pinned:// heading (child = a pinned real folder), C:\dir (child =
                // C:\dir\sub)].
                let tv = MockTreeView::new(vec![
                    dir_item(PINNED_ROOT_PATH, "Pinned"),
                    dir_item("C:\\dir", "dir"),
                ]);
                tv.expand_node(0);
                tv.expand_node(1);
                let pinned = TreeViewOperation::set_children(
                    &tv,
                    0,
                    vec![dir_item("C:\\Users\\me\\Documents", "Documents")],
                );
                let real =
                    TreeViewOperation::set_children(&tv, 1, vec![dir_item("C:\\dir\\sub", "sub")]);
                let nodes = [0usize, pinned[0], 1, real[0]];
                TreeViewOperation::select_node(&tv, nodes[*selected]);
                let observed = tv.inline_rename_at.clone();
                state.ui.tree_view_state.view = Some(Box::new(tv));
                for (node, path) in [
                    (nodes[0], PINNED_ROOT_PATH),
                    (nodes[1], "C:\\Users\\me\\Documents"),
                    (nodes[2], "C:\\dir"),
                    (nodes[3], "C:\\dir\\sub"),
                ] {
                    state
                        .ui
                        .tree_view_state
                        .item_map
                        .insert(node, VirtualPath::Physical(PathBuf::from(path)));
                }
                // If the dialog is called, the result is taken out (i.e. the queue becomes empty).
                dialog_service.push_rename_result(None);
                dialog_service.push_batch_rename_result(None);

                // Pin down even the refusal reason at the merge point (#2129) — that it is not
                // a coincidental no-op through another variant such as `Empty`.
                assert_eq!(
                    FileOperationController::rename_target(&mut state).err(),
                    (!*starts_inline).then_some(RenameRefusal::PseudoTreeNode),
                    "{entry_name}: {why} (refusal reason of rename_target)"
                );
                // The dimming of the menu and the palette also matches the refusal at the merge
                // point (#2461). This avoids "can be pressed on a pseudo node but is a no-op".
                // Check `has_target` first, so that it does not pass through dimming caused by
                // having no target.
                let ctx = StatusUiController::command_context(&state);
                assert!(
                    ctx.has_target,
                    "{entry_name}: {why} (premise: there is a target)"
                );
                for id in [menu::IDM_EDIT_RENAME, menu::IDM_BATCH_RENAME] {
                    assert_eq!(
                        command_registry::enabled(id, &ctx),
                        *starts_inline,
                        "{entry_name}: {why} (enabled state of id={id})"
                    );
                }

                with_modal_pump(&mut state, entry);

                if *entry_name == "F2" {
                    assert_eq!(
                        observed.lock().unwrap().is_some(),
                        *starts_inline,
                        "{entry_name}: {why} (start request of edit in place)"
                    );
                }
                assert_eq!(
                    dialog_service.rename_results.lock().unwrap().is_empty(),
                    // For a target node, the dialog opens with `R`. `F2` completes with edit in
                    // place, and batch does not use the single-rename dialog.
                    *starts_inline && *entry_name == "R",
                    "{entry_name}: {why} (call of the rename dialog)"
                );
                // The batch rename dialog opens only for the batch entry point and a target node,
                // and the target passed is the one node selected in the tree. It does not open
                // for a pseudo node (the pin's referent is not passed).
                let expected_batch_items: Vec<(PathBuf, String)> =
                    if *starts_inline && *entry_name == "一括" {
                        vec![(PathBuf::from("C:\\dir\\sub"), "sub".to_string())]
                    } else {
                        vec![]
                    };
                assert_eq!(
                    *dialog_service.batch_rename_items.lock().unwrap(),
                    expected_batch_items,
                    "{entry_name}: {why} (call of the batch rename dialog)"
                );
            }
        }
    }

    /// Renaming from a row of the cross-FS aggregated listing (`tag://{id}`) submits to the row's
    /// real FS (#2114).
    ///
    /// The old form (looking at the pane's pseudo file system) is refused by `writable_or_warn`
    /// because the section pseudo file system is read-only, so the dialog is not called. The
    /// source key of tag following (#1319) is pinned as well.
    #[test]
    fn a_tag_listing_renames_the_real_item_on_its_own_filesystem() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN],
            None,
        );
        let _rx = attach_listing_job_manager(&mut state);
        stand_up_tag_store(&mut state, "unused");
        dialogs.push_rename_result(Some("renamed".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        assert_eq!(
            dialogs.rename_calls.lock().unwrap().as_slice(),
            ["pin0".to_string()],
            "the row's current name must be passed to the dialog"
        );
        let ctx = state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("a rename job must be submitted and an Undo context registered");
        match ctx {
            JobHistoryContext::Forward(OperationRecord::Rename {
                fs,
                old_path,
                new_name,
                ..
            }) => {
                assert!(
                    is_same_filesystem(fs.as_ref(), local.as_ref()),
                    "it must be submitted to the row's real FS (local)"
                );
                assert_eq!(old_path, &PathBuf::from(LOCAL_PIN));
                assert_eq!(new_name, "renamed");
            }
            _ => panic!("it should be registered with a Rename context"),
        }
        let plan = state
            .ui
            .undo
            .tag_follow
            .values()
            .next()
            .expect("a tag-following plan must be registered as well");
        match plan {
            crate::application::tag_follow::TagFollowPlan::Rename { key, new_name } => {
                assert_eq!(
                    key,
                    &VirtualPath::from_string(LOCAL_PIN).to_canonical_url(),
                    "the following key must be derived from the row's value (LOCAL_PIN)"
                );
                assert_eq!(new_name, "renamed");
            }
            other => panic!("it should be a Rename following plan: {other:?}"),
        }
    }

    /// The rename-following key of the cross-FS aggregated listing is derived from **the row's
    /// value**. Deriving it from the FS boundary form (`abc123`) would flow into a key that
    /// nobody points at, `file:///abc123` (the same pattern as #2069, #2114).
    #[test]
    fn a_tag_listing_rename_key_comes_from_the_row_not_the_boundary_path() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &["gdrive://abc123"],
            None,
        );
        let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd));
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        stand_up_tag_store(&mut state, "unused");
        dialogs.push_rename_result(Some("renamed".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        let ctx = state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("a rename job must be submitted");
        match ctx {
            JobHistoryContext::Forward(OperationRecord::Rename { old_path, .. }) => {
                assert_eq!(
                    old_path,
                    &PathBuf::from("abc123"),
                    "the path passed to the FS is the boundary form"
                );
            }
            _ => panic!("it should be registered with a Rename context"),
        }
        let expected_key = VirtualPath::from_string("gdrive://abc123").to_canonical_url();
        assert!(
            !expected_key.starts_with("file://"),
            "premise: the old implementation, which derives identity_key_of from the boundary path abc123, gives file:///abc123"
        );
        let plan = state
            .ui
            .undo
            .tag_follow
            .values()
            .next()
            .expect("a tag-following plan must be registered as well");
        match plan {
            crate::application::tag_follow::TagFollowPlan::Rename { key, .. } => {
                assert_eq!(
                    key, &expected_key,
                    "it must be derived from the row's value (gdrive://abc123)"
                );
            }
            other => panic!("it should be a Rename following plan: {other:?}"),
        }
    }

    /// A row of `pinned://` is a registration record (a pin), so it cannot be renamed (the same
    /// as the pins in the tree of #1050, #2114). It is pinned on three sides: the reason from
    /// `rename_target`, via the dialog, and via edit in place.
    #[test]
    fn a_pinned_listing_refuses_rename_as_a_pin() {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let pinned_current = || VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH));

        // (a) Via the dialog (`R` / handle_rename_path).
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                pinned_current(),
                &[LOCAL_PIN],
                None,
            );
            dialogs.push_rename_result(Some("x".to_string()));

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_rename_path(s, w)
            });

            assert!(
                dialogs.rename_calls.lock().unwrap().is_empty(),
                "the dialog that renames the pin's referent must not be opened"
            );
            assert!(
                dialogs.error_calls.lock().unwrap().is_empty(),
                "it is not an FS resolution failure, so the merge point's notice is not shown either"
            );
        }

        // (b) Via edit in place (`F2` / handle_inline_rename).
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                pinned_current(),
                &[LOCAL_PIN],
                None,
            );
            let active_idx = state.ui.pane_manager.active_pane_index();
            let lv = MockListView::new();
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::FileItem::new(
                    "pin0".to_string(),
                    PathBuf::from(LOCAL_PIN),
                    crate::domain::FileType::Directory,
                    0,
                    None,
                    0,
                ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            let observed = lv.inline_rename_at.clone();
            state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert!(
                observed.lock().unwrap().is_none(),
                "edit in place does not start on a pin's row"
            );
        }

        // (c) The reason from `rename_target` itself.
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                pinned_current(),
                &[LOCAL_PIN],
                None,
            );
            assert_eq!(
                FileOperationController::rename_target(&mut state).err(),
                Some(RenameRefusal::PinnedRow)
            );
        }
    }

    /// Edit in place by `F2` checks writability on the **real FS** of the focused row of the
    /// cross-FS aggregated listing (#2114). The old form (the pane's pseudo file system) always
    /// refused as read-only, so edit in place never started.
    ///
    /// It is also pinned that when the focus has moved to the tree, it does not enter the
    /// cross-FS branch and goes to the normal tree route (a no-op if there is no target node).
    #[test]
    fn inline_rename_in_a_tag_listing_gates_on_the_row_filesystem() {
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        // (a) List focus: edit in place starts on the row's real FS (writable).
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                VirtualPath::from_string("tag://t1"),
                &[LOCAL_PIN],
                None,
            );
            let active_idx = state.ui.pane_manager.active_pane_index();
            let lv = MockListView::new();
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::FileItem::new(
                    "pin0".to_string(),
                    PathBuf::from(LOCAL_PIN),
                    crate::domain::FileType::Directory,
                    0,
                    None,
                    0,
                ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            let observed = lv.inline_rename_at.clone();
            state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert_eq!(
                *observed.lock().unwrap(),
                Some(0),
                "the row's real FS is writable, so edit in place starts (the old form refused with None)"
            );
        }

        // (b) Tree focus: it does not enter the cross-FS branch and is a no-op because there is
        // no target node.
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                VirtualPath::from_string("tag://t1"),
                &[LOCAL_PIN],
                None,
            );
            state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
            let active_idx = state.ui.pane_manager.active_pane_index();
            let lv = MockListView::new();
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::FileItem::new(
                    "pin0".to_string(),
                    PathBuf::from(LOCAL_PIN),
                    crate::domain::FileType::Directory,
                    0,
                    None,
                    0,
                ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            let observed = lv.inline_rename_at.clone();
            state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert!(
                observed.lock().unwrap().is_none(),
                "with tree focus, a list row is not edited (a no-op because the tree has no target node)"
            );
        }

        // (c) If the row's real FS is read-only, edit in place **does not start** (the control of
        //     (a); without it, a mutation that removes the row FS's `writable_or_warn` would
        //     pass).
        {
            use crate::tests::mocks::MockReadOnlyFs;
            let local = Arc::new(MockFileSystem::new(vec![]));
            let read_only: Arc<dyn crate::domain::FileSystem> =
                Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
            let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                VirtualPath::from_string("tag://t1"),
                &[CLOUD_PIN],
                Some(read_only),
            );
            let active_idx = state.ui.pane_manager.active_pane_index();
            let lv = MockListView::new();
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::FileItem::new(
                    "pin0".to_string(),
                    PathBuf::from(CLOUD_PIN),
                    crate::domain::FileType::Directory,
                    0,
                    None,
                    0,
                ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            let observed = lv.inline_rename_at.clone();
            state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert!(
                observed.lock().unwrap().is_none(),
                "edit in place does not start if the row's real FS is read-only"
            );
        }
    }

    /// The continuation by `Tab` / `Shift+Tab` (#1453) starts editing the neighboring row without
    /// passing the `F2` gatekeeper, so in the cross-FS aggregated listing writability is checked
    /// on the row's real FS **at commit time** too (#2114 self-review). In a normal listing every
    /// row has the same FS, so the gatekeeper at the entry point is enough, but `tag://{id}`
    /// differs per row.
    #[test]
    fn committing_an_inline_rename_on_a_read_only_row_of_a_tag_listing_is_refused() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let read_only: Arc<dyn crate::domain::FileSystem> =
            Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
        let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[CLOUD_PIN],
            Some(read_only),
        );
        let _rx = attach_listing_job_manager(&mut state);

        let committed = FileOperationController::commit_inline_rename(
            &mut state,
            HWND::default(),
            1,
            0,
            "renamed".to_string(),
        );

        assert!(!committed, "a commit on a read-only row is not submitted");
        assert!(
            state.ui.undo.pending.is_empty(),
            "neither a rename job nor an Undo context is registered"
        );
    }

    /// `ILVN_RENAME_COMMIT` (the commit of edit in place) also submits a row of the cross-FS
    /// aggregated listing to the real FS at commit time (#2114). The merge point of the commit is
    /// `commit_inline_rename` alone, and it is pinned separately from the `F2` entry point.
    #[test]
    fn committing_an_inline_rename_in_a_tag_listing_submits_to_the_row_filesystem() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, _dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN],
            None,
        );
        let _rx = attach_listing_job_manager(&mut state);

        let committed = FileOperationController::commit_inline_rename(
            &mut state,
            HWND::default(),
            1,
            0,
            "renamed".to_string(),
        );

        assert!(committed, "a rename job must be submitted");
        let ctx = state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("an Undo context must be registered");
        match ctx {
            JobHistoryContext::Forward(OperationRecord::Rename { fs, old_path, .. }) => {
                assert!(
                    is_same_filesystem(fs.as_ref(), local.as_ref()),
                    "it must be submitted to the row's real FS (local)"
                );
                assert_eq!(old_path, &PathBuf::from(LOCAL_PIN));
            }
            _ => panic!("it should be registered with a Rename context"),
        }
    }

    /// A batch rename of the cross-FS aggregated listing cannot be combined into one rename
    /// unless all rows are on the same FS (#2114). `request_batch_rename` requires a single FS,
    /// and Undo is also "1 batch = 1 operation", so a selection mixing separate connection
    /// destinations cannot be renamed together.
    #[test]
    fn a_tag_listing_batch_rename_requires_a_single_filesystem() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        // (a) A selection of the cross-FS aggregated listing that mixes local and cloud is refused.
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
                local.clone(),
                VirtualPath::from_string("tag://t1"),
                &[LOCAL_PIN, CLOUD_PIN],
                Some(cloud),
            );

            assert_eq!(
                FileOperationController::rename_target(&mut state).err(),
                Some(RenameRefusal::Scattered)
            );

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_rename_path(s, w)
            });

            assert!(
                dialogs.batch_rename_items.lock().unwrap().is_empty(),
                "the batch rename dialog must not be opened"
            );
            assert!(
                dialogs.rename_calls.lock().unwrap().is_empty(),
                "the single rename dialog must not be opened either"
            );
        }

        // (b) Two rows in different folders on the same `local` proceed to the batch rename dialog
        //     (the control). "Separate folders" is not a reason to refuse — the new paths of a
        //     batch are built from each row's parent (`compute_new_path`), so only the FS has to
        //     match.
        {
            let rows = ["C:\\a\\x.txt", "C:\\b\\y.txt"];
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                VirtualPath::from_string("tag://t1"),
                &rows,
                None,
            );
            dialogs.push_batch_rename_result(None);

            assert!(
                FileOperationController::rename_target(&mut state).is_ok(),
                "on the same FS it does not become Scattered"
            );
            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_rename_path(s, w)
            });

            let items = dialogs.batch_rename_items.lock().unwrap();
            assert_eq!(
                items.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(),
                rows.iter().map(PathBuf::from).collect::<Vec<_>>(),
                "the 2 rows on the same FS are passed to the batch rename dialog (the paths are the boundary form)"
            );
        }
    }

    /// Builds a batch rename plan in which every entry is a target to execute (`Ok`). A sequence
    /// of `(boundary path, new name)`. The new path follows the same rule as `compute_new_path`
    /// in [`crate::application::batch_rename`] (a boundary path without a parent is the new name
    /// itself).
    fn batch_plan(entries: &[(&str, &str)]) -> crate::application::batch_rename::RenamePlan {
        use crate::application::batch_rename::{EntryStatus, RenamePlan, RenamePlanEntry};
        RenamePlan {
            entries: entries
                .iter()
                .map(|(old, new)| {
                    let old_path = PathBuf::from(old);
                    let new_path = match old_path.parent() {
                        Some(parent) if !parent.as_os_str().is_empty() => parent.join(new),
                        _ => PathBuf::from(new),
                    };
                    RenamePlanEntry {
                        old_path: old_path.clone(),
                        old_name: old_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| (*old).to_string()),
                        new_name: (*new).to_string(),
                        new_path,
                        status: EntryStatus::Ok,
                    }
                })
                .collect(),
        }
    }

    /// Checks that the registered tag-following plan is exactly one `BatchRename` and that it is
    /// attached to **the same `JobId` as the batch rename job**, and returns its `sources`.
    ///
    /// The completion handling (`UndoController::handle_completion`) looks up `tag_follow` by the
    /// ID of the completed job, so if it is registered under an ID different from the
    /// `ForwardBatchRename` in `pending`, the following does not fire even with one entry in
    /// each. It pins not only the count and the contents but also that both can be looked up by
    /// the same key.
    fn the_only_batch_rename_follow_plan(
        state: &WindowState,
    ) -> &std::collections::HashMap<PathBuf, String> {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        assert_eq!(
            state.ui.undo.tag_follow.len(),
            1,
            "exactly one tag-following plan must be registered"
        );
        let (job_id, plan) = state.ui.undo.tag_follow.iter().next().unwrap();
        assert!(
            matches!(
                state.ui.undo.pending.get(job_id),
                Some(JobHistoryContext::ForwardBatchRename(_))
            ),
            "the following plan must be attached to the same JobId as the batch rename job (ForwardBatchRename in pending): {job_id:?}"
        );
        match plan {
            crate::application::tag_follow::TagFollowPlan::BatchRename { sources } => sources,
            other => panic!("it should be a BatchRename following plan: {other:?}"),
        }
    }

    /// A batch rename from the cross-FS aggregated listing (`tag://{id}`) builds and registers a
    /// `TagFollowPlan::BatchRename` from the source key table fixed at posting time (#1319 /
    /// #2114, #2131).
    ///
    /// The table's **key is the boundary path** (the `(old path, new path)` of the completion
    /// results come back in the boundary form, so they are looked up by it), and the **value is
    /// the canonical URL derived from the row's value** (looking it up again from the boundary
    /// path `abc123` collapses into a key that nobody points at, `file:///abc123`, the same
    /// pattern as #2069). In a normal local listing the boundary form = the row's value, so this
    /// discrepancy is invisible — both rows are put on Google Drive, pinning it where the forms
    /// of the key and the value differ.
    #[test]
    fn a_tag_listing_batch_rename_registers_a_follow_plan_keyed_by_boundary_path() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let rows = ["gdrive://abc123", "gdrive://def456"];
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &rows,
            None,
        );
        let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd));
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        stand_up_tag_store(&mut state, "unused");
        dialogs.push_batch_rename_result(Some(batch_plan(&[("abc123", "x"), ("def456", "y")])));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        // Premise: the dialog is given the boundary form, and the job has been submitted.
        assert_eq!(
            dialogs
                .batch_rename_items
                .lock()
                .unwrap()
                .iter()
                .map(|(p, _)| p.clone())
                .collect::<Vec<_>>(),
            [PathBuf::from("abc123"), PathBuf::from("def456")],
        );

        let expected: std::collections::HashMap<PathBuf, String> = rows
            .iter()
            .map(|row| {
                let key = VirtualPath::from_string(row).to_canonical_url();
                assert!(
                    !key.starts_with("file://"),
                    "premise: the old implementation, which derives identity_key_of from the boundary path, gives file:///{{id}}"
                );
                (PathBuf::from(row.trim_start_matches("gdrive://")), key)
            })
            .collect();
        assert_eq!(
            the_only_batch_rename_follow_plan(&state),
            &expected,
            "the key is the boundary path and the value is the canonical form of the row's value, and every selected row must be included"
        );
    }

    /// A batch rename from a normal listing (local) also builds and registers a
    /// `TagFollowPlan::BatchRename` from the source key table covering every selected row (#1319,
    /// #2131).
    ///
    /// This is the normal branch of `rename_target` (boundary form = the row's value). If only
    /// the cross-FS aggregated side were pinned, it would stay green even if the table were
    /// forgotten in the normal branch.
    #[test]
    fn a_local_batch_rename_registers_a_follow_plan_for_every_row() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let rows = [r"C:\a.txt", r"C:\b.txt"];
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(local);
        let lv = MockListView::new();
        for (i, row) in rows.iter().enumerate() {
            let path = PathBuf::from(row);
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            lv.model_items.lock().unwrap().push(FileItem::new(
                name,
                path,
                FileType::File,
                0,
                None,
                0,
            ));
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = rows.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        stand_up_tag_store(&mut state, "unused");
        dialogs.push_batch_rename_result(Some(batch_plan(&[
            (r"C:\a.txt", "x.txt"),
            (r"C:\b.txt", "y.txt"),
        ])));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });

        let expected: std::collections::HashMap<PathBuf, String> = rows
            .iter()
            .map(|row| {
                (
                    PathBuf::from(row),
                    VirtualPath::from_string(row).to_canonical_url(),
                )
            })
            .collect();
        assert_eq!(
            the_only_batch_rename_follow_plan(&state),
            &expected,
            "in a normal listing key = the row's value, and every selected row must be included"
        );
    }

    /// When the Undo of a batch rename partially fails, the tags go back to the old key **only
    /// for the items that actually went back**, and the items that could not be undone stay on
    /// the new key. The remaining items are on Undo and the ones that went back are on Redo, so
    /// when Redo succeeds the tags of those items are reattached to the new key (#2358). An
    /// implementation that applies to everything / applies to nothing breaks one of the
    /// intermediate checks (the old key of the items that went back, the new key of the items
    /// that could not be undone).
    #[test]
    fn partial_batch_rename_undo_moves_tags_only_for_items_that_went_back() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::presentation::windows::window_state::undo_controller::UndoController;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let key = |p: &str| VirtualPath::from_string(p).to_canonical_url();
        let rows = [r"C:\a.txt", r"C:\b.txt"];
        // The Undo of a batch rename is limited to a local FS with shell operation capability. So
        // that the pre-submission check passes, both the old names and the new names are made to
        // exist.
        let local = Arc::new(
            MockFileSystem::new(vec![r"C:\a.txt", r"C:\b.txt", r"C:\x.txt", r"C:\y.txt"])
                .shell_actionable(),
        );
        let (mut state, dialogs) = create_test_state_observing_dialogs(local);
        let lv = MockListView::new();
        for (i, row) in rows.iter().enumerate() {
            let path = PathBuf::from(row);
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            lv.model_items.lock().unwrap().push(FileItem::new(
                name,
                path,
                FileType::File,
                0,
                None,
                0,
            ));
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = rows.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let store = stand_up_tag_store(&mut state, &key(r"C:\a.txt"));
        let tag = store.tags_for(&key(r"C:\a.txt"))[0].id.clone();
        store.assign(&key(r"C:\b.txt"), &tag);
        dialogs.push_batch_rename_result(Some(batch_plan(&[
            (r"C:\a.txt", "x.txt"),
            (r"C:\b.txt", "y.txt"),
        ])));
        let window = HWND(std::ptr::null_mut());
        let op = crate::application::job_manager::file_op::BATCH_RENAME;
        let pair = |from: &str, to: &str| (PathBuf::from(from), PathBuf::from(to));
        let info =
            |items: Vec<(PathBuf, PathBuf)>| crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                items,
                ..transfer_outcome("", "")
            };
        let only_pending_job = |state: &WindowState| {
            assert_eq!(state.ui.undo.pending.len(), 1);
            *state.ui.undo.pending.keys().next().unwrap()
        };
        let has_tag = |k: &str| !store.tags_for(&key(k)).is_empty();

        // Forward: both items can be renamed, and the tags follow to the new keys.
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });
        let forward = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            forward,
            op,
            true,
            Some(info(vec![
                pair(r"C:\a.txt", r"C:\x.txt"),
                pair(r"C:\b.txt", r"C:\y.txt"),
            ])),
        );
        assert!(has_tag(r"C:\x.txt") && has_tag(r"C:\y.txt"));
        assert!(!has_tag(r"C:\a.txt") && !has_tag(r"C:\b.txt"));

        // Undo reverts only a and fails at reverting b.
        UndoController::perform_undo(&mut state, window);
        let undo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            undo,
            op,
            false,
            Some(info(vec![pair(r"C:\x.txt", r"C:\a.txt")])),
        );
        assert!(
            has_tag(r"C:\a.txt"),
            "the tag of an item that went back returns to the old key"
        );
        assert!(!has_tag(r"C:\x.txt"));
        assert!(
            has_tag(r"C:\y.txt"),
            "the tag of an item that could not be undone stays on the new key"
        );
        assert!(!has_tag(r"C:\b.txt"));
        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "what could not be undone remains on Undo"
        );
        assert_eq!(
            state.ui.undo.redo_stack.len(),
            1,
            "what went back goes to Redo"
        );

        // Redo targets only a, which went back, and if it succeeds the tag returns to the new
        // key.
        UndoController::perform_redo(&mut state, window);
        let redo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            redo,
            op,
            true,
            Some(info(vec![pair(r"C:\a.txt", r"C:\x.txt")])),
        );
        assert!(has_tag(r"C:\x.txt"));
        assert!(!has_tag(r"C:\a.txt"));
        assert!(has_tag(r"C:\y.txt"));
        assert!(state.ui.undo.redo_stack.is_empty());
    }

    /// If the FS of a row of the cross-FS aggregated listing cannot be resolved, the merge point
    /// (#2115) gives guidance before the dialog (#2114).
    #[test]
    fn a_tag_listing_row_that_cannot_be_resolved_is_reported_before_the_dialog() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[UNRESOLVABLE_PIN],
            None,
        );

        assert_eq!(
            FileOperationController::rename_target(&mut state).err(),
            Some(RenameRefusal::Unresolvable(
                SourceResolveFailure::CrossListingRows {
                    count: 1,
                    first_name: "pin0".to_string(),
                }
            ))
        );

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        assert!(
            !dialogs.error_calls.lock().unwrap().is_empty(),
            "guidance must be shown (not left unresponsive)"
        );
        assert!(
            dialogs.rename_calls.lock().unwrap().is_empty(),
            "the rename dialog must not be opened"
        );
    }

    /// A root (a drive / the root of a cloud service / a section heading) cannot be a transfer
    /// source, and is refused **before submission** with a readable message (#1164).
    ///
    /// It goes through both the tree and the list. The selection in the tree is the full
    /// `VirtualPath` of `item_map`, and the selection in the list is the item path the FS
    /// returned, and for GD / Box they are **different strings even for the same place** (the
    /// tree's `to_path_buf()` is only the trailing ID, the list's is `gdrive://{id}`). Passing
    /// only one of them leaves a hole.
    #[test]
    fn transfer_rejects_root_sources_from_tree_and_list() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::{MockFileSystem, MockListView, MockTreeView};
        use std::sync::Arc;

        // (selected location, whether it is refused, description)
        let cases: &[(&str, bool, &str)] = &[
            (
                "https://www.dropbox.com/home",
                true,
                "the Dropbox root (the form for which copy_v2 returned HTTP 400, measured)",
            ),
            ("gdrive://root", true, "the Google Drive root"),
            ("box://0", true, "the Box root"),
            (
                "https://contoso.sharepoint.com/sites/team/Shared%20Documents",
                true,
                "the SharePoint library root",
            ),
            ("cloud://", true, "the \"Cloud Drives\" section heading"),
            (
                "C:\\",
                true,
                "a drive root (the territory of the former guard = regression prevention)",
            ),
            (
                "https://www.dropbox.com/home/Work",
                false,
                "a Dropbox folder can be transferred",
            ),
            (
                "gdrive://root/abc123",
                false,
                "a Google Drive folder (with a parent chain in the tree) can be transferred",
            ),
            (
                "gdrive://abc123",
                false,
                "a Google Drive list item (single level) can be transferred — blocking this would wipe out normal copies",
            ),
            ("C:\\dir\\sub", false, "a normal folder can be transferred"),
        ];

        for (path, rejected, why) in cases {
            for from_tree in [true, false] {
                let (mut state, dialog_service) =
                    create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
                // Create the state where a cloud node is visible in the tree = its FS has been
                // resolved. Since #1545 the source FS is looked up from **the node's path**, so if
                // the slot stayed empty, resolution would fail and it would be rejected before
                // the root check.
                let cloud: std::sync::Arc<dyn crate::domain::FileSystem> =
                    Arc::new(MockFileSystem::new(vec![]));
                state.services.cloud_fs.set_dropbox(Some(cloud.clone()));
                state
                    .services
                    .cloud_fs
                    .set_google_drive(Some(cloud.clone()));
                state.services.cloud_fs.set_box_storage(Some(cloud.clone()));
                state.services.cloud_fs.set_sharepoint(Some(cloud.clone()));
                if from_tree {
                    state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
                    let tv = MockTreeView::new(vec![FileItem::new(
                        "node".to_string(),
                        PathBuf::from(*path),
                        FileType::Directory,
                        0,
                        None,
                        0,
                    )]);
                    TreeViewOperation::select_node(&tv, 0);
                    state.ui.tree_view_state.view = Some(Box::new(tv));
                    state
                        .ui
                        .tree_view_state
                        .item_map
                        .insert(0, VirtualPath::from_string(path));
                } else {
                    state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
                    let lv = MockListView::new();
                    lv.model_items.lock().unwrap().push(FileItem::new(
                        "node".to_string(),
                        PathBuf::from(*path),
                        FileType::Directory,
                        0,
                        None,
                        0,
                    ));
                    *lv.item_count.lock().unwrap() = 1;
                    lv.checked_indices.lock().unwrap().push(0);
                    state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
                }
                // It is a single pane, so passing the guard opens the destination input dialog
                // (= the mark that it proceeded to submission).
                dialog_service.push_transfer_dest_result(None);

                let entry = if from_tree { "tree" } else { "list" };
                assert_eq!(
                    FileOperationController::selection_contains_root(&state),
                    *rejected,
                    "{entry}: {why} (the D&D side shares this decision too)"
                );

                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_transfer_paths(
                        s,
                        w,
                        false,
                        TransferPlacement::Flat,
                    )
                });

                assert_eq!(
                    dialog_service.error_calls.lock().unwrap().len(),
                    usize::from(*rejected),
                    "{entry}: {why} (a refusal is notified, not left unresponsive)"
                );
                assert_eq!(
                    dialog_service
                        .transfer_dest_calls
                        .lock()
                        .unwrap()
                        .is_empty(),
                    *rejected,
                    "{entry}: {why} (if refused, the destination is not asked for)"
                );
            }
        }
    }

    /// When the tree has focus, the target path passed to FS operations is the **FS boundary
    /// form** (#1545 / #963).
    ///
    /// The tree's `to_path_buf()` returns the **canonical URL** for connection file systems
    /// (SFTP / FTP / WebDAV / S3) and `archive.zip\internal-path` for an archive. Passing this to
    /// the FS as is would be exactly the accident of #870, and for a connection file system
    /// `debug_assert_server_path` would fire. **If only the FS resolution is fixed and the path
    /// form is not, a URL would be sent to the now-correct connection file system and the symptom
    /// would get worse**, so the two are always checked together.
    ///
    /// It also pins that [`TreeController::get_tree_selected_path_with_name`], for display and
    /// logs, keeps its old form (read by `selected_virtual_sources`, the collector of D&D, and
    /// others). **There is no longer any route that restores from this form** — the clipboard
    /// path text (#863) was moved to a form that uses the node's `VirtualPath` directly (#1880).
    #[test]
    fn tree_operation_target_uses_fs_boundary_path() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockTreeView;

        // (node's VirtualPath, form passed to the FS, form for display and logs, description)
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "sftp://user@host:22/upload/sub",
                "/upload/sub",
                "sftp://user@host:22/upload/sub",
                "SFTP is a server-absolute path (passing the canonical URL causes the MKCOL accident of #870)",
            ),
            (
                "webdav://user@host:8080/dav/docs",
                "/dav/docs",
                "webdav://user@host:8080/dav/docs",
                "WebDAV is the same (the form for which the assert of #963 fires)",
            ),
            (
                "archive:///C:/a.zip!/inner/leaf",
                "inner\\leaf",
                "C:\\a.zip\\inner\\leaf",
                "an archive is the internal path. `to_path_buf()` turns into a nonexistent local absolute path",
            ),
            (
                "gdrive://root/abc123",
                "abc123",
                "abc123",
                "ID-based is the trailing ID (the side where the boundary form and the display form match = a non-regression check)",
            ),
            (
                "C:\\dir\\sub",
                "C:\\dir\\sub",
                "C:\\dir\\sub",
                "local is the same for both (non-regression of the former route)",
            ),
        ];

        for (path, boundary, lossy, why) in cases {
            let mut state = create_test_state();
            state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
            let tv = MockTreeView::new(vec![FileItem::new(
                "node".to_string(),
                PathBuf::from(*path),
                FileType::Directory,
                0,
                None,
                0,
            )]);
            TreeViewOperation::select_node(&tv, 0);
            state.ui.tree_view_state.view = Some(Box::new(tv));
            state
                .ui
                .tree_view_state
                .item_map
                .insert(0, VirtualPath::from_string(path));

            let items = FileOperationController::selection_operation_items(&state);
            assert_eq!(
                items.first().map(|(p, _)| p.to_string_lossy().to_string()),
                Some((*boundary).to_string()),
                "{why} (target of the FS operation)"
            );
            assert_eq!(
                TreeController::get_tree_selected_path_with_name(&state)
                    .map(|(p, _)| p.to_string_lossy().to_string()),
                Some((*lossy).to_string()),
                "{why} (for display and logs it stays as before = non-regression of #863)"
            );
        }
    }

    /// When the tree has focus, the FS is resolved from **the node's path** (#1545).
    ///
    /// Previously only the target was switched by `last_focused_pane`, and the FS was
    /// unconditionally the current one of the active pane. In a combination such as deleting a
    /// local folder in the tree while the active pane keeps an archive open, the path and the FS
    /// were submitted in disagreement.
    ///
    /// What is checked here is that "the FS derived from the target is returned, not the pane's
    /// current FS". If only the pane's current FS is swapped for another instance, the resolution
    /// result for the tree node (local) stays the original FS held by the router's local
    /// provider, and the two can be told apart by pointer. With list focus it is the pane's
    /// current FS as before.
    #[test]
    fn tree_focus_resolves_fs_from_the_node_not_the_active_pane() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::{MockFileSystem, MockTreeView};
        use std::sync::Arc;

        let tree_node = "C:\\dir\\sub";

        for focus in [FocusedPane::TreeView, FocusedPane::ListView] {
            let mut state = create_test_state();
            state.ui.layout_state.last_focused_pane = focus;

            // A situation where only the pane has opened another location (another FS). The tree
            // still points at local.
            let pane_fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_fs_for_test(pane_fs.clone());

            let tv = MockTreeView::new(vec![FileItem::new(
                "sub".to_string(),
                PathBuf::from(tree_node),
                FileType::Directory,
                0,
                None,
                0,
            )]);
            TreeViewOperation::select_node(&tv, 0);
            state.ui.tree_view_state.view = Some(Box::new(tv));
            state
                .ui
                .tree_view_state
                .item_map
                .insert(0, VirtualPath::from_string(tree_node));

            let (_, fs) = FileOperationController::selection_operation_target(&mut state)
                .expect("the target and the FS must be resolvable");

            match focus {
                FocusedPane::TreeView => assert!(
                    !Arc::ptr_eq(&fs, &pane_fs),
                    "the FS with tree focus is derived from the node. Using the pane's current \
                     one would throw the tree's path at another FS (#1545)"
                ),
                FocusedPane::ListView => assert!(
                    Arc::ptr_eq(&fs, &pane_fs),
                    "with list focus it is the pane's current FS as before"
                ),
            }
        }
    }

    /// The root refusal of D&D applies to **copy/move only**, and shortcut creation (Ctrl+Shift,
    /// #590) is passed as before (#1164 review [P2]).
    ///
    /// A `.lnk` can point at a root (a shortcut to `C:\` can be made in Explorer too). If it were
    /// rejected before the Link branch, `drop_effect_at` / `link_eligible` / `plan_shortcuts`
    /// would all answer "can be created" yet dropping would do nothing. Conversely, copy/move
    /// must reflect the same condition in the cursor decision (`drop_effect_at`) too, or it
    /// becomes unresponsive after an allowed cursor.
    #[test]
    fn drop_rejects_root_for_copy_move_but_keeps_shortcut() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;
        use windows::Win32::Foundation::HWND;

        // Create a list pane with only one selected item (drop destination = the pane's current
        // `C:\`).
        let state_with = |path: &str, name: &str| {
            let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::Directory,
                0,
                None,
                0,
            ));
            *lv.item_count.lock().unwrap() = 1;
            lv.checked_indices.lock().unwrap().push(0);
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
            state
        };

        // (selection, Ctrl, Shift, expected effect, description)
        let cases: &[(&str, bool, bool, Option<DropEffectKind>, &str)] = &[
            (
                "C:\\",
                true,
                true,
                Some(DropEffectKind::Link),
                "a shortcut can be created even for a root (Link is not subject to refusal)",
            ),
            (
                "C:\\",
                true,
                false,
                None,
                "copying a root is not allowed at the cursor stage (no unresponsiveness after an allowance)",
            ),
            (
                "https://www.dropbox.com/home",
                true,
                false,
                None,
                "copying a cloud root is not allowed either",
            ),
            (
                "C:\\dir\\sub",
                true,
                false,
                Some(DropEffectKind::Copy),
                "a normal folder can be copied as before",
            ),
        ];

        for (path, ctrl, shift, expected, why) in cases {
            let mut state = state_with(path, "item");
            assert_eq!(
                FileOperationController::drop_effect_at(
                    &mut state,
                    DropDestination::View {
                        view: HWND::default(),
                        x: 0,
                        y: 0,
                    },
                    *ctrl,
                    *shift
                ),
                *expected,
                "{why}"
            );
        }

        // The submission side must make the same distinction. Whether it entered the submission
        // route is seen by whether `current_op_label` was **consumed** — the label placed just
        // before submission is `take()`n by `with_job_manager_history` (the head of
        // `operations.rs`). The test state has `job_manager: None`, so nothing is put on
        // `pending_op_labels`, and the presence of the label is the only clue. The job must not be
        // run (inserting a real `JobManager` would make `NativeShortcutResolver` create a `.lnk`
        // in the real `C:\`).
        const SENTINEL: &str = "not-submitted";
        // (selection, drop effect, whether it is submitted, description)
        let drops: &[(&str, DropEffectKind, bool, &str)] = &[
            (
                "C:\\",
                DropEffectKind::Link,
                true,
                "shortcut creation for a root is submitted (Link is not subject to refusal)",
            ),
            (
                "C:\\",
                DropEffectKind::Copy,
                false,
                "copying a root is not submitted",
            ),
            (
                "C:\\dir\\sub",
                DropEffectKind::Copy,
                true,
                "copying a normal folder is submitted",
            ),
        ];

        for (path, effect, submitted, why) in drops {
            let mut state = state_with(path, "item");
            state.ui.current_op_label = Some(OpLabel::new(SENTINEL.to_string()));
            FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop {
                    target: DropDestination::View {
                        view: HWND::default(),
                        x: 0,
                        y: 0,
                    },
                    effect: *effect,
                },
            );
            assert_eq!(
                state
                    .ui
                    .current_op_label
                    .as_ref()
                    .map(|l| l.operation.as_str())
                    != Some(SENTINEL),
                *submitted,
                "{why}"
            );
        }
    }

    /// Builds a test state in which the `pinned://` list is the active pane (= the drag source)
    /// (#1252). By making the start path `pinned://`, the router puts the **real**
    /// `SectionRootFileSystem` (read-only) on that pane. Only the one source pin `pin` is put in
    /// the selected state.
    ///
    /// Pane 0 is the destination (`local` itself, writable, current `C:\`). Destination
    /// resolution stops at "the first pane that has a `list_view`", so an empty list is placed on
    /// pane 0 as well — otherwise the source's `pinned://` pane would be chosen as the
    /// destination, every item would be refused by the read-only destination, and the source FS
    /// branch we want to see would never be reached.
    fn pinned_source_state(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        pin: &str,
    ) -> WindowState {
        pinned_source_state_with(local, &[pin], None)
    }

    /// The general form of [`pinned_source_state`] (#1644). Several pins can be selected, and the
    /// Consumer OneDrive FS can be swapped for a mock.
    ///
    /// If `cloud` is injected, a pin of `https://onedrive.live.com/…` resolves as a **real
    /// cloud**. If it is not injected, resolution fails and the success route of per-item
    /// resolution cannot be taken.
    fn pinned_source_state_with(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        pins: &[&str],
        cloud: Option<std::sync::Arc<dyn crate::domain::FileSystem>>,
    ) -> WindowState {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        cross_fs_source_state_with(
            local,
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            pins,
            cloud,
        )
    }

    /// The general form of [`pinned_source_state_with`] (#1757). The current location can also be
    /// set to `tag://{id}`.
    ///
    /// There are two cross-FS aggregated listings, pins and tags, and **the branch at the entry
    /// point is decided by the form of the current location** (`pinned://` is unpin #1755,
    /// `tag://{id}` is deletion of the real entity #1757). The same container is viewed from both,
    /// so the way of building the state is kept to one, preserving "only the current location
    /// differs".
    fn cross_fs_source_state_with(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        current: VirtualPath,
        pins: &[&str],
        cloud: Option<std::sync::Arc<dyn crate::domain::FileSystem>>,
    ) -> WindowState {
        cross_fs_source_state_observing_dialogs(local, current, pins, cloud).0
    }

    /// Builds the same state as [`cross_fs_source_state_with`] and also returns the installed
    /// `MockDialogService`. For tests that want to observe and answer the delete confirmation
    /// dialog.
    fn cross_fs_source_state_observing_dialogs(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        current: VirtualPath,
        pins: &[&str],
        cloud: Option<std::sync::Arc<dyn crate::domain::FileSystem>>,
    ) -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
    ) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::pane::Pane;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::MockListView;

        let (mut state, dialogs) = create_test_state_observing_dialogs(local);
        let p0 = &state.ui.pane_manager.panes[0];
        let pinned_pane = Pane::new(
            current,
            p0.fs.clone(),
            p0.shell_fs.clone(),
            p0.cloud_fs.clone(),
            p0.auth_services.clone(),
            p0.sftp_connections.clone(),
            p0.ftp_connections.clone(),
            p0.webdav_connections.clone(),
            p0.s3_connections.clone(),
            p0.seafile_connections.clone(),
            p0.mega_connections.clone(),
            p0.wpd_devices.clone(),
            p0.archive_factory.clone_box(),
            p0.archive_providers.clone(),
            p0.tab_decorations.clone(),
        );
        state.ui.pane_manager.panes.push(pinned_pane);
        state.ui.pane_manager.set_active_pane_index(1);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(MockListView::new()));

        let lv = MockListView::new();
        for (i, pin) in pins.iter().enumerate() {
            lv.model_items.lock().unwrap().push(FileItem::new(
                format!("pin{i}"),
                PathBuf::from(*pin),
                FileType::Directory,
                0,
                None,
                0,
            ));
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = pins.len() as i32;
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(lv));
        if let Some(cloud) = cloud {
            // Resolution goes through the navigator of the source pane (`pinned://` /
            // `tag://{id}`).
            state.ui.pane_manager.panes[1]
                .active_tab_mut()
                .navigator
                .inject_onedrive_personal_fs(cloud);
        }
        (state, dialogs)
    }

    /// A local pin (the item's path is the real entity's absolute path, #657).
    const LOCAL_PIN: &str = "C:\\pinned\\folder";
    /// A cloud pin (`is_absolute()` is false). It uses a child path that is not a root — a root
    /// would fail at the gatekeeper of #1164 and never reach the source FS branch. Consumer
    /// OneDrive is used because it is the only cloud into which a test can inject a mock FS
    /// (`inject_onedrive_personal_fs`).
    const CLOUD_PIN: &str = "https://onedrive.live.com/root/docs";
    /// A pin whose FS cannot be resolved (equivalent to signed out / an unsupported scheme).
    const UNRESOLVABLE_PIN: &str = "gdrive://abc123:docs";

    /// Compressing from a row of the cross-FS aggregated listing (`pinned://` / `tag://{id}`)
    /// targets each row's real FS and the parent folder common to all rows (#2106).
    ///
    /// The old form (looking at the pane's pseudo file system) was refused because
    /// `as_compressible()` is `None` on the read-only section pseudo file system, so the dialog
    /// did not open.
    #[test]
    fn compress_from_a_cross_fs_listing_uses_the_rows_filesystem_and_parent() {
        use crate::application::job_manager::JobManager;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::CallLog;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        for current in [
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            VirtualPath::from_string("tag://t1"),
        ] {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) =
                cross_fs_source_state_observing_dialogs(local.clone(), current, &[LOCAL_PIN], None);

            let notifier = Arc::new(CapturingFileOperationNotifier::new());
            state.services.file_operation_notifier = notifier.clone();
            state.services.job_manager = Some(JobManager::new(notifier.clone()));

            dialogs.push_compress_result(Some((
                "pin0.zip".to_string(),
                ArchiveFormat::Zip,
                String::new(),
            )));

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_compress_paths(s, w)
            });

            // The dialog check is placed **before** waiting for job completion — in the old form
            // where the gatekeeper looks at the pane's pseudo file system, no job is submitted,
            // and it would fail only after waiting for the deadline of `wait_for_completion`
            // (the same reason as #2086).
            let calls = dialogs.compress_calls.lock().unwrap();
            assert_eq!(
                calls.len(),
                1,
                "the row's FS is compressible, so the dialog should open"
            );
            assert_eq!(
                calls[0].0, "pin0.zip",
                "the default name comes from the row's display name"
            );
            drop(calls);

            notifier.wait_for_completion(file_op::COMPRESS_ITEMS);

            match local.get_calls().as_slice() {
                [CallLog::CompressItems(srcs, dest, ..)] => {
                    assert_eq!(
                        srcs,
                        &vec![PathBuf::from(LOCAL_PIN)],
                        "the target is the row itself"
                    );
                    assert_eq!(
                        dest,
                        &PathBuf::from("C:\\pinned\\pin0.zip"),
                        "the destination is the row's parent folder (it fails if derived from pinned:// / tag://)"
                    );
                }
                other => panic!("compression should arrive exactly once: {other:?}"),
            }
        }
    }

    /// When several rows with **the same parent** are selected in the cross-FS aggregated
    /// listing, they are gathered into one archive (#2106).
    ///
    /// With only the success of a single row and the refusal for different parents, the mutation
    /// "always refuse for two or more rows" (`items.len() > 1`) would survive. The Issue's claim
    /// is "use the parent as the destination only when the parents of all rows agree on one", so
    /// the multi-row case on the agreeing side is pinned too.
    #[test]
    fn compress_from_a_cross_fs_listing_bundles_rows_sharing_a_parent() {
        use crate::application::job_manager::JobManager;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::CallLog;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        const SIBLING_PIN: &str = "C:\\pinned\\sibling";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            &[LOCAL_PIN, SIBLING_PIN],
            None,
        );
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier.clone()));
        dialogs.push_compress_result(Some((
            "both.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert_eq!(
            dialogs.compress_calls.lock().unwrap().len(),
            1,
            "the dialog should open for several rows whose parents agree"
        );
        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
        match local.get_calls().as_slice() {
            [CallLog::CompressItems(srcs, dest, ..)] => {
                assert_eq!(
                    srcs,
                    &vec![PathBuf::from(LOCAL_PIN), PathBuf::from(SIBLING_PIN)],
                    "both rows become the target of one archive"
                );
                assert_eq!(dest, &PathBuf::from("C:\\pinned\\both.zip"));
            }
            other => panic!("compression should arrive exactly once: {other:?}"),
        }
    }

    /// If the parent folders of the selected rows of the cross-FS aggregated listing split into
    /// two or more, compression is refused (#2106). An implementation that unconditionally uses
    /// the first row's parent as the destination would pass.
    ///
    /// The **reason** for the refusal is pinned too (`Scattered`) — the absence of a dialog and a
    /// job alone would not catch a mutation that falls to a silent `Empty` or one that makes the
    /// arm of `toast_message` `None`.
    #[test]
    fn compress_from_a_cross_fs_listing_refuses_rows_in_different_folders() {
        use crate::application::job_manager::JobManager;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            &[LOCAL_PIN, "C:\\elsewhere\\folder2"],
            None,
        );
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        assert_eq!(
            FileOperationController::compress_target(&mut state).err(),
            Some(CompressRefusal::Scattered),
            "the reason for refusing should be \"separate folders\""
        );
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert!(
            dialogs.compress_calls.lock().unwrap().is_empty(),
            "a selection whose parents do not agree must not open the dialog"
        );
        assert!(local.get_calls().is_empty(), "no job is submitted either");
    }

    /// Replaces the list of [`cross_fs_source_state_observing_dialogs`] with one in which only a
    /// single archive file is selected (#2113). The rows there are all folders (the form of a
    /// pin), so the archive row is built here.
    fn select_single_archive_row(state: &mut WindowState, name: &str, path: &str) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::MockListView;

        let lv = MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        ));
        lv.checked_indices.lock().unwrap().push(0);
        *lv.item_count.lock().unwrap() = 1;
        let active_idx = state.ui.pane_manager.active_pane_index();
        state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .list_view = Some(Box::new(lv));
    }

    /// Extracting from an archive row of the cross-FS aggregated listing (`tag://{id}`) targets
    /// the row's real FS (#2113).
    ///
    /// The old form (looking at the pane's pseudo file system with `as_compressible()`) was
    /// refused by the read-only section pseudo file system, so the dialog did not open. The
    /// default extraction destination is checked at the same time — the old form's one derived
    /// from the current location (`tag://t1`) is an unwritable place, and a user who just pressed
    /// Enter would go to write into a read-only place.
    #[test]
    fn extract_from_a_cross_fs_listing_uses_the_rows_filesystem() {
        use crate::application::job_manager::JobManager;
        use crate::domain::archive_format::ExtractOptions;
        use crate::tests::mocks::CallLog;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        const ARCHIVE_ROW: &str = "C:\\pinned\\data.zip";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[],
            None,
        );
        select_single_archive_row(&mut state, "data.zip", ARCHIVE_ROW);

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier.clone()));
        dialogs.push_extract_result(Some(("C:\\out", false)));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        // The dialog check is placed **before** waiting for job completion — in the old form no
        // job is submitted, and it would fail only after waiting for the deadline of
        // `wait_for_completion` (the same reason as #2086 / #2106).
        let calls = dialogs.extract_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "the row's FS is extractable, so the dialog should open"
        );
        assert_eq!(
            calls[0].0, "C:\\pinned",
            "the default extraction destination is the folder where the archive sits (not the current tag://t1)"
        );
        drop(calls);

        notifier.wait_for_completion(file_op::EXTRACT_ITEMS);
        match local.get_calls().as_slice() {
            [CallLog::ExtractItems(src, dest, options)] => {
                assert_eq!(
                    src,
                    &PathBuf::from(ARCHIVE_ROW),
                    "the archive is the row itself"
                );
                assert_eq!(dest, &PathBuf::from("C:\\out"));
                assert_eq!(
                    *options,
                    ExtractOptions {
                        skip_single_root: false
                    }
                );
            }
            other => panic!("extraction should arrive exactly once at the row's FS: {other:?}"),
        }
    }

    /// The input of the extraction destination also expands a folder alias (#2706). It is a
    /// confirmation route (`open_whole_archive_extract`) separate from copy / move and link, and
    /// if it did not expand, it would write to `\proj\out`.
    #[test]
    fn an_extract_destination_expands_a_folder_alias() {
        use crate::application::job_manager::JobManager;
        use crate::tests::mocks::CallLog;
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[],
            None,
        );
        select_single_archive_row(&mut state, "data.zip", "C:\\pinned\\data.zip");
        state
            .services
            .registered_folder_manager
            .add("C:\\p".to_string());
        state
            .services
            .registered_folder_manager
            .set_alias(0, Some("proj".to_string()))
            .expect("proj is a spelling that can be an alias");

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(JobManager::new(notifier.clone()));
        dialogs.push_extract_result(Some(("/proj\\out", false)));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        assert_eq!(
            dialogs.extract_calls.lock().unwrap().len(),
            1,
            "premise: it opens"
        );
        notifier.wait_for_completion(file_op::EXTRACT_ITEMS);
        match local.get_calls().as_slice() {
            [CallLog::ExtractItems(_, dest, _)] => {
                assert_eq!(dest, &PathBuf::from("C:\\p\\out"));
            }
            other => panic!("extraction should arrive exactly once: {other:?}"),
        }
    }

    /// If the FS of an archive row of the cross-FS aggregated listing (`tag://{id}`) cannot be
    /// resolved, extraction also gives guidance through the same merge point (#2115). The old
    /// form looked at the pane's pseudo file system and ended with a toast (not observable in a
    /// unit test).
    #[test]
    fn extracting_from_a_cross_fs_listing_with_an_unresolvable_row_tells_the_user() {
        use crate::application::job_manager::JobManager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[],
            None,
        );
        select_single_archive_row(&mut state, "docs.zip", "gdrive://abc123:docs.zip");
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        let calls = dialogs.error_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "if there is an unresolvable row, guidance is shown exactly once"
        );
        assert_eq!(
            calls[0].1,
            crate::fl!(
                "error-source-rows-unresolvable",
                name = "docs.zip".to_string(),
                count = 1usize
            ),
            "the wording comes from the merge point (SourceResolveFailure::message)"
        );
        drop(calls);
        assert!(
            dialogs.extract_calls.lock().unwrap().is_empty(),
            "the extraction dialog is not opened if there is an unresolvable row"
        );
        assert!(local.get_calls().is_empty(), "no job is submitted either");
    }

    /// If the FS of a row of the cross-FS aggregated listing does not support extraction
    /// (compression capability), it is refused with the reason `Unsupported` (#2113). The reason
    /// variant is pinned in order to catch a mutation that falls to a silent `Empty` or one that
    /// makes the arm of `toast_message` `None` (the same as #2106).
    ///
    /// The resolution of the target is made to succeed (a read-only mock is injected with
    /// `inject_onedrive_personal_fs`), so it can be told apart from `Unresolvable`.
    #[test]
    fn extract_target_refuses_a_cross_fs_listing_row_whose_filesystem_cannot_extract() {
        use crate::tests::mocks::MockFileSystem;
        use crate::tests::mocks::file_system_mock::MockReadOnlyFs;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let cloud: Arc<dyn crate::domain::FileSystem> =
            Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_string("tag://t1"),
            &[],
            Some(cloud),
        );
        select_single_archive_row(
            &mut state,
            "docs.zip",
            "https://onedrive.live.com/root/docs.zip",
        );

        assert_eq!(
            FileOperationController::extract_target(&mut state).err(),
            Some(ExtractRefusal::Unsupported),
            "the reason for refusing should be \"the FS does not support extraction\""
        );
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });
        assert!(
            dialogs.extract_calls.lock().unwrap().is_empty(),
            "a row on an FS that does not support it must not open the dialog"
        );
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "resolution succeeded, so no resolution-failure guidance is shown"
        );
        assert!(local.get_calls().is_empty(), "no job is submitted either");
    }

    /// It is refused when the parent of a row of the cross-FS aggregated listing cannot be a
    /// target (#2106).
    ///
    /// (a) an FS that cannot compress is mixed in, (b) there is a row whose FS cannot be
    /// resolved, (c) the parent is a section pseudo root (a selection directly under a drive,
    /// whose parent is `drives://`) — (a) fails if the compressibility gatekeeper is skipped, and
    /// (c) fails if the parent check is skipped.
    #[test]
    fn compress_from_a_cross_fs_listing_refuses_rows_without_a_compressible_parent() {
        use crate::application::job_manager::JobManager;
        use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
        use std::sync::Arc;

        struct Case {
            pins: &'static [&'static str],
            cloud: Option<Arc<dyn crate::domain::FileSystem>>,
            refusal: CompressRefusal,
            why: &'static str,
        }

        let cases = [
            Case {
                pins: &[CLOUD_PIN],
                cloud: Some(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])))),
                refusal: CompressRefusal::Unsupported,
                why: "an FS that cannot compress is mixed in",
            },
            Case {
                pins: &[UNRESOLVABLE_PIN],
                cloud: None,
                refusal: CompressRefusal::Unresolvable(SourceResolveFailure::CrossListingRows {
                    count: 1,
                    first_name: "pin0".to_string(),
                }),
                why: "there is a row whose FS cannot be resolved",
            },
            Case {
                pins: &["C:\\"],
                cloud: None,
                refusal: CompressRefusal::NoParent,
                why: "the parent is a section pseudo root (drives://)",
            },
        ];

        for Case {
            pins,
            cloud,
            refusal,
            why,
        } in cases
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
                local.clone(),
                VirtualPath::from_string("tag://t1"),
                pins,
                cloud,
            );
            state.services.job_manager = Some(JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));

            assert_eq!(
                FileOperationController::compress_target(&mut state).err(),
                Some(refusal),
                "{why}: the reason for refusing is different"
            );
            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_compress_paths(s, w)
            });

            assert!(
                dialogs.compress_calls.lock().unwrap().is_empty(),
                "{why}: the dialog must not be opened"
            );
            assert!(
                local.get_calls().is_empty(),
                "{why}: no job is submitted either"
            );
        }
    }

    /// If a row that cannot be resolved is mixed into the tag aggregate listing (`tag://{id}`),
    /// delete shows guidance at the merge point (#2115) and does not open the confirmation
    /// dialog. It used to return silently (`handle_delete_selection`).
    #[test]
    fn deleting_from_a_tag_listing_with_an_unresolvable_row_tells_the_user() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN, UNRESOLVABLE_PIN],
            None,
        );
        let _rx = attach_listing_job_manager(&mut state);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        let calls = dialogs.error_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "if there is an unresolvable row, guidance is shown exactly once"
        );
        assert_eq!(
            calls[0].1,
            crate::fl!(
                "error-source-rows-unresolvable",
                name = "pin1".to_string(),
                count = 1usize
            ),
            "the wording comes from the merge point (SourceResolveFailure::message)"
        );
        drop(calls);
        assert!(
            dialogs.delete_confirm_names.lock().unwrap().is_empty(),
            "a resolution failure is refused before the delete confirmation dialog"
        );
    }

    /// Compressing from the cross-FS aggregated listing (`pinned://`) also goes through the same
    /// merge point (#2115). In the old form `cross_fs_listing_compress_target` silently returned
    /// `None` (handled as equivalent to Empty).
    #[test]
    fn compressing_from_a_cross_fs_listing_with_an_unresolvable_row_tells_the_user() {
        use crate::application::job_manager::JobManager;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            &[LOCAL_PIN, UNRESOLVABLE_PIN],
            None,
        );
        state.services.job_manager = Some(JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        let calls = dialogs.error_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "if there is an unresolvable row, guidance is shown exactly once"
        );
        assert_eq!(
            calls[0].1,
            crate::fl!(
                "error-source-rows-unresolvable",
                name = "pin1".to_string(),
                count = 1usize
            ),
            "the wording comes from the merge point (SourceResolveFailure::message)"
        );
        drop(calls);
        assert!(
            dialogs.compress_calls.lock().unwrap().is_empty(),
            "the compression dialog is not opened if there is an unresolvable row"
        );
        assert!(local.get_calls().is_empty(), "no job is submitted either");
    }

    /// The wording of a resolution failure for a transfer (copy/move) also comes from the merge
    /// point (#2115). It fails if the old wording `error-source-fs-unavailable` is still written
    /// directly.
    #[test]
    fn transferring_from_a_cross_fs_listing_with_an_unresolvable_row_names_the_count() {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        crate::tests::i18n::init_i18n();
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_physical(PathBuf::from(PINNED_ROOT_PATH)),
            &[LOCAL_PIN, UNRESOLVABLE_PIN],
            None,
        );

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_paths(s, w, false, TransferPlacement::Flat)
        });

        let calls = dialogs.error_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "if there is an unresolvable row, guidance is shown exactly once"
        );
        assert_eq!(
            calls[0].1,
            crate::fl!(
                "error-source-rows-unresolvable",
                name = "pin1".to_string(),
                count = 1usize
            ),
            "it fails if the old wording error-source-fs-unavailable is still used"
        );
    }

    /// The allowed-or-not cursor (`drop_effect_at`) and the submission (`handle_internal_drop`)
    /// look at **the same source resolution** (#1252). If only one of them reads the active
    /// pane's current FS, a discrepancy in both directions appears in the `pinned://` list — the
    /// real entity of `pinned://` is a read-only section pseudo file system, but
    /// `selection_transfer_sources` looks up the real FS per item:
    ///
    /// - **move** of a local pin: reading the pane FS gives `SrcReadOnly` = the cursor is not
    ///   allowed. The submission has been resolved, so it goes through (the move runs with a
    ///   forbidden cursor)
    /// - **copy** of an unresolvable pin: reading the pane FS makes a copy from a read-only
    ///   source `Eligible` = the cursor is allowed. The submission is `None` and silently does
    ///   nothing (unresponsive after an allowed cursor)
    ///
    /// Running both from one table pins a discrepancy in either direction with one test.
    #[test]
    fn drop_cursor_and_submit_share_the_source_fs() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        use windows::Win32::Foundation::HWND;

        let state_with =
            |pin: &str| pinned_source_state(Arc::new(MockFileSystem::new(vec![])), pin);

        // Premise: unless the source pane's current FS is read-only, this test detects nothing.
        {
            let state = state_with(LOCAL_PIN);
            assert!(
                state.ui.pane_manager.panes[1]
                    .get_current_fs()
                    .as_writable()
                    .is_none(),
                "premise: the pane FS of pinned:// is read-only (if it were writable, no discrepancy would arise)"
            );
        }

        struct Case {
            pin: &'static str,
            /// The modifier keys on the cursor side. The submission side receives the settled
            /// `effect`, so `ctrl`/`shift` and `effect` are written as a pair so that they
            /// amount to the same operation.
            ctrl: bool,
            shift: bool,
            effect: DropEffectKind,
            cursor: Option<DropEffectKind>,
            submitted: bool,
            why: &'static str,
        }

        let cases = &[
            Case {
                pin: LOCAL_PIN,
                ctrl: false,
                shift: true,
                effect: DropEffectKind::Move,
                cursor: Some(DropEffectKind::Move),
                submitted: true,
                why: "a local pin can be moved (reading the pane FS makes only the cursor disallowed)",
            },
            Case {
                pin: LOCAL_PIN,
                ctrl: true,
                shift: false,
                effect: DropEffectKind::Copy,
                cursor: Some(DropEffectKind::Copy),
                submitted: true,
                why: "copying a local pin is allowed as before (the control)",
            },
            Case {
                pin: UNRESOLVABLE_PIN,
                ctrl: false,
                shift: true,
                effect: DropEffectKind::Move,
                cursor: None,
                submitted: false,
                why: "a pin whose FS cannot be resolved cannot be a transfer source (move)",
            },
            Case {
                pin: UNRESOLVABLE_PIN,
                ctrl: true,
                shift: false,
                effect: DropEffectKind::Copy,
                cursor: None,
                submitted: false,
                why: "an unresolvable pin cannot be copied either (reading the pane FS makes only the cursor allowed)",
            },
        ];

        // Whether it entered the submission route is seen by whether `current_op_label` was
        // **consumed** (`submit_transfer` does `take()` at its head). The test state has
        // `job_manager: None`, so the job does not run.
        const SENTINEL: &str = "not-submitted";

        for Case {
            pin,
            ctrl,
            shift,
            effect,
            cursor,
            submitted,
            why,
        } in cases
        {
            let mut state = state_with(pin);
            assert_eq!(
                FileOperationController::drop_effect_at(
                    &mut state,
                    DropDestination::View {
                        view: HWND::default(),
                        x: 0,
                        y: 0,
                    },
                    *ctrl,
                    *shift
                ),
                *cursor,
                "cursor: {why}"
            );

            let mut state = state_with(pin);
            state.ui.current_op_label = Some(OpLabel::new(SENTINEL.to_string()));
            FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop {
                    target: DropDestination::View {
                        view: HWND::default(),
                        x: 0,
                        y: 0,
                    },
                    effect: *effect,
                },
            );
            assert_eq!(
                state
                    .ui
                    .current_op_label
                    .as_ref()
                    .map(|l| l.operation.as_str())
                    != Some(SENTINEL),
                *submitted,
                "submission: {why}"
            );
        }
    }

    /// The source frozen by the spring transition (#902) is also exactly one (#1252). If the
    /// frozen side kept separate ones for the allowed-or-not check and for the submission, the
    /// discrepancy would come back only for a drag that spans a transition.
    ///
    /// That the frozen value is **the result of `selection_transfer_sources`, not the pane's
    /// current FS**, is told apart with `pinned://` (whose pane FS is a read-only section pseudo
    /// file system).
    #[test]
    fn frozen_drag_source_holds_one_source_fs() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        // (pin, whether there are frozen sources, description)
        let cases: &[(&str, bool, &str)] = &[
            (
                LOCAL_PIN,
                true,
                "a local pin resolves to the shared local FS (not the read-only pane FS)",
            ),
            (
                UNRESOLVABLE_PIN,
                false,
                "a pin whose FS cannot be resolved cannot be a transfer source",
            ),
        ];

        for (pin, has_fs, why) in cases {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let mut state = pinned_source_state(local.clone(), pin);

            FileOperationController::freeze_drag_source(&mut state);

            let frozen = state.ui.frozen_drag_source.as_ref().expect("it is frozen");
            assert_eq!(frozen.sources.is_some(), *has_fs, "{why}");
            if let Some(sources) = &frozen.sources {
                assert!(
                    sources
                        .iter()
                        .all(|s| is_same_filesystem(s.fs.as_ref(), local.as_ref())),
                    "{why} (the shared local FS itself)"
                );
            }
        }
    }

    /// Even for a selection mixing FSs, the allowed-or-not cursor and the submission agree
    /// (#1252 / #1644).
    ///
    /// Whether the gatekeeper evaluates "no move if even one item is read-only" and "check self /
    /// descendant only for items on the same FS as the destination" per item can only be
    /// confirmed **by mixing them** — the single-FS table
    /// (`drop_cursor_and_submit_share_the_source_fs`) touches neither rule.
    #[test]
    fn drop_cursor_and_submit_agree_on_a_mixed_fs_selection() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        use windows::Win32::Foundation::HWND;

        const SENTINEL: &str = "not-submitted";
        let target = DropDestination::View {
            view: HWND::default(),
            x: 0,
            y: 0,
        };
        let state_with = || {
            let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            pinned_source_state_with(
                Arc::new(MockFileSystem::new(vec![])),
                &[LOCAL_PIN, CLOUD_PIN],
                Some(cloud),
            )
        };

        let cases = &[
            MixedCase {
                ctrl: true,
                shift: false,
                effect: DropEffectKind::Copy,
                cursor: Some(DropEffectKind::Copy),
                submitted: true,
                why: "a mixed copy is allowed (this Issue was that one cloud item mixed in made the whole thing disallowed)",
            },
            MixedCase {
                ctrl: false,
                shift: true,
                effect: DropEffectKind::Move,
                cursor: Some(DropEffectKind::Move),
                submitted: true,
                why: "a mixed move is allowed too (both FSs are writable, so it does not become `SrcReadOnly`)",
            },
        ];

        for MixedCase {
            ctrl,
            shift,
            effect,
            cursor,
            submitted,
            why,
        } in cases
        {
            let mut state = state_with();
            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, *ctrl, *shift),
                *cursor,
                "cursor: {why}"
            );

            let mut state = state_with();
            state.ui.current_op_label = Some(OpLabel::new(SENTINEL.to_string()));
            FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop {
                    target,
                    effect: *effect,
                },
            );
            assert_eq!(
                state
                    .ui
                    .current_op_label
                    .as_ref()
                    .map(|l| l.operation.as_str())
                    != Some(SENTINEL),
                *submitted,
                "submission: {why}"
            );
        }
    }

    /// One case of [`drop_cursor_and_submit_agree_on_a_mixed_fs_selection`]. The cursor side
    /// receives the modifier keys and the submission side receives the settled effect, so the two
    /// are written as a pair.
    struct MixedCase {
        ctrl: bool,
        shift: bool,
        effect: DropEffectKind,
        cursor: Option<DropEffectKind>,
        submitted: bool,
        why: &'static str,
    }

    /// The selection of a synthetic listing resolves the source FS **per item** (#1644).
    ///
    /// One local pin and one cloud pin are selected, and the following are pinned at once:
    ///
    /// - the items' FSs differ (= not collapsed into a single representative)
    /// - the cloud-side path is **the FS boundary form, not the canonical URL** (#963; unless it
    ///   is the boundary form, the FS receives a spelling it does not know)
    /// - the whole selection becomes transferable (before, one cloud item mixed in made the whole
    ///   thing disallowed)
    ///
    /// The old implementation that split by `is_absolute()` returns `None` on the cloud side, so
    /// it fails at the first `expect`.
    #[test]
    fn a_synthetic_listing_resolves_the_filesystem_per_item() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let mut state =
            pinned_source_state_with(local.clone(), &[LOCAL_PIN, CLOUD_PIN], Some(cloud.clone()));

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("a mixed local + cloud selection can be a transfer source");
        assert_eq!(
            sources.len(),
            2,
            "the 2 selected items become the targets as they are"
        );

        assert_eq!(sources[0].path, PathBuf::from(LOCAL_PIN));
        assert!(
            is_same_filesystem(sources[0].fs.as_ref(), local.as_ref()),
            "the local pin is the shared local FS"
        );

        assert!(
            is_same_filesystem(sources[1].fs.as_ref(), cloud.as_ref()),
            "the cloud pin is the injected cloud FS (not collapsed into local)"
        );
        assert_eq!(
            sources[1].path,
            VirtualPath::from_string(CLOUD_PIN).fs_boundary_path(),
            "the cloud side is passed in the FS boundary form"
        );
        assert!(
            !is_same_filesystem(sources[0].fs.as_ref(), sources[1].fs.as_ref()),
            "the FSs of the 2 items differ (not collapsed into a single representative)"
        );
    }

    /// Deletion from the cross-FS aggregated listing of tags (`tag://{id}`) is submitted with
    /// the **FS of each item** (#1757 / #1318).
    ///
    /// The rows of a tag listing are real files (the same as Explorer's search results), so
    /// deleting there should delete the real entity — a different matter from the `pinned://`
    /// rows being registration records that fall to unpin (#1755). One selection spans local and
    /// cloud, so the following are pinned as a pair:
    ///
    /// - it proceeds as far as the confirmation dialog (the current FS is a read-only pseudo file
    ///   system, but the target's FS is different)
    /// - it holds no material for the reverse operation (`PendingDelete::fs` is `None` = `Opaque`
    ///   at completion)
    ///
    /// With the former alone, "it can be pressed but the history breaks" would be missed, and
    /// with the latter alone, "the history is correct but it cannot be pressed" would be.
    #[test]
    fn a_tag_listing_deletes_the_real_items_per_filesystem() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN, CLOUD_PIN],
            Some(cloud),
        );
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert_eq!(
            dialogs.delete_confirm_names.lock().unwrap().len(),
            2,
            "it must proceed as far as the confirmation dialog for the 2 selected items (this is deletion of the real entity, not removal of the tag)"
        );
        let ctx = state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("a delete job must be submitted and an Undo context registered");
        match ctx {
            JobHistoryContext::ForwardDelete(pd) => {
                assert!(
                    pd.fs.is_none(),
                    "a deletion spanning several FSs holds no material for the reverse operation (seals the accident form of #1545)"
                );
                assert_eq!(pd.paths.len(), 2, "the targets are the 2 selected items");
            }
            _ => panic!("the deletion should be registered with a ForwardDelete context"),
        }
    }

    /// **Deletion is refused if even one root is mixed in** (#1759 / PR#1773 review P1).
    ///
    /// The `selection_contains_root` put into transfer (#1164) is placed on deletion too. It had
    /// not surfaced on the list side because the current FS of the pseudo-root listing was
    /// read-only = **by accident**, and that accident does not work for the rows of the cross-FS
    /// aggregated listing, which look up the real FS per item.
    ///
    /// It must return **before the confirmation dialog** (if let through, after answering the
    /// "delete?" prompt a "path without a parent" would be passed to the FS and become a raw API
    /// error).
    #[test]
    fn a_selection_containing_a_root_is_refused_before_the_confirm_dialog() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        for permanent in [false, true] {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
                local,
                VirtualPath::from_string("tag://t1"),
                // A selection in which a normal file and a drive root coexist.
                &[LOCAL_PIN, "C:\\"],
                None,
            );
            let _rx = attach_listing_job_manager(&mut state);
            dialogs.push_delete_confirm_result(true);

            if permanent {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths_permanently(s, w)
                });
            } else {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths(s, w)
                });
            }

            assert!(
                dialogs.delete_confirm_names.lock().unwrap().is_empty(),
                "the confirmation dialog is not opened if a root is mixed in (permanent={permanent})"
            );
            assert!(
                state.ui.undo.pending.is_empty(),
                "no delete job is submitted either (permanent={permanent})"
            );
            assert!(
                !dialogs.error_calls.lock().unwrap().is_empty(),
                "guidance is shown (not left unresponsive) (permanent={permanent})"
            );
        }
    }

    /// "Drives and cloud service roots cannot be deleted" must not be shown for an empty
    /// selection (#1759; the order of the checks).
    ///
    /// If the root check were placed before the empty-selection check, just pressing `Delete`
    /// with the cursor on `..` would show the guidance.
    #[test]
    fn an_empty_selection_does_not_raise_the_root_warning() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[],
            None,
        );

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "for an empty selection no guidance is shown and it silently returns"
        );
        assert!(dialogs.delete_confirm_names.lock().unwrap().is_empty());
    }

    /// In a deletion from the cross-FS aggregated listing, **the whole selection is refused if
    /// even one item is not writable** (#1757).
    ///
    /// The rule is the same as for move (`sources_writable_or_warn`). If it were "delete only the
    /// items that can be deleted", the set the user selected and what is actually deleted would
    /// diverge. It must return **before the confirmation dialog** — if let through, the job
    /// fails after answering the "delete?" prompt (#1328).
    #[test]
    fn a_tag_listing_delete_is_rejected_when_one_item_is_read_only() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let readonly: Arc<dyn crate::domain::FileSystem> =
            Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN, CLOUD_PIN],
            Some(readonly),
        );
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            dialogs.delete_confirm_names.lock().unwrap().is_empty(),
            "the confirmation dialog is not opened if even one non-writable item is mixed in"
        );
        assert!(
            state.ui.undo.pending.is_empty(),
            "no delete job is submitted either"
        );
    }

    /// Whether permanent deletion is possible is also **settled as one for the whole selection**
    /// (#862 / #1757).
    ///
    /// If even one FS that cannot guarantee permanent deletion (equivalent to a cloud) is mixed
    /// in, the whole selection becomes a normal deletion — the user answers one confirmation, so
    /// the decision is also one. If it were split per item, an answer of "cannot be restored"
    /// would mean that only some of them can be restored (or the reverse).
    #[test]
    fn a_mixed_selection_falls_back_to_the_trash_when_one_fs_cannot_delete_permanently() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![])); // supports permanent deletion by default
        let cloud_inner = MockFileSystem::new(vec![]);
        cloud_inner.set_permanent_delete_support(false); // goes to the server-side bin
        let cloud: Arc<dyn crate::domain::FileSystem> = Arc::new(cloud_inner);
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[LOCAL_PIN, CLOUD_PIN],
            Some(cloud),
        );
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths_permanently(s, w)
        });

        assert_eq!(
            *dialogs.delete_confirm_permanent.lock().unwrap(),
            Some(false),
            "if even one item cannot guarantee permanent deletion, both the confirmation and the deletion fall to normal deletion"
        );
    }

    /// In a mixed selection, **the whole selection is refused if even one item cannot be
    /// resolved** (#1644).
    ///
    /// If only the resolved ones were carried, some of what the user selected would be silently
    /// transferred. The reason is pinned too (#2115) — `pin1` cannot be resolved, so
    /// `count: 1, first_name: "pin1"`.
    #[test]
    fn a_synthetic_listing_rejects_the_whole_selection_when_one_item_is_unresolvable() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = pinned_source_state_with(local, &[LOCAL_PIN, UNRESOLVABLE_PIN], None);

        let result = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        );
        assert_eq!(
            result.err(),
            Some(SourceResolveFailure::CrossListingRows {
                count: 1,
                first_name: "pin1".to_string(),
            }),
            "if even one item cannot be resolved, the whole selection does not become a transfer source"
        );
    }

    /// The resolution failures of the cross-FS aggregated listing are **counted by going through
    /// every row** (#2115). An implementation that returns at the first failure would fail
    /// because `count` becomes 1 — here there are 2 unresolvable rows (`UNRESOLVABLE_PIN` and the
    /// third).
    #[test]
    fn cross_fs_listing_sources_counts_every_unresolvable_row() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = pinned_source_state_with(
            local,
            &[LOCAL_PIN, UNRESOLVABLE_PIN, "gdrive://zzz999:other"],
            None,
        );

        let result = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        );
        assert_eq!(
            result.err(),
            Some(SourceResolveFailure::CrossListingRows {
                count: 2,
                first_name: "pin1".to_string(),
            }),
            "count all 2 unresolvable rows and report the first name"
        );
    }

    /// Builds a listing selection that carries locations (`FileItem::relative_dir`, #1303) as
    /// `(path, location)` pairs (#1645). Items whose location is `None` can be mixed in too.
    fn located_selection_state(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        items: &[(&str, Option<&str>)],
    ) -> WindowState {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state_with_fs(local);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        let lv = MockListView::new();
        for (i, (path, rel)) in items.iter().enumerate() {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            lv.model_items.lock().unwrap().push(
                FileItem::new(name, PathBuf::from(*path), FileType::File, 0, None, 0)
                    .with_relative_dir(rel.and_then(|r| {
                        crate::domain::file_system::RelativeLocation::from_joined(r, '\\')
                    })),
            );
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = items.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state
    }

    /// A `ConfigStore` that returns a fixed `AppConfig` (for the held-filter mask assignment
    /// tests, #2229; the same style as the tests of `omnibar_controller`).
    struct FixedConfigStore(crate::domain::config::AppConfig);

    impl crate::domain::config::ConfigStore for FixedConfigStore {
        fn load(&self) -> crate::domain::config::AppConfig {
            self.0.clone()
        }
        fn save(
            &self,
            _config: &crate::domain::config::AppConfig,
        ) -> Result<(), Box<dyn std::error::Error>> {
            Ok(())
        }
    }

    /// The listing selection state for the held-filter mask assignment tests (#2229). Every item
    /// is selected, and `is_dir` lets files and folders be mixed. It points at the setting
    /// `held_scopes_operations` and at the held filter (`held`) of the active tab.
    fn scoped_selection_state(
        items: &[(&str, bool)],
        held: Option<&str>,
        held_scopes_operations: bool,
    ) -> WindowState {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        let lv = MockListView::new();
        for (i, (path, is_dir)) in items.iter().enumerate() {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let file_type = if *is_dir {
                FileType::Directory
            } else {
                FileType::File
            };
            lv.model_items.lock().unwrap().push(FileItem::new(
                name,
                PathBuf::from(*path),
                file_type,
                0,
                None,
                0,
            ));
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = items.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[0].active_tab_mut().held_filter = held.map(str::to_string);
        state.services.config_repository = Some(Arc::new(FixedConfigStore(
            crate::domain::config::AppConfig {
                filter: Some(crate::domain::config::FilterConfig {
                    clear_on_go_up: None,
                    hide_patterns: None,
                    held_scopes_operations: Some(held_scopes_operations),
                }),
                ..Default::default()
            },
        )));
        state
    }

    /// With the setting on and a filter held, only folder items get the mask (files do not).
    #[test]
    fn scoped_sources_attach_mask_only_to_folders_when_enabled() {
        let items = [("C:\\proj\\src", true), ("C:\\proj\\readme.md", false)];
        let mut state = scoped_selection_state(&items, Some("*.txt"), true);

        let (sources, _) =
            FileOperationController::selection_transfer_sources_scoped_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
            )
            .expect("an ordinary listing can be a transfer source");

        let masks: Vec<Option<&str>> = sources.iter().map(|s| s.include_mask()).collect();
        assert_eq!(
            masks,
            vec![Some("*.txt"), None],
            "only the folder gets the mask; the top-level file does not"
        );
    }

    /// With the setting off, no mask is applied even while a filter is held.
    #[test]
    fn scoped_sources_carry_no_mask_when_disabled() {
        let items = [("C:\\proj\\src", true)];
        let mut state = scoped_selection_state(&items, Some("*.txt"), false);

        let (sources, _) =
            FileOperationController::selection_transfer_sources_scoped_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
            )
            .expect("an ordinary listing can be a transfer source");

        assert!(
            sources.iter().all(|s| s.subtree.is_none()),
            "with the setting off, no mask is applied even while a filter is held"
        );
    }

    /// No mask is applied while the tree has focus — `held_scope` is for the listing route only
    /// (see the doc of [`FileOperationController::selection_sources_inner`]).
    ///
    /// **Select a tree node for real and run the resolution through it** — if the test were
    /// written to pass with zero targets (`Err`), a regression that wrongly sets
    /// `list_scope = true` in the tree branch would stay green (the same trap as #1274).
    #[test]
    fn scoped_sources_carry_no_mask_from_the_tree() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let items = [("C:\\proj\\src", true)];
        let mut state = scoped_selection_state(&items, Some("*.txt"), true);
        // Select a node in the tree for real (the same shape as `select_tree_node`; this mod
        // cannot reach the private helper on the `copy_path_text_tests` side).
        let tree_path = "C:\\proj\\src";
        let vpath = VirtualPath::from_string(tree_path);
        let tv = MockTreeView::new(vec![FileItem::new(
            "src".to_string(),
            vpath.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state.ui.tree_view_state.item_map.insert(0, vpath);
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

        let (sources, _) =
            FileOperationController::selection_transfer_sources_scoped_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
            )
            .expect("a folder selected in the tree can be a source");

        assert!(
            !sources.is_empty(),
            "the selected tree node should be the target"
        );
        assert!(
            sources.iter().all(|s| s.subtree.is_none()),
            "resolution from the tree applies no mask"
        );
    }

    /// The reason a conditional transfer (#1451) refuses is distinguished per condition.
    ///
    /// Fails when: a token that drops out of the matching, mixed with other conditions
    /// (`*.log content:ERROR`), is let through (silently discarding `content:` and carrying every
    /// `*.log`), or the refusal reason is mixed up.
    #[test]
    fn filtered_transfer_accepts_metadata_tokens() {
        // A metadata condition (#2572) is not refused, because the job's expansion reads and
        // evaluates items one by one (#2577). A condition made of metadata conditions only is
        // not treated as "no condition" either.
        assert_eq!(filtered_transfer_refusal("*.jpg width:>1920"), None);
        assert_eq!(filtered_transfer_refusal("taken:2024"), None);
    }

    #[test]
    fn filtered_transfer_refusal_names_the_reason() {
        assert_eq!(filtered_transfer_refusal("*.jpg"), None);
        assert_eq!(filtered_transfer_refusal("size:>=1MB"), None);
        assert_eq!(
            filtered_transfer_refusal("*.log content:ERROR"),
            Some(FilteredTransferRefusal::UnsupportedToken(vec!["content"]))
        );
        assert_eq!(
            filtered_transfer_refusal("content:foo"),
            Some(FilteredTransferRefusal::UnsupportedToken(vec!["content"]))
        );
        assert_eq!(
            filtered_transfer_refusal(""),
            Some(FilteredTransferRefusal::NoCondition)
        );
        // An unreadable value of a known key is refused even if the name part remains (PR#2239
        // review P1).
        assert_eq!(
            filtered_transfer_refusal("*.log after:tomorrow"),
            Some(FilteredTransferRefusal::UnreadableToken(vec![
                "after:tomorrow".to_string()
            ]))
        );
        // An unreadable value of a key whose evaluation needs I/O is refused too (it does not
        // appear in `dropped` either, PR#2239 re-review).
        assert_eq!(
            filtered_transfer_refusal("*.log empty:bogus"),
            Some(FilteredTransferRefusal::UnreadableToken(vec![
                "empty:bogus".to_string()
            ]))
        );
        assert_eq!(
            filtered_transfer_refusal("*.log size:big"),
            Some(FilteredTransferRefusal::UnreadableToken(vec![
                "size:big".to_string()
            ]))
        );
        assert!(matches!(
            filtered_transfer_refusal("m/^img"),
            Some(FilteredTransferRefusal::BadPattern(_))
        ));
    }

    /// Tokens that decide the search scope (`in:` / `exclude:`, #1400) are refused as conditions
    /// a transfer cannot carry (the `dropped` net of `ItemCondition::parse`, the same shape as
    /// #1451 / #1406).
    #[test]
    fn exclude_token_refuses_a_filtered_transfer() {
        assert_eq!(
            filtered_transfer_refusal("*.js exclude:node_modules/"),
            Some(FilteredTransferRefusal::UnsupportedToken(vec!["exclude"]))
        );
    }

    /// Rows that match an exclusion pattern are dropped (#1406). Fails when: the folder
    /// `node_modules` remains, the file `b.tmp` remains, or an item of a different kind with the
    /// same name (a file `node_modules`) is dropped by mistake.
    #[test]
    fn retain_not_excluded_drops_matching_rows() {
        use crate::domain::exclude_patterns::ExcludePatterns;

        let patterns = ExcludePatterns::parse("*.tmp;node_modules/")
            .unwrap()
            .unwrap();
        let entries: Vec<SelectionEntry> = vec![
            (
                PathBuf::from("C:\\proj\\a.txt"),
                "a.txt".to_string(),
                None,
                false,
            ),
            (
                PathBuf::from("C:\\proj\\b.tmp"),
                "b.tmp".to_string(),
                None,
                false,
            ),
            (
                PathBuf::from("C:\\proj\\node_modules"),
                "node_modules".to_string(),
                None,
                true,
            ),
            (
                PathBuf::from("C:\\proj\\node_modules.txt"),
                "node_modules".to_string(),
                None,
                false,
            ),
        ];

        let kept = retain_not_excluded(entries, &patterns);
        let names: Vec<&str> = kept.iter().map(|(_, name, _, _)| name.as_str()).collect();
        assert_eq!(
            names,
            vec!["a.txt", "node_modules"],
            "only the *.tmp file and the folder node_modules are dropped, \
             and a file named node_modules remains (dir_only affects folders only)"
        );
        assert!(
            kept.iter().any(|(_, _, _, is_dir)| !*is_dir),
            "the remaining node_modules is the file one (is_dir=false)"
        );
    }

    /// When narrowed by an exclusion pattern, only folder items get `SubtreeFilter::Exclude`,
    /// and files do not (#1406; the same shape as the mask assignment of the held filter and of
    /// conditional transfer).
    #[test]
    fn exclude_scope_attaches_to_folders_only() {
        use crate::domain::exclude_patterns::ExcludePatterns;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        let items = [("C:\\proj\\src", true), ("C:\\proj\\readme.md", false)];
        let lv = MockListView::new();
        for (i, (path, is_dir)) in items.iter().enumerate() {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let file_type = if *is_dir {
                crate::domain::file_system::FileType::Directory
            } else {
                crate::domain::file_system::FileType::File
            };
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::file_system::FileItem::new(
                    name,
                    PathBuf::from(*path),
                    file_type,
                    0,
                    None,
                    0,
                ));
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = items.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        let patterns = ExcludePatterns::parse("*.log").unwrap().unwrap();
        let (sources, _) =
            FileOperationController::selection_transfer_sources_excluded_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
                &patterns,
            )
            .expect("an ordinary listing can be a transfer source");

        assert_eq!(sources.len(), 2, "both rows that do not match remain");
        let subtrees: Vec<bool> = sources.iter().map(|s| s.subtree.is_some()).collect();
        assert_eq!(
            subtrees,
            vec![true, false],
            "only the folder gets SubtreeFilter::Exclude; the top-level file does not"
        );
        assert!(matches!(
            sources[0].subtree,
            Some(SubtreeFilter::Exclude(_))
        ));
    }

    /// After the dialog is closed (#1406): a pattern that could be read is pushed onto the
    /// exclusion history of `HistoryManager` (`save_config` at exit writes it out from there).
    ///
    /// Fails when: it reverts to writing directly to the config file (lost when `[history]` is
    /// replaced at exit) / the pattern is not pushed onto the history.
    #[test]
    fn finishing_with_readable_patterns_records_history() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        FileOperationController::finish_transfer_excluding(
            &mut state,
            HWND::default(),
            false,
            Some("*.tmp;node_modules/".to_string()),
        );

        assert_eq!(
            state
                .services
                .history_manager
                .get_exclude_patterns()
                .unwrap(),
            vec!["*.tmp;node_modules/".to_string()]
        );
    }

    /// A canceled dialog, a blank field and an unreadable pattern are not pushed onto the history
    /// (nothing is transferred).
    ///
    /// Fails when: even a blank field or `a/b` stays in the history, and the next initial value
    /// becomes an input that cannot be read.
    #[test]
    fn finishing_without_readable_patterns_records_nothing() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        for input in [None, Some(" ; ".to_string()), Some("a/b".to_string())] {
            FileOperationController::finish_transfer_excluding(
                &mut state,
                HWND::default(),
                false,
                input,
            );
        }

        assert!(
            state
                .services
                .history_manager
                .get_exclude_patterns()
                .unwrap()
                .is_empty()
        );
    }

    /// A conditional transfer (#1451) puts the condition's mask on folders and keeps only the
    /// matching files among the directly selected ones.
    ///
    /// Fails when: a file that does not match (`b.txt`) remains, a matching file gets the mask,
    /// or the folder does not get the mask.
    #[test]
    fn filtered_sources_mask_folders_and_drop_unmatched_files() {
        let items = [
            (r"C:\proj\src", true),
            (r"C:\proj\a.jpg", false),
            (r"C:\proj\b.txt", false),
        ];
        let mut state = scoped_selection_state(&items, None, false);

        let (sources, _) =
            FileOperationController::selection_transfer_sources_filtered_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
                "*.jpg",
            )
            .expect("an ordinary listing can be a transfer source");

        let got: Vec<(&str, Option<&str>)> = sources
            .iter()
            .map(|s| (s.name.as_str(), s.include_mask()))
            .collect();
        assert_eq!(
            got,
            vec![("src", Some("*.jpg")), ("a.jpg", None)],
            "the folder gets the condition's mask, and only matching files remain"
        );
    }

    /// When the condition contains a metadata condition (#2577), directly selected files are
    /// dropped by the cheap condition (the name) only, and the remaining files also get the mask
    /// so that the evaluation is left to the job.
    ///
    /// Fails when: a file that is dropped by name (`b.txt`) remains, the UI side drops every file
    /// because of the metadata condition (`matches` is always false when a metadata condition is
    /// present), or the remaining file does not get the mask.
    #[test]
    fn filtered_sources_hand_metadata_conditions_on_files_to_the_job() {
        let items = [
            (r"C:\proj\src", true),
            (r"C:\proj\a.jpg", false),
            (r"C:\proj\b.txt", false),
        ];
        let mut state = scoped_selection_state(&items, None, false);

        let (sources, _) =
            FileOperationController::selection_transfer_sources_filtered_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
                "*.jpg width:>1000",
            )
            .expect("an ordinary listing can be a transfer source");

        let got: Vec<(&str, Option<&str>)> = sources
            .iter()
            .map(|s| (s.name.as_str(), s.include_mask()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("src", Some("*.jpg width:>1000")),
                ("a.jpg", Some("*.jpg width:>1000"))
            ],
        );
    }

    /// A conditional transfer is not layered on the held filter — even with a filter held and
    /// the setting for applying it to operations on, only the chosen condition is applied.
    #[test]
    fn filtered_sources_ignore_the_held_filter() {
        let items = [(r"C:\proj\src", true)];
        let mut state = scoped_selection_state(&items, Some("*.txt"), true);

        let (sources, _) =
            FileOperationController::selection_transfer_sources_filtered_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
                "*.jpg",
            )
            .expect("an ordinary listing can be a transfer source");

        let masks: Vec<Option<&str>> = sources.iter().map(|s| s.include_mask()).collect();
        assert_eq!(masks, vec![Some("*.jpg")]);
    }

    /// A conditional transfer also puts the mask on a folder selected in the tree (unlike the
    /// held filter, the user names the condition on the spot, so it is not limited to the
    /// listing route).
    ///
    /// Select a tree node for real and run the resolution through it (the same reason as
    /// `scoped_sources_carry_no_mask_from_the_tree`).
    #[test]
    fn filtered_sources_mask_the_tree_node_too() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let items = [(r"C:\proj\src", true)];
        let mut state = scoped_selection_state(&items, None, false);
        let vpath = VirtualPath::from_string(r"C:\proj\src");
        let tv = MockTreeView::new(vec![FileItem::new(
            "src".to_string(),
            vpath.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state.ui.tree_view_state.item_map.insert(0, vpath);
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

        let (sources, _) =
            FileOperationController::selection_transfer_sources_filtered_with_tag_keys(
                &mut state,
                TransferPlacement::Flat,
                "*.jpg",
            )
            .expect("a folder selected in the tree can be a source");

        assert!(
            !sources.is_empty(),
            "the selected tree node should be the target"
        );
        assert!(
            sources.iter().all(|s| s.include_mask() == Some("*.jpg")),
            "the condition's mask should be applied from the tree too"
        );
    }

    /// `selection_transfer_sources_with_tag_keys` (`held_scope=false`), used by deletion and
    /// the like, applies no mask even with the setting on and a filter held.
    #[test]
    fn unscoped_entries_never_carry_a_mask() {
        let items = [("C:\\proj\\src", true)];
        let mut state = scoped_selection_state(&items, Some("*.txt"), true);

        let (sources, _) = FileOperationController::selection_transfer_sources_with_tag_keys(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("an ordinary listing can be a transfer source");

        assert!(
            sources.iter().all(|s| s.subtree.is_none()),
            "the held_scope=false entry point applies no mask"
        );
    }

    /// The relative hierarchy of a hierarchy-preserving copy (#1645) comes from **the location
    /// the listing carries**.
    ///
    /// The approach of deriving a common ancestor from the selected paths is not taken — what is
    /// checked here is that "only items that have a location get a subfolder". With path
    /// arithmetic, `C:\proj\readme.md` would also get a path relative to `C:\proj`, and for the
    /// two `x.rs` items the common ancestor would shift to `C:\proj\src` so that `src` is lost.
    #[test]
    fn keep_folders_carries_the_listing_location_into_the_sources() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let items = [
            ("C:\\proj\\src\\a\\x.rs", Some("src\\a")),
            ("C:\\proj\\src\\b\\x.rs", Some("src\\b")),
            ("C:\\proj\\readme.md", None),
        ];
        let mut state = located_selection_state(Arc::new(MockFileSystem::new(vec![])), &items);

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::KeepFolders,
        )
        .expect("an ordinary listing can be a transfer source");
        let rel_dirs: Vec<Vec<String>> = sources.iter().map(|s| s.rel_dir.clone()).collect();
        assert_eq!(
            rel_dirs,
            vec![
                vec!["src".to_string(), "a".to_string()],
                vec!["src".to_string(), "b".to_string()],
                Vec::new(),
            ],
            "only items that have a location get a subfolder under the destination"
        );
    }

    /// **The absolute location of a tag aggregate (`tag://{id}`) is not used for placement even
    /// with `KeepFolders`** (#1772).
    ///
    /// The search results above are relative to the origin, so they become subfolders, but the
    /// location of a tag aggregate is absolute (`C:\work\docs` /
    /// `sftp://alice@host:22/home/alice`), and reproducing it under the destination makes no
    /// sense (`docs/dev/specs/ui/tags.md`). **The point is to read this as a pair with the
    /// relative case above** — if the `RelativeLocation::root` check goes wrong, only this case
    /// silently starts creating `work\docs`.
    ///
    /// The form before #1772 relied on "`C:` not becoming a real name"; that coincidence
    /// vanished once the head that cannot be split back was moved into `root` (#1757).
    #[test]
    fn keep_folders_does_not_reproduce_an_absolute_location() {
        use crate::domain::file_system::RelativeLocation;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let items = [
            (
                "C:\\work\\docs\\report.txt",
                RelativeLocation::absolute(
                    "C:\\",
                    vec![Arc::from("work"), Arc::from("docs")],
                    '\\',
                ),
            ),
            (
                "sftp://alice@example.com:22/home/alice/note.md",
                RelativeLocation::absolute(
                    "sftp://alice@example.com:22/",
                    vec![Arc::from("home"), Arc::from("alice")],
                    '/',
                ),
            ),
        ];
        let mut state =
            absolute_located_selection_state(Arc::new(MockFileSystem::new(vec![])), &items);

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::KeepFolders,
        )
        .expect("a tag aggregate item can be a source");
        assert!(
            sources.iter().all(|s| s.rel_dir.is_empty()),
            "an absolute location falls to directly under the destination: {:?}",
            sources.iter().map(|s| &s.rel_dir).collect::<Vec<_>>()
        );
    }

    /// Builds a listing selection that carries absolute locations (#1772) (the absolute version
    /// of [`located_selection_state`]).
    fn absolute_located_selection_state(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        items: &[(&str, Option<crate::domain::file_system::RelativeLocation>)],
    ) -> WindowState {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockListView;

        let mut state = create_test_state_with_fs(local);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        let lv = MockListView::new();
        for (i, (path, rel)) in items.iter().enumerate() {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            lv.model_items.lock().unwrap().push(
                FileItem::new(name, PathBuf::from(*path), FileType::File, 0, None, 0)
                    .with_relative_dir(rel.clone()),
            );
            lv.checked_indices.lock().unwrap().push(i as i32);
        }
        *lv.item_count.lock().unwrap() = items.len() as i32;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state
    }

    /// By default (`Flat`) the location is not mapped — the placement of the existing copy /
    /// move is unchanged (#1645).
    ///
    /// A location is always carried by search results, so an implementation that maps it
    /// without looking at `placement` would **silently change the destination of a plain
    /// `copy`**.
    #[test]
    fn flat_placement_ignores_the_listing_location() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let items = [("C:\\proj\\src\\a\\x.rs", Some("src\\a"))];
        let mut state = located_selection_state(Arc::new(MockFileSystem::new(vec![])), &items);

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("an ordinary listing can be a transfer source");
        assert!(
            sources[0].rel_dir.is_empty(),
            "Flat does not map the location (the existing placement stays)"
        );
    }

    /// The per-item resolution of a synthetic listing (`pinned://`) does not break even with
    /// `KeepFolders` (#1644 / #1645).
    ///
    /// A pin item has no location, so the result is directly under the destination — running
    /// the hierarchy-preserving copy command on a listing without a hierarchy still works as a
    /// plain copy (i.e. the command does not die there).
    #[test]
    fn keep_folders_reaches_the_synthetic_listing_branch_too() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = pinned_source_state_with(local, &[LOCAL_PIN], None);

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::KeepFolders,
        )
        .expect("a local pin can be a transfer source");
        assert!(
            sources[0].rel_dir.is_empty(),
            "a pin item has no location, so it goes directly under the destination"
        );
    }

    /// A move from a synthetic listing has no restore destination for Undo (#1644).
    ///
    /// Each pin points at a real entity in a different place, so "the restore destination
    /// directory" cannot be settled to one. While the current location was returned as is, the
    /// **string that points nowhere**, `pinned://`, became the destination of the return
    /// transfer (only the tree side excluded the pseudo root).
    #[test]
    fn a_synthetic_listing_has_no_undo_source_dir() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let state = pinned_source_state(Arc::new(MockFileSystem::new(vec![])), LOCAL_PIN);
        assert_eq!(
            FileOperationController::selection_src_parent(&state),
            None,
            "a synthetic listing has no unique restore destination (not `pinned://`)"
        );
    }

    /// The parsing name of a row of a Shell listing (`shell:Desktop` etc.) is a real file system
    /// path (#2408).
    const DESKTOP_ROW: &str = "C:\\Users\\u\\Desktop\\nf_probe";
    /// The parsing name of a Recycle Bin row (the internal representation of a deleted item,
    /// #1564).
    const BIN_ROW: &str = "C:\\$Recycle.Bin\\S-1-5-21\\$R0AK2OO";

    /// A state with every row of `rows` selected and the current location set to a Shell place
    /// (#2408). The same container as `cross_fs_source_state_with`; only the current location
    /// differs.
    fn shell_source_state(
        local: std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        current: VirtualPath,
        rows: &[&str],
    ) -> WindowState {
        cross_fs_source_state_with(local, current, rows, None)
    }

    /// A row with a real path selected in a Shell listing takes the local FS as its source, not
    /// the pane's current FS (`ShellFileSystem`) (#2408).
    ///
    /// The old form that took the pane's FS as the source has no `open_read`, so the copy fails
    /// with "Read operation is not supported" and only an empty folder is left at the
    /// destination — with that form, `fs` matches the pane's FS or stops matching the local FS,
    /// and the test fails.
    #[test]
    fn a_shell_listing_resolves_physical_rows_to_the_local_fs() {
        use crate::domain::file_system::is_same_filesystem;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = shell_source_state(
            local,
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string()),
            &[DESKTOP_ROW],
        );

        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("a row with a real path can be a source");
        let pane_fs = state.ui.pane_manager.panes[1].get_current_fs();
        assert_eq!(sources.len(), 1);
        assert_eq!(
            sources[0].path,
            PathBuf::from(DESKTOP_ROW),
            "the row's path as is"
        );
        assert!(
            is_same_filesystem(sources[0].fs.as_ref(), state.services.file_system.as_ref()),
            "the source is the local FS"
        );
        assert!(
            !is_same_filesystem(sources[0].fs.as_ref(), pane_fs.as_ref()),
            "must not take the pane's current FS (ShellFileSystem, no way to read) as the source"
        );
    }

    /// In a Shell listing, rows whose path is not a real file system path (`::{GUID}`) are
    /// **counted by going through every row**, and the whole selection is refused if there is
    /// even one (#2408). An implementation that returns at the first failure gets a `count` of 1,
    /// and one that carries only the rows it could resolve gets `Ok`; both fail.
    #[test]
    fn a_shell_listing_counts_every_row_that_is_not_a_filesystem_path() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = shell_source_state(
            local,
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string()),
            &[
                "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
                DESKTOP_ROW,
                "::{21EC2020-3AEA-1069-A2DD-08002B30309D}",
            ],
        );

        let result = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        );
        assert_eq!(
            result.err(),
            Some(SourceResolveFailure::NotFileSystemRows {
                count: 2,
                first_name: "pin0".to_string(),
            }),
            "counts all 2 rows whose parsing name is not a real path and reports the first name"
        );
    }

    /// A selection in the Recycle Bin (including a search based on it) cannot be a transfer
    /// source (#2408). If the row's `C:\$Recycle.Bin\…` were passed as a real path, it would be
    /// copied or moved in its internal representation rather than under the original name. If
    /// the Recycle Bin check is missing or comes after the Shell listing branch, the Recycle Bin
    /// itself (`Shell`) becomes `NotFileSystemRows` in the Shell listing branch, and a search
    /// based on the Recycle Bin (`Search`) becomes `Ok` in the ordinary branch; both fail.
    #[test]
    fn a_recycle_bin_listing_refuses_transfer_sources() {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        for current in [
            VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string()),
            VirtualPath::from_string(&format!("search://shell://{RECYCLE_BIN_PARSING_NAME}?q=x")),
        ] {
            assert!(
                current.is_recycle_bin(),
                "precondition: Recycle Bin context {current:?}"
            );
            let local = Arc::new(MockFileSystem::new(vec![]));
            let mut state = shell_source_state(local, current.clone(), &[BIN_ROW]);

            let result = FileOperationController::selection_transfer_sources(
                &mut state,
                TransferPlacement::Flat,
            );
            assert_eq!(
                result.err(),
                Some(SourceResolveFailure::RecycleBinItems),
                "{current:?}"
            );
        }
    }

    /// For a Recycle Bin whose current location stays `shell:RecycleBinFolder`, `is_recycle_bin`
    /// is false (observed on a real machine in #2408; typing directly into the address bar is
    /// aligned to the GUID parsing name by the navigation merge point in #2416, but routes that
    /// skip normalization remain, such as reloading a tab whose enumeration failed). Even so, if
    /// the row is in the internal representation, it is refused as a Recycle Bin row. Without
    /// the row-side check, it fails with `NotFileSystemRows` (the guidance that it is not a
    /// place).
    #[test]
    fn a_recycle_bin_opened_by_its_shell_alias_still_refuses_with_the_bin_reason() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let current = VirtualPath::from_string("shell:RecycleBinFolder");
        assert!(
            current.is_shell() && !current.is_recycle_bin(),
            "precondition: a spelling that is not judged to be a Recycle Bin context"
        );
        let mut state = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            current,
            &[DESKTOP_ROW, BIN_ROW],
        );
        assert_eq!(
            FileOperationController::selection_transfer_sources(
                &mut state,
                TransferPlacement::Flat
            )
            .err(),
            Some(SourceResolveFailure::RecycleBinItems)
        );
    }

    /// The Undo of a move from a Shell listing restores to the row's physical parent (#2408).
    /// The parsing name of the current location (`::{GUID}`) does not become the destination of
    /// the return transfer.
    #[test]
    fn move_from_a_shell_listing_undoes_to_the_physical_parent() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let state = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string()),
            &[DESKTOP_ROW, "C:\\Users\\u\\Desktop\\other"],
        );
        assert_eq!(
            FileOperationController::selection_src_parent(&state),
            Some(PathBuf::from("C:\\Users\\u\\Desktop")),
            "for rows with the same parent, that parent is the restore destination"
        );
    }

    /// `shell:Desktop` mixes the user's and the public desktop. A selection whose parents are
    /// split has no single restore destination and gives `None` (a non-reversible record)
    /// (#2408). An implementation that unconditionally returns the first row's parent gets
    /// `Some` and fails.
    #[test]
    fn move_from_a_shell_listing_with_scattered_parents_is_opaque() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let state = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string()),
            &[DESKTOP_ROW, "C:\\Users\\Public\\Desktop\\shared"],
        );
        assert_eq!(
            FileOperationController::selection_src_parent(&state),
            None,
            "a selection with split parents has no unique restore destination"
        );
    }

    const SHELL_DESKTOP_GUID: &str = "::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}";

    fn shell_desktop_state(rows: &[&str]) -> WindowState {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_shell(SHELL_DESKTOP_GUID.to_string()),
            rows,
        )
    }

    /// The name of a transfer source is the end of the path (the real name), not the row's
    /// display name (#2414). The row's name (`pin0` in the fixture) is a display name that loses
    /// the extension and can also be an alias of `desktop.ini`, and `CreateLinksJob` and the
    /// Undo restore of a lift use it as the destination name. With the display name, it becomes
    /// `pin0` and fails.
    #[test]
    fn shell_listing_sources_name_rows_by_their_file_name() {
        let mut state = shell_desktop_state(&[DESKTOP_ROW]);
        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("a row with a real path can be a source");
        assert_eq!(sources[0].name, "nf_probe");
    }

    /// A rename in a Shell listing is done on the row's real path in the local FS, under the real
    /// name (#2414). The old form that returns the pane's FS (`ShellFileSystem`) gets the rename
    /// refused, and with the display name it becomes `pin0`.
    #[test]
    fn rename_target_in_a_shell_listing_uses_the_local_fs_and_file_name() {
        use crate::domain::file_system::is_same_filesystem;

        let mut state = shell_desktop_state(&[DESKTOP_ROW]);
        let (items, fs, _table) = FileOperationController::rename_target(&mut state)
            .expect("a row with a real path can be renamed");
        let pane_fs = state.ui.pane_manager.panes[1].get_current_fs();
        assert_eq!(
            items,
            vec![(PathBuf::from(DESKTOP_ROW), "nf_probe".to_string())]
        );
        assert!(is_same_filesystem(
            fs.as_ref(),
            state.services.file_system.as_ref()
        ));
        assert!(!is_same_filesystem(fs.as_ref(), pane_fs.as_ref()));
    }

    /// Even in a Shell listing, a `::{GUID}` row and a row in the Recycle Bin's internal
    /// representation are not rename targets (#2414). The reason variant is pinned down too.
    #[test]
    fn rename_target_in_a_shell_listing_refuses_recycle_and_guid_rows() {
        let mut state = shell_desktop_state(&["::{21EC2020-3AEA-1069-A2DD-08002B30309D}"]);
        assert_eq!(
            FileOperationController::rename_target(&mut state).err(),
            Some(RenameRefusal::Unresolvable(
                SourceResolveFailure::NotFileSystemRows {
                    count: 1,
                    first_name: "pin0".to_string(),
                }
            ))
        );

        let mut state = shell_desktop_state(&[BIN_ROW]);
        assert_eq!(
            FileOperationController::rename_target(&mut state).err(),
            Some(RenameRefusal::Unresolvable(
                SourceResolveFailure::RecycleBinItems
            ))
        );
    }

    /// Compression in a Shell listing writes to the row's parent in the local FS (#2414). If the
    /// parents are split, it is `Scattered`.
    #[test]
    fn compress_target_in_a_shell_listing_writes_next_to_the_rows() {
        use crate::domain::file_system::is_same_filesystem;

        let mut state = shell_desktop_state(&[DESKTOP_ROW]);
        let (items, fs, dest_dir) = FileOperationController::compress_target(&mut state)
            .expect("a row with a real path can be compressed");
        assert_eq!(dest_dir, PathBuf::from("C:\\Users\\u\\Desktop"));
        assert_eq!(
            items,
            vec![(PathBuf::from(DESKTOP_ROW), "nf_probe".to_string())]
        );
        assert!(is_same_filesystem(
            fs.as_ref(),
            state.services.file_system.as_ref()
        ));

        let mut state = shell_desktop_state(&[DESKTOP_ROW, "C:\\Users\\Public\\Desktop\\x"]);
        assert_eq!(
            FileOperationController::compress_target(&mut state).err(),
            Some(CompressRefusal::Scattered)
        );
    }

    /// Extracting an archive in a Shell listing makes the archive's parent the default extract
    /// destination and runs in the local FS (#2414).
    #[test]
    fn extract_target_in_a_shell_listing_defaults_to_the_archive_parent() {
        use crate::domain::file_system::is_same_filesystem;

        let mut state = shell_desktop_state(&[DESKTOP_ROW]);
        let (path, fs, initial_dest) = FileOperationController::extract_target(&mut state)
            .expect("a row with a real path can be an extraction target");
        assert_eq!(path, PathBuf::from(DESKTOP_ROW));
        assert_eq!(initial_dest, "C:\\Users\\u\\Desktop");
        assert!(is_same_filesystem(
            fs.as_ref(),
            state.services.file_system.as_ref()
        ));
    }

    /// The parent-match check (#2414). Some if they match, None if they are split or empty.
    #[test]
    fn shell_listing_common_parent_requires_every_row_to_agree() {
        fn entry(path: &str) -> SelectionEntry {
            (PathBuf::from(path), "n".to_string(), None, true)
        }
        assert_eq!(
            shell_listing_common_parent(&[entry(DESKTOP_ROW), entry("C:\\Users\\u\\Desktop\\b")]),
            Some(PathBuf::from("C:\\Users\\u\\Desktop"))
        );
        assert_eq!(
            shell_listing_common_parent(&[
                entry(DESKTOP_ROW),
                entry("C:\\Users\\Public\\Desktop\\x")
            ]),
            None
        );
        assert_eq!(shell_listing_common_parent(&[]), None);
    }

    /// Starting edit in place on a Shell listing row (display name `pin0`, real path) makes the
    /// initial text the real name (the end of the path) (#2414). If `rows_named_by_path` is
    /// false, there is no override as before.
    #[test]
    fn inline_rename_in_a_shell_listing_starts_with_the_file_name() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::MockListView;

        for (rows_named_by_path, expected) in [(true, Some("nf_probe".to_string())), (false, None)]
        {
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                "pin0".to_string(),
                PathBuf::from(DESKTOP_ROW),
                FileType::File,
                0,
                None,
                0,
            ));
            *lv.item_count.lock().unwrap() = 1;
            assert_eq!(
                FileOperationController::start_inline_rename_at(&lv, 0, rows_named_by_path),
                InlineRenameStart::Started
            );
            assert_eq!(*lv.inline_rename_initial.lock().unwrap(), expected);
        }

        // A row without a path end (a drive) does not start editing in a Shell listing (PR#2425
        // review P2). If it did, "a listing edited by real name" would not reach the view, and a
        // `Tab` continuation from there would open with the display name.
        let lv = MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "ローカル ディスク (C:)".to_string(),
            PathBuf::from("C:\\"),
            FileType::Directory,
            0,
            None,
            0,
        ));
        *lv.item_count.lock().unwrap() = 1;
        assert_eq!(
            FileOperationController::start_inline_rename_at(&lv, 0, true),
            InlineRenameStart::Ignored
        );
        assert_eq!(
            *lv.inline_rename_at.lock().unwrap(),
            None,
            "editing does not start"
        );
    }

    /// A pending edit such as a `Tab` continuation (`try_begin_pending_inline_rename`) also
    /// starts editing from the real name in a Shell listing (#2414). It fails under a mutation
    /// that passes `false` without looking at the pane's current location.
    #[test]
    fn a_pending_inline_edit_in_a_shell_listing_starts_with_the_file_name() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::MockListView;

        let mut state = shell_desktop_state(&[]);
        let lv = MockListView::new();
        let initial = lv.inline_rename_initial.clone();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "pin0".to_string(),
            PathBuf::from(DESKTOP_ROW),
            FileType::File,
            0,
            None,
            0,
        ));
        *lv.item_count.lock().unwrap() = 1;
        state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .pending_inline_rename = Some(PendingInlineEdit::by_item(
            "pin0".to_string(),
            PathBuf::from(DESKTOP_ROW),
        ));

        FileOperationController::try_begin_pending_inline_rename(&mut state, 1);

        assert_eq!(initial.lock().unwrap().as_deref(), Some("nf_probe"));
    }

    /// Committing an edit in place in a Shell listing posts the row's real path to the local FS
    /// with the real name as the old name (#2414). The old form that posts to the pane's
    /// `ShellFileSystem` fails at commit, and if the row's display name (`pin0`) were the old
    /// name, Undo would try to revert to `pin0`.
    #[test]
    fn commit_inline_rename_in_a_shell_listing_targets_the_local_fs() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let mut state = shell_desktop_state(&[DESKTOP_ROW]);
        let _rx = attach_listing_job_manager(&mut state);

        let committed = FileOperationController::commit_inline_rename(
            &mut state,
            HWND::default(),
            1,
            0,
            "renamed".to_string(),
        );

        assert!(committed, "a rename job should be posted");
        let ctx = state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("an Undo context should be registered");
        match ctx {
            JobHistoryContext::Forward(OperationRecord::Rename {
                fs,
                old_path,
                old_name,
                ..
            }) => {
                assert!(is_same_filesystem(
                    fs.as_ref(),
                    state.services.file_system.as_ref()
                ));
                assert_eq!(old_path, &PathBuf::from(DESKTOP_ROW));
                assert_eq!(old_name, "nf_probe", "the old name is the real name");
            }
            _ => panic!("should be registered with a Rename context"),
        }
    }

    /// The row is verified at commit time too (a `Tab` continuation does not pass the entry
    /// gatekeeper, the lesson of #2114). A `::{GUID}` row is not posted.
    #[test]
    fn commit_inline_rename_in_a_shell_listing_refuses_a_non_filesystem_row() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = shell_desktop_state(&["::{21EC2020-3AEA-1069-A2DD-08002B30309D}"]);
        let _rx = attach_listing_job_manager(&mut state);

        let committed = FileOperationController::commit_inline_rename(
            &mut state,
            HWND::default(),
            1,
            0,
            "renamed".to_string(),
        );

        assert!(!committed);
        assert!(state.ui.undo.pending.is_empty());
    }

    /// "This PC" (`::{20D04FE0-…}`) is also a Shell listing, and a drive row passes the real-path
    /// check because it is an absolute path (`C:\`). A root row is not a rename target (#2414
    /// self-review high) — letting it through would post `C:\` to a local FS rename and leave a
    /// non-reversible record with the display name as the old name. It is refused on both the
    /// dialog route (`rename_target`) and the commit that a `Tab` continuation passes straight
    /// through (`commit_inline_rename`).
    #[test]
    fn a_drive_row_in_a_shell_listing_is_not_renamed() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let mut state = shell_desktop_state(&["C:\\"]);
        assert_eq!(
            FileOperationController::rename_target(&mut state).err(),
            Some(RenameRefusal::RootRow)
        );

        let mut state = shell_desktop_state(&["C:\\"]);
        let _rx = attach_listing_job_manager(&mut state);
        let committed = FileOperationController::commit_inline_rename(
            &mut state,
            HWND::default(),
            1,
            0,
            "renamed".to_string(),
        );
        assert!(!committed, "a drive row is not posted");
        assert!(state.ui.undo.pending.is_empty());
    }

    /// The Shell branch of the `F2` entry point (`handle_inline_rename`) (#2414 self-review
    /// medium).
    ///
    /// - A row with a real path starts editing from the **real name**. Under a mutation where
    ///   the entry point passes `start_inline_rename_at(.., false)`, it starts with the display
    ///   name (`pin0`) and the rename drops the extension.
    /// - A `::{GUID}` row and a drive row do not start editing (the entry point verifies the
    ///   row).
    #[test]
    fn inline_rename_entry_in_a_shell_listing_starts_with_the_file_name() {
        use crate::tests::mocks::MockListView;

        for (row, expected_start, expected_initial) in [
            (DESKTOP_ROW, Some(0), Some("nf_probe".to_string())),
            ("::{21EC2020-3AEA-1069-A2DD-08002B30309D}", None, None),
            ("C:\\", None, None),
        ] {
            let mut state = shell_desktop_state(&[row]);
            let active_idx = state.ui.pane_manager.active_pane_index();
            let lv = MockListView::new();
            lv.model_items
                .lock()
                .unwrap()
                .push(crate::domain::FileItem::new(
                    "pin0".to_string(),
                    PathBuf::from(row),
                    crate::domain::FileType::File,
                    0,
                    None,
                    0,
                ));
            *lv.item_count.lock().unwrap() = 1;
            *lv.selected_index.lock().unwrap() = Some(0);
            let started = lv.inline_rename_at.clone();
            let initial = lv.inline_rename_initial.clone();
            state.ui.pane_manager.panes[active_idx]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));

            FileOperationController::handle_inline_rename(&mut state, HWND::default());

            assert_eq!(*started.lock().unwrap(), expected_start, "row={row}");
            assert_eq!(*initial.lock().unwrap(), expected_initial, "row={row}");
        }
    }

    /// The drag source of a Shell listing is real paths (`CF_HDROP`), not a virtual stream. The
    /// Recycle Bin gives `None` for both (#2408). With the old form where the local check looks
    /// only at the identity of the current FS, `local_paths` becomes `None`, and the virtual
    /// entry side tries to build from `ShellFileSystem` and fails.
    #[test]
    fn drag_source_from_a_shell_listing_is_local_paths_not_virtual() {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        use windows::Win32::Foundation::HWND;

        let state = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string()),
            &[DESKTOP_ROW],
        );
        assert_eq!(
            FileOperationController::drag_source_local_paths(&state),
            Some(vec![PathBuf::from(DESKTOP_ROW)])
        );
        assert!(
            FileOperationController::drag_source_virtual_entries(&state, HWND::default()).is_none()
        );

        let bin = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_shell(RECYCLE_BIN_PARSING_NAME.to_string()),
            &[BIN_ROW],
        );
        assert!(
            FileOperationController::drag_source_local_paths(&bin).is_none(),
            "a Recycle Bin row is an internal representation, so it is not put on CF_HDROP"
        );
        assert!(
            FileOperationController::drag_source_virtual_entries(&bin, HWND::default()).is_none()
        );

        // A `shell:RecycleBinFolder` left as an alias is not judged to be the Recycle Bin as the
        // current location (PR#2413 review; typing directly is normalized in #2416, but routes
        // that skip normalization remain). If the row is an internal representation, it is not
        // put on CF_HDROP regardless of the current location's spelling.
        let alias = shell_source_state(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_string("shell:RecycleBinFolder"),
            &[DESKTOP_ROW, BIN_ROW],
        );
        assert!(
            FileOperationController::drag_source_local_paths(&alias).is_none(),
            "a Recycle Bin row opened via an alias is not put on CF_HDROP either"
        );
        assert!(
            FileOperationController::drag_source_virtual_entries(&alias, HWND::default()).is_none()
        );
    }

    /// Deletion from a Shell listing is carried out on the real entity (the local FS), and the
    /// whole selection is refused if a row that is not a real path is mixed in (#2408). The
    /// pane's current FS is swapped for an FS with no way to write (a stand-in for
    /// `ShellFileSystem`).
    ///
    /// The old form that takes the pane's FS as the source stops at the read-only guard and no
    /// confirmation dialog appears (`None`), so it fails at the first assertion. A form that
    /// silently drops the `::{GUID}` row and deletes the rest fails at the second.
    #[test]
    fn delete_from_a_shell_listing_reaches_the_local_fs_and_refuses_non_filesystem_rows() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
        use std::sync::Arc;

        let desktop =
            VirtualPath::from_shell("::{B4BFCC3A-DB2C-424C-B029-7FE99A87C641}".to_string());
        let read_only_pane = |state: &mut WindowState| {
            state.ui.pane_manager.panes[1]
                .active_tab_mut()
                .navigator
                .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));
        };

        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            Arc::new(MockFileSystem::new(vec![])),
            desktop.clone(),
            &[DESKTOP_ROW],
            None,
        );
        read_only_pane(&mut state);
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(false);
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });
        assert_eq!(
            *dialogs.delete_confirm_permanent.lock().unwrap(),
            Some(false),
            "a real-path row takes the local FS as its source and reaches the delete confirmation"
        );

        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            Arc::new(MockFileSystem::new(vec![])),
            desktop,
            &[DESKTOP_ROW, "::{21EC2020-3AEA-1069-A2DD-08002B30309D}"],
            None,
        );
        read_only_pane(&mut state);
        let _rx = attach_listing_job_manager(&mut state);
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });
        assert_eq!(
            *dialogs.delete_confirm_permanent.lock().unwrap(),
            None,
            "if a non-real-path row is mixed in, the whole selection is refused before confirming"
        );
    }

    /// A state with the `pinned://` listing open, all of `pins` selected, and pin management and
    /// dialog observation set up (#1755).
    fn pinned_listing_state(
        pins: &[&str],
    ) -> (
        WindowState,
        std::sync::Arc<crate::application::pinned_folder_manager::PinnedFolderManager>,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
    ) {
        use crate::application::pinned_folder_manager::PinnedFolderManager;
        use crate::tests::mocks::{MockDialogService, MockFileSystem};
        use std::sync::Arc;

        let mut state = pinned_source_state_with(Arc::new(MockFileSystem::new(vec![])), pins, None);
        let mgr = Arc::new(PinnedFolderManager::new());
        // `load_state` normalizes each string to a canonical URL (the same route as loading the
        // config).
        mgr.load_state(&pins.iter().map(|p| (*p).to_string()).collect::<Vec<_>>());
        state
            .services
            .cloud_fs
            .set_pinned_folder_manager(mgr.clone());
        let dialogs = Arc::new(MockDialogService::new());
        state.services.dialog_service = dialogs.clone();
        (state, mgr, dialogs)
    }

    /// A row of the `pinned://` listing is a registration record called a "pin", not the folder
    /// it refers to (#1755).
    ///
    /// `Delete` on a multiple selection unpins **all** the selected pins and does not go on to
    /// delete the real entities. **The same goes for permanent deletion (`Shift+Delete`)** —
    /// there is no "permanent" stage for a record.
    ///
    /// The observation point for "does not go on" is the **confirmation dialog**. If it appears,
    /// the path that deletes the real entity has been entered, after the user was made to
    /// answer the delete confirmation (looking only at whether a job exists cannot be told apart
    /// from stopping at the confirmation).
    #[test]
    fn deleting_in_the_pinned_listing_unpins_instead_of_deleting_the_folders() {
        for permanent in [false, true] {
            let (mut state, mgr, dialogs) = pinned_listing_state(&[LOCAL_PIN, CLOUD_PIN]);
            // If a confirmation appears, answer "Yes". This test asserts that none appears, but
            // without a prepared answer it could not be told apart from "merely stopped at the
            // default false".
            dialogs
                .delete_confirm_results
                .lock()
                .unwrap()
                .push_back(true);

            if permanent {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths_permanently(s, w)
                });
            } else {
                with_modal_pump(&mut state, |s, w| {
                    FileOperationController::handle_delete_paths(s, w)
                });
            }

            assert!(
                mgr.to_vec().is_empty(),
                "all the selected pins are unpinned (permanent={permanent}): {:?}",
                mgr.to_vec()
            );
            assert!(
                dialogs.delete_confirm_names.lock().unwrap().is_empty(),
                "must not show the confirmation for deleting real entities (permanent={permanent})"
            );
        }
    }

    /// A sync client's root (an absolute local path, #1508).
    const SYNC_ROOT_A: &str = r"C:\Users\x\OneDrive";
    const SYNC_ROOT_B: &str = r"C:\Users\x\Dropbox";

    /// A state with the `sync://` listing open, all of `roots` selected, and dialog observation
    /// set up (#2440). The destination is pane 0 (local, writable, current location `C:\`).
    fn synced_listing_state(
        roots: &[&str],
    ) -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockFileSystem>,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
    ) {
        use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (state, dialogs) = cross_fs_source_state_observing_dialogs(
            local.clone(),
            VirtualPath::from_physical(PathBuf::from(SYNCED_ROOT_PATH)),
            roots,
            None,
        );
        (state, local, dialogs)
    }

    /// A state with the row (`SYNC_ROOT_A`) of the tree's "Synced folders" section selected
    /// (#2440). If `real` is true, it selects a node of the real hierarchy (`C:\dir\sub`)
    /// instead, which is not in the synced section (as a control). The active pane is 0 (local,
    /// writable), and the listing's selection is empty.
    fn synced_tree_state(
        real: bool,
    ) -> (
        WindowState,
        std::sync::Arc<crate::tests::mocks::MockDialogService>,
    ) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::mocks::{MockFileSystem, MockListView, MockTreeView};
        use std::sync::Arc;

        let dir = |path: &str, name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::Directory,
                0,
                None,
                0,
            )
        };
        let (mut state, dialogs) =
            create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(MockListView::new()));
        let tv = MockTreeView::new(vec![
            dir(SYNCED_ROOT_PATH, SYNCED_ROOT_PATH),
            dir(r"C:\dir", "dir"),
        ]);
        let roots = tv.root_nodes();
        tv.expand_node(roots[0]);
        let synced =
            TreeViewOperation::set_children(&tv, roots[0], vec![dir(SYNC_ROOT_A, "OneDrive")]);
        tv.expand_node(roots[1]);
        let sub = TreeViewOperation::set_children(&tv, roots[1], vec![dir(r"C:\dir\sub", "sub")]);
        TreeViewOperation::select_node(&tv, if real { sub[0] } else { synced[0] });
        state.ui.tree_view_state.view = Some(Box::new(tv));
        let map = &mut state.ui.tree_view_state.item_map;
        map.insert(
            roots[0],
            VirtualPath::Physical(PathBuf::from(SYNCED_ROOT_PATH)),
        );
        map.insert(roots[1], VirtualPath::Physical(PathBuf::from(r"C:\dir")));
        map.insert(synced[0], VirtualPath::Physical(PathBuf::from(SYNC_ROOT_A)));
        map.insert(sub[0], VirtualPath::Physical(PathBuf::from(r"C:\dir\sub")));
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        (state, dialogs)
    }

    /// Copying rows of the `sync://` listing takes the **local FS** as the source for each row
    /// (#2440).
    ///
    /// **Fails when**: `sync://` is removed from `is_cross_fs_listing` (the source goes back to
    /// the current section pseudo file system, `is_same_filesystem` becomes false, and the row's
    /// absolute path cannot be looked up).
    #[test]
    fn copying_from_the_synced_listing_resolves_each_row_to_the_local_fs() {
        use crate::domain::file_system::is_same_filesystem;

        let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A, SYNC_ROOT_B]);
        let sources = FileOperationController::selection_transfer_sources(
            &mut state,
            TransferPlacement::Flat,
        )
        .expect("a synced-folder root row can be a source");
        assert_eq!(sources.len(), 2);
        let local = state.services.file_system.clone();
        for (src, want) in sources.iter().zip([SYNC_ROOT_A, SYNC_ROOT_B]) {
            assert!(
                is_same_filesystem(src.fs.as_ref(), local.as_ref()),
                "the row's source is the local FS (not the section pseudo file system)"
            );
            assert_eq!(
                src.path,
                PathBuf::from(want),
                "the row's absolute path as is"
            );
        }
    }

    /// Rows of the `sync://` listing cannot be deleted (ordinary, permanent and conditional
    /// deletion are all refused before the confirmation, #2440).
    ///
    /// **Fails when**: `synced_root_selection` does not look at listing focus (current location
    /// `sync://`) — as a result of adding it to `is_cross_fs_listing`, deletion reaches each
    /// row's real FS (the synced-folder root itself) and goes as far as the confirmation dialog.
    #[test]
    fn deleting_from_the_synced_listing_is_refused_without_a_confirm() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        crate::tests::i18n::init_i18n();
        let refused = crate::fl!("error-synced-root-not-deletable");
        for permanent in [false, true] {
            let (mut state, _local, dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            dialogs
                .delete_confirm_results
                .lock()
                .unwrap()
                .push_back(true);
            with_modal_pump(&mut state, |s, w| {
                if permanent {
                    FileOperationController::handle_delete_paths_permanently(s, w)
                } else {
                    FileOperationController::handle_delete_paths(s, w)
                }
            });
            assert!(
                dialogs.delete_confirm_names.lock().unwrap().is_empty(),
                "must not show a confirmation dialog (permanent={permanent})"
            );
            let calls = dialogs.error_calls.lock().unwrap();
            assert_eq!(
                calls.len(),
                1,
                "exactly one refusal (permanent={permanent})"
            );
            assert_eq!(calls[0].1, refused);
        }

        // Conditional deletion is the same (no scan job is posted, and it has its own refusal
        // wording).
        let (mut state, _local, dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
        let _rx = attach_listing_job_manager(&mut state);
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_filtered(s, w, "*", "all")
        });
        let calls = dialogs.error_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1,
            crate::fl!("error-filtered-delete-unsupported-location")
        );
        assert!(dialogs.delete_confirm_names.lock().unwrap().is_empty());
    }

    /// A **move** from the `sync://` listing or from a synced node of the tree is refused at
    /// every entry point, while copying goes through (#2440).
    ///
    /// **Fails when**: any of the move gatekeepers (`transfer_paths_inner` /
    /// `handle_transfer_to_registered_folder` / `plan_move_into_new_dir`) is removed. The copy-side
    /// control catches a regression where the gatekeeper stops every transfer without looking at
    /// `is_move`.
    #[test]
    fn moving_from_the_synced_listing_is_refused() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        crate::tests::i18n::init_i18n();
        let refused = crate::fl!("error-synced-root-not-movable");
        for is_move in [true, false] {
            // Transfer (copy / move).
            let (mut state, _local, dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_transfer_paths(
                    s,
                    w,
                    is_move,
                    TransferPlacement::Flat,
                )
            });
            {
                let calls = dialogs.error_calls.lock().unwrap();
                if is_move {
                    assert_eq!(calls.len(), 1, "a move is refused");
                    assert_eq!(calls[0].1, refused);
                    assert!(state.ui.undo.pending.is_empty(), "no job is posted");
                } else {
                    assert!(
                        calls.is_empty(),
                        "a copy is not stopped by the gatekeeper: {calls:?}"
                    );
                    assert_eq!(state.ui.undo.pending.len(), 1, "a copy job is posted");
                }
            }

            // Transfer to a bookmark.
            let (mut state, _local, dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            state
                .services
                .registered_folder_manager
                .add(r"D:\dest".to_string());
            dialogs.push_registered_folder_result((
                Some(
                    crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                        r"D:\dest".to_string(),
                    ),
                ),
                false,
            ));
            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_transfer_to_registered_folder(s, w, is_move)
            });
            let calls = dialogs.error_calls.lock().unwrap();
            if is_move {
                assert_eq!(calls.len(), 1, "a move to a bookmark is refused too");
                assert_eq!(calls[0].1, refused);
                assert!(state.ui.undo.pending.is_empty(), "no job is posted");
            } else {
                assert!(
                    calls.is_empty(),
                    "a copy is not stopped by the gatekeeper: {calls:?}"
                );
                assert_eq!(state.ui.undo.pending.len(), 1, "a copy job is posted");
            }
        }

        // A synced node of the tree (the listing is empty). A node of the real hierarchy goes
        // through as a control.
        for (real, want_refused) in [(false, true), (true, false)] {
            let (mut state, dialogs) = synced_tree_state(real);
            let _rx = attach_listing_job_manager(&mut state);
            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_transfer_paths(s, w, true, TransferPlacement::Flat)
            });
            let calls = dialogs.error_calls.lock().unwrap();
            assert_eq!(
                calls.iter().any(|c| c.1 == refused),
                want_refused,
                "tree real={real}: {calls:?}"
            );
        }

        // The planning stage of "move into a new folder" (before creation) is refused too. A node
        // of the real hierarchy is the control.
        let parent = VirtualPath::Physical(PathBuf::from(r"C:\dest"));
        let (mut state, _dialogs) = synced_tree_state(false);
        assert!(
            FileOperationController::plan_move_into_new_dir(&mut state, &parent, "new").is_none(),
            "a synced node cannot be moved into a new folder"
        );
        let (mut state, _dialogs) = synced_tree_state(true);
        assert!(
            FileOperationController::plan_move_into_new_dir(&mut state, &parent, "new").is_some(),
            "control: a node of the real hierarchy can be planned (the gatekeeper does not stop all)"
        );
    }

    /// Renaming rows of the `sync://` listing is refused both in bulk and for a single row
    /// (committing an edit in place) (#2440).
    ///
    /// **Fails when**: `record_row_refusal` does not look at `sync://` (the rename reaches the
    /// synced-folder root itself).
    #[test]
    fn renaming_a_synced_row_is_refused() {
        crate::tests::i18n::init_i18n();
        let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
        assert_eq!(
            FileOperationController::rename_target(&mut state).err(),
            Some(RenameRefusal::SyncedRow)
        );
        assert_eq!(
            FileOperationController::cross_fs_listing_row_fs(
                &mut state,
                1,
                "OneDrive",
                Path::new(SYNC_ROOT_A)
            )
            .err(),
            Some(RenameRefusal::SyncedRow)
        );
        assert_eq!(
            RenameRefusal::SyncedRow.toast_message(),
            Some(crate::fl!("toast-rename-synced-root"))
        );
    }

    /// Trying to cut rows of the `sync://` listing does not put them in the cut state (#2440).
    ///
    /// **Fails when**: the cut gatekeeper of `handle_clipboard_transfer` is removed — the rows
    /// are put on the OS clipboard, `mark_cut` is reached, and the synced-folder root becomes a
    /// move at the paste destination. The gatekeeper stops before touching the OS clipboard, so
    /// in the normal case this test writes nothing to the OS clipboard.
    #[test]
    fn cutting_from_the_synced_listing_is_refused() {
        // Seed an existing cut display. If the gatekeeper works, it returns **without touching
        // anything** and the display remains; if not, `clear_cut` runs first and clears it (in
        // the test, OLE is uninitialized so the post fails and it returns there).
        let seed = [PathBuf::from(r"C:\seed\kept.txt")];

        let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
        state.ui.clipboard.mark_cut(&seed);
        FileOperationController::handle_clipboard_transfer(&mut state, HWND::default(), true);
        assert!(
            state.ui.clipboard.is_cut_active(),
            "the cut stops at the gatekeeper and does not touch the existing cut display"
        );

        // The same goes for a synced node of the tree.
        let (mut state, _dialogs) = synced_tree_state(false);
        state.ui.clipboard.mark_cut(&seed);
        FileOperationController::handle_clipboard_transfer(&mut state, HWND::default(), true);
        assert!(state.ui.clipboard.is_cut_active());
    }

    /// Rows of the `sync://` listing are absolute local paths, so they can be a `CF_HDROP` source
    /// (a target of copy and of the shell) (#2440).
    ///
    /// **Fails when**: `drag_source_local_paths` does not let `sync://` through (the current FS is
    /// the section pseudo file system, so it becomes `None` and the copy stops as "copy not
    /// supported").
    #[test]
    fn drag_source_local_paths_accepts_synced_rows() {
        let (state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A, SYNC_ROOT_B]);
        assert_eq!(
            FileOperationController::drag_source_local_paths(&state),
            Some(vec![PathBuf::from(SYNC_ROOT_A), PathBuf::from(SYNC_ROOT_B)])
        );
    }

    /// Dragging rows of the `sync://` listing starts OLE allowing only copy and link, while an
    /// ordinary local listing allows move too (#2447). **Fails when**: MOVE gets mixed into the
    /// drag of a synced-folder root, the sync check is unwired (the drop target narrows by the
    /// allowed effects, so the default move would move the synced-folder root), or MOVE drops out
    /// of an ordinary drag (OLE masks an internal move to NONE).
    #[test]
    fn drag_start_plan_restricts_synced_rows_to_copy_and_link() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};

        let (state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A, SYNC_ROOT_B]);
        assert_eq!(
            FileOperationController::drag_start_plan(&state),
            DragStartPlan::Local {
                paths: vec![PathBuf::from(SYNC_ROOT_A), PathBuf::from(SYNC_ROOT_B)],
                ok_effects: DROPEFFECT_COPY | DROPEFFECT_LINK,
            }
        );

        // Control: a row of an ordinary local listing that is not synced allows move too.
        let (state, _dialogs) = cross_fs_source_state_observing_dialogs(
            Arc::new(MockFileSystem::new(vec![])),
            VirtualPath::from_physical(PathBuf::from(r"C:\src")),
            &[r"C:\src\a"],
            None,
        );
        assert_eq!(
            FileOperationController::drag_start_plan(&state),
            DragStartPlan::Local {
                paths: vec![PathBuf::from(r"C:\src\a")],
                ok_effects: DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
            }
        );
    }

    /// A drag grabbed from a synced node of the tree (`is_synced_section_node` of #2440 / #2449)
    /// also allows only copy and link by the same check as the listing (#2447). When the active
    /// pane is non-local and cannot build `CF_HDROP`, a synced node uses the manual internal
    /// D&D, and anything else uses a virtual drag.
    ///
    /// **Fails when**: the sync check remains only on the listing side (current location
    /// `sync://`) so that everything can be carried from the tree with all effects allowed, the
    /// `Manual` branch disappears and a synced-folder root falls to a virtual drag (which breaks
    /// by taking the section pseudo file system as the source), or even a node of the real
    /// hierarchy is forbidden to move.
    #[test]
    fn drag_start_plan_restricts_synced_tree_nodes_to_copy_and_link() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        use windows::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};

        let (state, _dialogs) = synced_tree_state(false);
        assert_eq!(
            FileOperationController::drag_start_plan(&state),
            DragStartPlan::Local {
                paths: vec![PathBuf::from(SYNC_ROOT_A)],
                ok_effects: DROPEFFECT_COPY | DROPEFFECT_LINK,
            }
        );
        // Control: a node of the real hierarchy allows move too.
        let (state, _dialogs) = synced_tree_state(true);
        assert_eq!(
            FileOperationController::drag_start_plan(&state),
            DragStartPlan::Local {
                paths: vec![PathBuf::from(r"C:\dir\sub")],
                ok_effects: DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
            }
        );

        // The active pane is non-local (an FS other than the shared local FS) and cannot build
        // `CF_HDROP`.
        let non_local = |real: bool| {
            let (mut state, _dialogs) = synced_tree_state(real);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_fs_for_test(Arc::new(MockFileSystem::new(vec![])));
            FileOperationController::drag_start_plan(&state)
        };
        assert_eq!(non_local(false), DragStartPlan::Manual);
        assert_eq!(non_local(true), DragStartPlan::Virtual);
    }

    /// A drop from the `sync://` listing defaults to copy, and move is not allowed (#2440). A
    /// frozen source is the same.
    ///
    /// **Fails when**: `drop_effect_at` / `handle_internal_drop` does not look at
    /// `synced_root_selection` (`FrozenDragSource::synced_roots` when frozen) — it is the same
    /// volume, so the default becomes move and the synced-folder root is moved.
    #[test]
    fn drop_from_the_synced_listing_defaults_to_copy() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let target = DropDestination::View {
            view: HWND::default(),
            x: 0,
            y: 0,
        };

        let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
        // (ctrl, shift, expected)
        let cases = [
            (false, false, Some(DropEffectKind::Copy)),
            (true, false, Some(DropEffectKind::Copy)),
            (false, true, None),
        ];
        for (ctrl, shift, want) in cases {
            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, ctrl, shift),
                want,
                "live ctrl={ctrl} shift={shift}"
            );
        }

        // After freezing, follow the frozen values rather than reading the raw state (focus moves
        // to the tree and the selection changes).
        FileOperationController::freeze_drag_source(&mut state);
        assert!(
            state
                .ui
                .frozen_drag_source
                .as_ref()
                .is_some_and(|f| f.synced_roots),
            "being a synced-folder root is settled at freeze time"
        );
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        for (ctrl, shift, want) in cases {
            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, ctrl, shift),
                want,
                "frozen ctrl={ctrl} shift={shift}"
            );
        }

        // The posting side. A move effect is silently dropped, and the default and copy effects
        // are posted.
        for (effect, submitted) in [
            (DropEffectKind::Move, false),
            (DropEffectKind::Default, true),
            (DropEffectKind::Copy, true),
        ] {
            let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop { target, effect },
            );
            // A posted job is registered as an Undo context (`ForwardTransfer`).
            let queued: Vec<bool> = state
                .ui
                .undo
                .pending
                .values()
                .map(|ctx| match ctx {
                    JobHistoryContext::ForwardTransfer(pt) => pt.is_move,
                    _ => panic!("a non-transfer context was registered"),
                })
                .collect();
            assert_eq!(
                queued,
                if submitted { vec![false] } else { vec![] },
                "{effect:?}: only a copy is posted (a move is silently dropped)"
            );
        }
    }

    /// The return value of `handle_internal_drop` is "whether it posted / applied" (#2463). The
    /// noted mark of a manual D&D and the returned effect of a virtual drag use it, so with a
    /// fixed value the note remains even for a drop that carries nothing / a drop that is not
    /// accepted is reported as accepted.
    ///
    /// **Fails when**: the return value is always true (true for a silently dropped move and for
    /// a drop whose destination cannot be resolved) or always false (false for a posted
    /// transfer).
    #[test]
    fn handle_internal_drop_reports_whether_it_submitted() {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state,
        };

        let target = DropDestination::View {
            view: HWND::default(),
            x: 0,
            y: 0,
        };

        // A transfer that is posted (copy, default) is true; a move of a synced-folder root is
        // silently dropped, so it is false.
        for (effect, want) in [
            (DropEffectKind::Copy, true),
            (DropEffectKind::Default, true),
            (DropEffectKind::Move, false),
        ] {
            let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            assert_eq!(
                FileOperationController::handle_internal_drop(
                    &mut state,
                    HWND::default(),
                    PendingDrop { target, effect },
                ),
                want,
                "{effect:?}"
            );
        }

        // A copy routed to the confirmation (#1484) is true too. `submit_transfer` posts the
        // confirmation and returns `None`, but the transfer runs once it is approved — if it were
        // false, the drag source of a virtual drag would be told NONE while the transfer still
        // runs, and the noted mark would be canceled as well.
        {
            use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
            let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            let config_store = std::sync::Arc::new(RecordingConfigStore::new());
            config_store.0.lock().unwrap().confirmations =
                Some(crate::domain::config::ConfirmationsConfig {
                    before_copy: Some(true),
                    ..Default::default()
                });
            state.services.config_repository = Some(config_store);
            assert!(
                FileOperationController::transfer_needs_confirm(&state, false),
                "precondition: a copy is routed to the confirmation"
            );
            assert!(
                FileOperationController::handle_internal_drop(
                    &mut state,
                    HWND::default(),
                    PendingDrop {
                        target,
                        effect: DropEffectKind::Copy,
                    },
                ),
                "a transfer routed to the confirmation is accepted"
            );
        }

        // A drop whose destination cannot be resolved (no pane has a listing) is false.
        let mut state = create_test_state();
        assert!(
            !FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop {
                    target,
                    effect: DropEffectKind::Copy,
                },
            ),
            "nothing is posted if the destination cannot be resolved"
        );
    }

    /// The commit of a manual internal D&D (`ILVN_DROP`) returns whether it was accepted to the
    /// drag source's view as an LRESULT (1 / 0) (#2463). The view looks at this alone to decide
    /// whether to keep or cancel the note of the preceding mark.
    ///
    /// **Fails when**: the notification arm discards the result of `handle_drop` and returns a
    /// fixed value (with a fixed 0, the note is canceled on every accepted manual D&D; with a
    /// fixed 1, it remains even for a drop that carries nothing).
    #[test]
    fn internal_drop_notification_returns_whether_it_was_accepted() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::itemviews::item_list_view::ILVN_DROP;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockListView;
        use windows::Win32::Foundation::{LPARAM, LRESULT};
        use windows::Win32::UI::Controls::NMHDR;

        /// Swaps the drag source's (pane 1) listing for a mock that marks one synced-folder root
        /// row and holds `pending`, then sends `ILVN_DROP` from that listing.
        fn send_drop(state: &mut WindowState, pending: Option<PendingDrop>) -> Option<LRESULT> {
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                "pin0".to_string(),
                PathBuf::from(SYNC_ROOT_A),
                FileType::Directory,
                0,
                None,
                0,
            ));
            lv.checked_indices.lock().unwrap().push(0);
            *lv.item_count.lock().unwrap() = 1;
            *lv.pending_drop.lock().unwrap() = pending;
            state.ui.pane_manager.panes[1].active_tab_mut().list_view = Some(Box::new(lv));
            let nmhdr = NMHDR {
                hwndFrom: HWND::default(),
                idFrom: crate::presentation::constants::id::LIST_VIEW_2 as usize,
                code: ILVN_DROP,
            };
            let lparam = LPARAM(&nmhdr as *const NMHDR as isize);
            unsafe {
                crate::presentation::windows::listview_notify_handler::handle(
                    state,
                    HWND::default(),
                    lparam,
                    &nmhdr,
                    ILVN_DROP,
                )
            }
        }

        let target = DropDestination::View {
            view: HWND::default(),
            x: 0,
            y: 0,
        };
        for (effect, want) in [(DropEffectKind::Copy, 1), (DropEffectKind::Move, 0)] {
            let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
            let _rx = attach_listing_job_manager(&mut state);
            assert_eq!(
                send_drop(&mut state, Some(PendingDrop { target, effect })),
                Some(LRESULT(want)),
                "{effect:?}"
            );
        }

        // A notification without commit information posts nothing.
        let (mut state, _local, _dialogs) = synced_listing_state(&[SYNC_ROOT_A]);
        assert_eq!(send_drop(&mut state, None), Some(LRESULT(0)));
    }

    /// Committing a rename pushes "the name after the rename" onto the target pane's tab
    /// (#1049). It is the only clue for making the cursor follow that row on the re-enumeration
    /// after completion, and it is known only at posting time (the listing at completion still
    /// shows the old name).
    ///
    /// Nothing is pushed for an unchanged or whitespace-only rename (no job is posted in the
    /// first place, so leaving it would let a later unrelated re-enumeration consume it).
    #[test]
    fn inline_rename_commit_records_new_name_for_cursor_follow() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockListView;
        use windows::Win32::Foundation::HWND;

        // (committed name, pushed value, description)
        let cases: &[(&str, Option<&str>, &str)] = &[
            ("renamed.txt", Some("renamed.txt"), "carry the new name"),
            (
                "  spaced.txt  ",
                Some("spaced.txt"),
                "carry the name with surrounding spaces trimmed (matches the name actually created)",
            ),
            ("old.txt", None, "nothing is pushed when unchanged"),
            ("   ", None, "nothing is pushed when whitespace only"),
        ];

        for (typed, expected, why) in cases {
            let mut state = create_test_state();
            let lv = MockListView::new();
            lv.model_items.lock().unwrap().push(FileItem::new(
                "old.txt".to_string(),
                PathBuf::from("C:\\old.txt"),
                FileType::File,
                0,
                None,
                0,
            ));
            *lv.item_count.lock().unwrap() = 1;
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

            FileOperationController::commit_inline_rename(
                &mut state,
                HWND::default(),
                0,
                0,
                typed.to_string(),
            );

            assert_eq!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .select_after_op
                    .as_deref(),
                *expected,
                "{why}"
            );
        }
    }

    /// When the row cannot be obtained (model unset, out of range), it falls back to the
    /// existing dialog route (#899).
    #[test]
    fn inline_rename_falls_back_when_row_is_unavailable() {
        use crate::tests::mocks::MockListView;
        let lv = MockListView::new();
        assert_eq!(
            FileOperationController::start_inline_rename_at(&lv, 0, false),
            InlineRenameStart::Started,
            "if the view answers that it can start even without a row, follow it"
        );
    }

    /// Builds a `TransferUndoInfo` (for the completion-report tests of #873). `items` holds only
    /// as many entries as there are top-level items whose destination was actually created.
    fn transfer_undo(
        moved: usize,
        move_source_retained: bool,
    ) -> crate::application::job_manager::TransferUndoInfo {
        crate::application::job_manager::TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: (0..moved)
                .map(|i| {
                    (
                        PathBuf::from(format!("C:\\src\\{i}.txt")),
                        PathBuf::from(format!("C:\\dst\\{i}.txt")),
                    )
                })
                .collect(),
            // It becomes false on a partial skip, but the judgment is made by the count alone
            // (it also becomes false on an overwrite, so making clean a condition would make
            // reporting impossible for an ordinary overwriting paste).
            clean: moved > 0,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained,
            // A transfer is not an operation that "loses something in a way that cannot be
            // undone" (#1757).
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    #[test]
    fn paste_move_completed_when_every_top_level_item_moved() {
        assert!(paste_move_completed(3, Some(&transfer_undo(3, false))));
    }

    #[test]
    fn paste_move_not_completed_on_partial_skip() {
        // A conflict skip or a partial copy of a directory stays in the job result Ok yet does
        // not appear in items. A completion must not be reported when an item was left unmoved
        // (#873 review P1, raised again).
        assert!(!paste_move_completed(3, Some(&transfer_undo(2, false))));
        assert!(!paste_move_completed(1, Some(&transfer_undo(0, false))));
    }

    #[test]
    fn paste_move_not_completed_when_source_retained() {
        // An intermediate state where deleting the source failed means the move is not complete
        // (#544 Phase 2).
        assert!(!paste_move_completed(2, Some(&transfer_undo(2, true))));
    }

    #[test]
    fn paste_move_not_completed_without_transfer_info() {
        // No completion is reported when the results are unknown (a miss only leaves the cut
        // display in place).
        assert!(!paste_move_completed(1, None));
    }

    #[test]
    fn common_parent_single_when_all_share_parent() {
        let paths = vec![PathBuf::from("C:\\a\\x.txt"), PathBuf::from("C:\\a\\y.txt")];
        assert_eq!(common_parent(&paths), Some(PathBuf::from("C:\\a")));
    }

    #[test]
    fn common_parent_none_when_parents_differ() {
        // Multiple parents (the non-reversible case of an external move, #588).
        let paths = vec![PathBuf::from("C:\\a\\x.txt"), PathBuf::from("C:\\b\\y.txt")];
        assert_eq!(common_parent(&paths), None);
    }

    #[test]
    fn common_parent_none_when_empty() {
        assert_eq!(common_parent(&[]), None);
    }

    #[test]
    fn volume_of_extracts_drive() {
        assert_eq!(
            volume_of(std::path::Path::new("C:\\foo\\bar")),
            Some("C:".to_string())
        );
        assert_eq!(
            volume_of(std::path::Path::new("D:\\baz")),
            Some("D:".to_string())
        );
        // A relative path or anything that is not UNC has an unknown volume.
        assert_eq!(volume_of(std::path::Path::new("foo\\bar")), None);
    }

    /// The source list passed to `default_is_move` (for readability of the tests).
    fn vols(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    fn is_move_default(same_fs: bool, srcs: &[PathBuf], dst: &str) -> bool {
        default_is_move(
            same_fs,
            srcs.iter().map(|p| p.as_path()),
            std::path::Path::new(dst),
        )
    }

    #[test]
    fn default_is_move_same_volume_moves() {
        // Same FS, same drive -> move.
        assert!(is_move_default(true, &vols(&["C:\\a\\file.txt"]), "C:\\b"));
    }

    #[test]
    fn default_is_move_other_volume_copies() {
        // Same FS but a different drive -> copy.
        assert!(!is_move_default(true, &vols(&["C:\\a\\file.txt"]), "D:\\b"));
        // Case is ignored.
        assert!(is_move_default(true, &vols(&["c:\\a\\file.txt"]), "C:\\b"));
    }

    #[test]
    fn default_is_move_cross_fs_copies() {
        // A different FS is always a copy.
        assert!(!is_move_default(
            false,
            &vols(&["C:\\a\\file.txt"]),
            "C:\\b"
        ));
    }

    #[test]
    fn default_is_move_unknown_volume_moves_on_same_fs() {
        // An unknown volume (non-local, etc.) is a move if it is the same FS.
        assert!(is_move_default(true, &vols(&[]), "gdrive://xyz"));
        assert!(is_move_default(
            true,
            &vols(&["gdrive://abc"]),
            "gdrive://xyz"
        ));
    }

    /// The default effect is decided by the volumes of **all the sources** (#1644 review P2).
    ///
    /// In a cross-FS aggregated listing (`pinned://`), pins of `C:\…` and `D:\…` can be selected
    /// together, and both are on the shared local FS, so `same_fs` is true. When the decision was
    /// made by the first item alone, with the destination `C:\dest` **the result changed with the
    /// order** — if C: came first, the whole batch was a move, i.e. **the sources of the D:
    /// items were deleted too**. If even one item is on a different volume, it falls to copy.
    ///
    /// The point is to look at the pair with the order swapped; with only one of them, an
    /// implementation that looks at the first item would also stay green.
    #[test]
    fn default_is_move_needs_every_source_on_the_dest_volume() {
        let dest = "C:\\dest";
        for order in [
            vols(&["C:\\a\\one.txt", "D:\\b\\two.txt"]),
            vols(&["D:\\b\\two.txt", "C:\\a\\one.txt"]),
        ] {
            assert!(
                !is_move_default(true, &order, dest),
                "copy if even one item is on a different volume: {order:?}"
            );
        }
        // If all items are on the same volume as the destination, move as before.
        assert!(is_move_default(
            true,
            &vols(&["C:\\a\\one.txt", "C:\\b\\two.txt"]),
            dest
        ));
    }

    // ─── Direct drop onto a tab (#1730) ─────────────────────────────────────

    /// Sets up pane 0 with "an active tab with `C:\src\a.txt` selected" and adds one background
    /// tab. The return value is the index of the background tab.
    fn state_with_background_tab(
        background: &str,
        background_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) -> (WindowState, usize) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::{MockFileSystem, MockListView};
        use std::sync::Arc;

        let mut state = create_test_state_with_fs(Arc::new(MockFileSystem::new(vec![])));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        let lv = MockListView::new();
        lv.set_model(Box::new(
            crate::application::item_model::FileItemModel::new(vec![FileItem::new(
                "a.txt".to_string(),
                PathBuf::from(r"C:\src\a.txt"),
                FileType::File,
                0,
                None,
                0,
            )]),
        ));
        lv.checked_indices.lock().unwrap().push(0);

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\src")));
        pane.active_tab_mut().list_view = Some(Box::new(lv));

        let index = pane.add_tab(VirtualPath::from_string(background));
        let nav = &mut pane.tabs[index].navigator;
        nav.set_current_path_for_test(VirtualPath::from_string(background));
        nav.set_current_fs_for_test(background_fs);
        (state, index)
    }

    /// The version of [`state_with_background_tab`] in which the background tab has **the same FS
    /// instance as the active tab** open (the same-FS control).
    fn state_with_background_tab_on_same_fs(background: &str) -> (WindowState, usize) {
        use crate::tests::mocks::MockFileSystem;
        let (mut state, index) =
            state_with_background_tab(background, std::sync::Arc::new(MockFileSystem::new(vec![])));
        let active_fs = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_fs();
        state.ui.pane_manager.panes[0].tabs[index]
            .navigator
            .set_current_fs_for_test(active_fs);
        (state, index)
    }

    fn tab_target(tab_index: usize) -> DropDestination {
        DropDestination::Tab {
            pane_index: 0,
            tab_index,
        }
    }

    /// The destination is **the location that tab has open** (#1730).
    ///
    /// Because the results split between the active tab (`C:\src`, the same as the selection's
    /// parent) and the background tab (`C:\dst`), which tab was read is uniquely determined — if
    /// the active tab were read it would be `Redundant` and not allowed, and if the background
    /// tab were read the move would be possible.
    #[test]
    fn tab_drop_target_is_the_location_of_that_tab() {
        let (mut state, background) = state_with_background_tab_on_same_fs(r"C:\dst");

        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                tab_target(background),
                false,
                false
            ),
            Some(DropEffectKind::Move),
            "can move to `C:\\dst`, which the background tab has open"
        );
        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, tab_target(0), false, false),
            None,
            "the active tab is the selection's parent, so Redundant = not allowed (per-tab destination)"
        );
    }

    /// The FS used is also **that tab's** (#1730). If only the background tab has a different
    /// FS, the default is the cross-FS one (copy), not the same-FS one (move). If
    /// `Pane::get_current_fs` (i.e. the active tab's FS) were substituted, it would be judged to
    /// be the same FS and this would turn into `Move`.
    #[test]
    fn tab_drop_target_uses_the_filesystem_of_that_tab() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let other: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, background) = state_with_background_tab(r"C:\dst", other);

        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                tab_target(background),
                false,
                false
            ),
            Some(DropEffectKind::Copy),
            "a cross-FS copy if the background tab's FS is a different instance"
        );
    }

    /// A search results tab cannot be a destination (#1730).
    ///
    /// **`SearchFileSystem` delegates `as_writable()` to the base FS**, so `evaluate_drop`
    /// answers "writable". The destination path is `search://…`, which has no real entity, so
    /// unless it is rejected here, a transfer is posted to a place that does not exist (the same
    /// reason that a drop on the blank area of a listing is rejected). A writable FS (local) is
    /// set up, pinning down that it is **not stopped by the gatekeeper**.
    #[test]
    fn search_result_tabs_are_not_drop_targets() {
        let (mut state, background) =
            state_with_background_tab("search://file:///C:/dst?q=report", {
                use crate::tests::mocks::MockFileSystem;
                std::sync::Arc::new(MockFileSystem::new(vec![]))
            });
        assert!(
            state.ui.pane_manager.panes[0].tabs[background]
                .navigator
                .get_current_fs()
                .as_writable()
                .is_some(),
            "precondition: the FS set up is writable (builds a case the gatekeeper alone cannot reject)"
        );

        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                tab_target(background),
                false,
                false
            ),
            None,
            "cannot drop onto a search results tab"
        );
    }

    /// Synthetic listings of pseudo roots (`drives://` etc.) and read-only destinations are
    /// **left to the existing gatekeeper** (#1730). These FSs have no `as_writable()`, so
    /// `evaluate_drop` returns `DestReadOnly` — i.e. no check needs to be added on the tab side;
    /// this premise itself is pinned down.
    #[test]
    fn pseudo_root_tabs_are_rejected_by_the_existing_gate() {
        use crate::infrastructure::section_root_filesystem::SectionRootFileSystem;
        use std::sync::Arc;

        let drives: Arc<dyn crate::domain::FileSystem> = Arc::new(SectionRootFileSystem::new(
            "drives://",
            || "Drives".to_string(),
            Box::new(Vec::new),
        ));
        assert!(
            drives.as_writable().is_none(),
            "precondition: a pseudo root's FS is not writable (this is why no extra gatekeeper)"
        );

        let (mut state, background) = state_with_background_tab("drives://", drives);
        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                tab_target(background),
                false,
                false
            ),
            None,
            "cannot drop onto a pseudo root tab"
        );
    }

    /// A tab that does not exist (a mismatch between the strip and the pane) is not a
    /// destination. `panes[i].tabs[j]` is looked up by index, so unless this is received as an
    /// `Option`, a drop right after a tab is closed panics.
    #[test]
    fn out_of_range_tab_is_not_a_drop_target() {
        use crate::tests::mocks::MockFileSystem;
        let (mut state, background) = state_with_background_tab(r"C:\dst", {
            std::sync::Arc::new(MockFileSystem::new(vec![]))
        });

        for target in [
            DropDestination::Tab {
                pane_index: 0,
                tab_index: background + 1,
            },
            DropDestination::Tab {
                pane_index: 99,
                tab_index: 0,
            },
        ] {
            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, false, false),
                None,
            );
        }
    }

    // ===== Drop onto a button of the folder bar (#1431) =====

    /// A drop whose destination is the bookmark `index` resolves to a transfer to that folder
    /// (the allowed/not-allowed cursor appears). The row that registers the selection's parent
    /// (`C:\src`) itself is redundant and not allowed, so which row was read is uniquely
    /// determined.
    #[test]
    fn registered_folder_drop_resolves_to_transfer() {
        let (mut state, _) = state_with_background_tab_on_same_fs(r"C:\other");
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"C:\src".to_string());
        manager.add(r"C:\dst".to_string());
        let generation = manager.generation();

        let to = |index| DropDestination::RegisteredFolder { index, generation };
        assert!(
            FileOperationController::drop_effect_at(&mut state, to(1), false, false).is_some(),
            "can drop onto the bookmark `C:\\dst`"
        );
        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, to(0), false, false),
            None,
            "the selection's parent itself (`C:\\src`) is Redundant = not allowed (per-row destination)"
        );
    }

    /// A row for which the list changed during the drag (a generation mismatch) or that is out
    /// of range is not a destination. Without looking at the generation, the same index shifted
    /// by a deletion would be posted while pointing at **a different folder**.
    #[test]
    fn stale_registered_folder_drop_is_rejected() {
        let (mut state, _) = state_with_background_tab_on_same_fs(r"C:\other");
        let manager = state.services.registered_folder_manager.clone();
        manager.add(r"C:\dst".to_string());
        manager.add(r"C:\dst2".to_string());
        let generation = manager.generation();
        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                DropDestination::RegisteredFolder {
                    index: 9,
                    generation
                },
                false,
                false
            ),
            None,
            "out of range"
        );

        manager.remove(r"C:\dst");
        assert_eq!(
            FileOperationController::drop_effect_at(
                &mut state,
                DropDestination::RegisteredFolder {
                    index: 0,
                    generation
                },
                false,
                false
            ),
            None,
            "do not drop onto index 0 after the generation changed (now `C:\\dst2`)"
        );
    }

    // ===== Tags following a move or rename (#1319) =====

    /// Builds a `WindowState` in which one tag is defined and attached to `key`.
    fn state_with_tagged(
        key: &str,
        existing: Vec<&str>,
    ) -> (
        WindowState,
        std::sync::Arc<crate::application::tag_manager::TagManager>,
        crate::domain::tag::TagId,
    ) {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockFileSystem;

        let mut state =
            create_test_state_with_fs(std::sync::Arc::new(MockFileSystem::new(existing)));
        let store = std::sync::Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        store.assign(key, &tag);
        state.ui.tags = TagState::new(store.clone());
        (state, store, tag)
    }

    fn transfer_outcome(
        src: &str,
        dest: &str,
    ) -> crate::application::job_manager::TransferUndoInfo {
        crate::application::job_manager::TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(PathBuf::from(src), PathBuf::from(dest))],
            clean: true,
            overwrote: false,
            overwritten: Vec::new(),
            move_source_retained: false,
            changed_any: false,
            deleted_paths: Vec::new(),
            deleted_src_fs: Vec::new(),
            acl_snapshots: Vec::new(),
            descended_placements: std::collections::HashMap::new(),
            descendant_items: Default::default(),
            retained_sources: Default::default(),
            item_src_fs: Vec::new(),
        }
    }

    /// Over one round of posting -> completion -> `Z`, the tag follows the entity and comes
    /// back.
    ///
    /// The point is to **go through both the posting side and the completion side**. If only the
    /// pure logic (`TagFollowPlan`) were verified, it would stay green even if the plan were
    /// never registered or never applied at completion.
    #[test]
    fn a_move_carries_its_tag_and_undo_brings_it_back() {
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let src_key = VirtualPath::from_string(r"C:\src\a.txt").to_canonical_url();
        let dest_key = VirtualPath::from_string(r"D:\dst\a.txt").to_canonical_url();
        // `Z` posts only after confirming that the target of the reverse operation exists (#561).
        let (mut state, store, tag) = state_with_tagged(&src_key, vec![r"D:\dst\a.txt"]);
        let _rx = attach_listing_job_manager(&mut state);
        let src_fs = state.services.file_system.clone();
        // The destination is a different instance, i.e. a cross-FS move. The condition for a
        // same-FS move to be reversible is the Recycle Bin capability (`build_transfer_record`),
        // which the mock does not have.
        let dest_fs: std::sync::Arc<dyn crate::domain::FileSystem> =
            std::sync::Arc::new(crate::tests::mocks::MockFileSystem::new(vec![
                r"D:\dst\a.txt",
            ]));

        let sources = TransferSource::all_from(
            vec![PathBuf::from(r"C:\src\a.txt")],
            vec!["a.txt".to_string()],
            &src_fs,
        );
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            src_fs.clone(),
            crate::application::tag_follow::source_keys(
                Some(&VirtualPath::from_string(r"C:\src")),
                [(Path::new(r"C:\src\a.txt"), "a.txt")],
            ),
        );
        let job = FileOperationController::submit_transfer(
            &mut state,
            true,
            sources,
            VirtualPath::from_string(r"D:\dst"),
            dest_fs,
            HWND(std::ptr::null_mut()),
            Some(PathBuf::from(r"C:\src")),
            tag_keys,
            PasteFollowUp::default(),
        )
        .expect("a job id should be assigned");

        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::MOVE_ITEMS,
            true,
            Some(crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                // The source FS (#2073). It does not match unless it is the same FS that built
                // the `tag_keys` table.
                item_src_fs: vec![crate::application::job_manager::SourceFs(src_fs.clone())],
                ..transfer_outcome(r"C:\src\a.txt", r"D:\dst\a.txt")
            }),
        );
        assert!(store.tags_for(&src_key).is_empty(), "it leaves the source");
        assert_eq!(
            store.tags_for(&dest_key).len(),
            1,
            "it attaches to the destination"
        );

        // `Z`. When the reverse-operation job completes, the recorded results apply in the
        // opposite direction.
        UndoController::perform_undo(&mut state, HWND(std::ptr::null_mut()));
        let undo_job = *state
            .ui
            .undo
            .pending
            .keys()
            .next()
            .expect("the reverse-operation job should be posted");
        UndoController::handle_completion(
            &mut state,
            undo_job,
            crate::application::job_manager::file_op::MOVE_ITEMS,
            true,
            None,
        );
        assert_eq!(
            store.tags_for(&src_key).first().map(|t| &t.id),
            Some(&tag),
            "Undo returns it to the source"
        );
        assert!(store.tags_for(&dest_key).is_empty());
    }

    /// When the Undo of a copy could send only some of the destinations to the Recycle Bin, the
    /// copied tags disappear **only for the destinations that could be sent**, and the tags of
    /// the remaining destinations stay (#2495). The rest remains in Undo and can be undone with
    /// the next `Z`.
    ///
    /// This goes through starting from the per-item breakdown that the forward tag following
    /// returns. A unit test that passes the breakdown by hand cannot see a regression where the
    /// forward breakdown is not put in the record (which leans toward all the tags remaining).
    #[test]
    fn a_partially_trashed_copy_undo_forgets_only_the_copied_tags_it_trashed() {
        use crate::application::job_manager::{SourceFs, TransferUndoInfo, file_op};
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_with_fs,
        };
        use crate::tests::mocks::MockFileSystem;

        let key = |p: &str| VirtualPath::from_string(p).to_canonical_url();
        let (src_a, src_b) = (r"C:\src\a.txt", r"C:\src\b.txt");
        let (dst_a, dst_b) = (r"C:\dst\a.txt", r"C:\dst\b.txt");
        // The Undo of a copy needs a same FS with the Recycle Bin capability
        // (`build_transfer_record`). Make the destinations exist so that the pre-post check of
        // `Z` (#561) passes.
        let mut state = create_test_state_with_fs(std::sync::Arc::new(
            MockFileSystem::new(vec![src_a, src_b, dst_a, dst_b]).shell_actionable(),
        ));
        let store = std::sync::Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        store.assign(&key(src_a), &tag);
        store.assign(&key(src_b), &tag);
        state.ui.tags = TagState::new(store.clone());
        let _rx = attach_listing_job_manager(&mut state);
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let sources = TransferSource::all_from(
            vec![PathBuf::from(src_a), PathBuf::from(src_b)],
            vec!["a.txt".to_string(), "b.txt".to_string()],
            &fs,
        );
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            fs.clone(),
            crate::application::tag_follow::source_keys(
                Some(&VirtualPath::from_string(r"C:\src")),
                [(Path::new(src_a), "a.txt"), (Path::new(src_b), "b.txt")],
            ),
        );
        let job = FileOperationController::submit_transfer(
            &mut state,
            false,
            sources,
            VirtualPath::from_string(r"C:\dst"),
            fs.clone(),
            window,
            Some(PathBuf::from(r"C:\src")),
            tag_keys,
            PasteFollowUp::default(),
        )
        .expect("a job id should be assigned");
        let pair = |from: &str, to: &str| (PathBuf::from(from), PathBuf::from(to));
        UndoController::handle_completion(
            &mut state,
            job,
            file_op::COPY_ITEMS,
            true,
            Some(TransferUndoInfo {
                items: vec![pair(src_a, dst_a), pair(src_b, dst_b)],
                item_src_fs: vec![SourceFs(fs.clone()), SourceFs(fs.clone())],
                ..transfer_outcome("", "")
            }),
        );
        let has_tag = |p: &str| !store.tags_for(&key(p)).is_empty();
        assert!(
            has_tag(dst_a) && has_tag(dst_b),
            "it is copied to the destinations"
        );

        let only_pending_job = |state: &WindowState| {
            assert_eq!(state.ui.undo.pending.len(), 1);
            *state.ui.undo.pending.keys().next().unwrap()
        };
        let trashed = |paths: &[&str]| TransferUndoInfo {
            items: Vec::new(),
            deleted_paths: paths.iter().map(PathBuf::from).collect(),
            ..transfer_outcome("", "")
        };

        // `Z`: only a can be sent to the Recycle Bin, and b stays because it is in use.
        UndoController::perform_undo(&mut state, window);
        let undo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            undo,
            file_op::DELETE_ITEMS,
            false,
            Some(trashed(&[dst_a])),
        );
        assert!(
            !has_tag(dst_a),
            "the mapping of the destination that was sent disappears"
        );
        assert!(
            has_tag(dst_b),
            "the mapping of the remaining destination stays"
        );
        assert!(
            has_tag(src_a) && has_tag(src_b),
            "the source tags are not touched"
        );
        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "the remainder stays in Undo"
        );
        assert_eq!(
            state.ui.undo.redo_stack.len(),
            1,
            "the part that was sent goes to Redo"
        );

        // The next `Z` targets only the remaining b (the whole record is not discarded because of
        // the already-sent a) and removes the mapping.
        UndoController::perform_undo(&mut state, window);
        let undo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            undo,
            file_op::DELETE_ITEMS,
            true,
            Some(trashed(&[dst_b])),
        );
        assert!(!has_tag(dst_b));
        assert!(state.ui.undo.undo_stack.is_empty());
        assert_eq!(state.ui.undo.redo_stack.len(), 2);
    }

    /// If the Redo of a copy re-creates only some of the items and then fails, tags are copied
    /// again only to the destinations that could be re-created, and that part goes onto Undo
    /// (#2513). The rest stays in Redo. If the whole thing were put back in Redo, the destinations
    /// that were re-created would be in no record and could not be undone with `Z`.
    ///
    /// This goes through starting from the per-item breakdown that the forward tag following
    /// returns (the same reason as the end-to-end test of #2495).
    #[test]
    fn a_partially_redone_copy_reapplies_only_the_copied_tags_it_redid() {
        use crate::application::job_manager::{SourceFs, TransferUndoInfo, file_op};
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_with_fs,
        };
        use crate::tests::mocks::MockFileSystem;

        let key = |p: &str| VirtualPath::from_string(p).to_canonical_url();
        let (src_a, src_b) = (r"C:\src\a.txt", r"C:\src\b.txt");
        let (dst_a, dst_b) = (r"C:\dst\a.txt", r"C:\dst\b.txt");
        // The pre-post check (#561) looks only at existence, so make the sources and destinations
        // exist.
        let mut state = create_test_state_with_fs(std::sync::Arc::new(
            MockFileSystem::new(vec![src_a, src_b, dst_a, dst_b]).shell_actionable(),
        ));
        let store = std::sync::Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        store.assign(&key(src_a), &tag);
        store.assign(&key(src_b), &tag);
        state.ui.tags = TagState::new(store.clone());
        let _rx = attach_listing_job_manager(&mut state);
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let sources = TransferSource::all_from(
            vec![PathBuf::from(src_a), PathBuf::from(src_b)],
            vec!["a.txt".to_string(), "b.txt".to_string()],
            &fs,
        );
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            fs.clone(),
            crate::application::tag_follow::source_keys(
                Some(&VirtualPath::from_string(r"C:\src")),
                [(Path::new(src_a), "a.txt"), (Path::new(src_b), "b.txt")],
            ),
        );
        let job = FileOperationController::submit_transfer(
            &mut state,
            false,
            sources,
            VirtualPath::from_string(r"C:\dst"),
            fs.clone(),
            window,
            Some(PathBuf::from(r"C:\src")),
            tag_keys,
            PasteFollowUp::default(),
        )
        .expect("a job id should be assigned");
        let pair = |from: &str, to: &str| (PathBuf::from(from), PathBuf::from(to));
        let copied = |pairs: Vec<(PathBuf, PathBuf)>| TransferUndoInfo {
            item_src_fs: pairs.iter().map(|_| SourceFs(fs.clone())).collect(),
            items: pairs,
            ..transfer_outcome("", "")
        };
        UndoController::handle_completion(
            &mut state,
            job,
            file_op::COPY_ITEMS,
            true,
            Some(copied(vec![pair(src_a, dst_a), pair(src_b, dst_b)])),
        );
        let has_tag = |p: &str| !store.tags_for(&key(p)).is_empty();
        assert!(
            has_tag(dst_a) && has_tag(dst_b),
            "it is copied to the destinations"
        );

        let only_pending_job = |state: &WindowState| {
            assert_eq!(state.ui.undo.pending.len(), 1);
            *state.ui.undo.pending.keys().next().unwrap()
        };

        // `Z`: send both destinations to the Recycle Bin.
        UndoController::perform_undo(&mut state, window);
        let undo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            undo,
            file_op::DELETE_ITEMS,
            true,
            Some(TransferUndoInfo {
                items: Vec::new(),
                deleted_paths: vec![PathBuf::from(dst_a), PathBuf::from(dst_b)],
                ..transfer_outcome("", "")
            }),
        );
        assert!(!has_tag(dst_a) && !has_tag(dst_b), "the mappings disappear");
        assert_eq!(state.ui.undo.redo_stack.len(), 1);

        // `Y`: only a can be re-created, and b fails.
        UndoController::perform_redo(&mut state, window);
        let redo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            redo,
            file_op::COPY_ITEMS,
            false,
            Some(copied(vec![pair(src_a, dst_a)])),
        );
        assert!(
            has_tag(dst_a),
            "it is copied to the destination that could be re-created"
        );
        assert!(
            !has_tag(dst_b),
            "it is not copied to the destination that could not be created"
        );
        assert_eq!(
            state.ui.undo.undo_stack.len(),
            1,
            "the re-created part goes to Undo"
        );
        assert_eq!(state.ui.undo.redo_stack.len(), 1, "the rest stays in Redo");

        // The next `Z` undoes only the re-created a (it would not reach it if the record stayed
        // in Redo).
        UndoController::perform_undo(&mut state, window);
        let undo = only_pending_job(&state);
        UndoController::handle_completion(
            &mut state,
            undo,
            file_op::DELETE_ITEMS,
            true,
            Some(TransferUndoInfo {
                items: Vec::new(),
                deleted_paths: vec![PathBuf::from(dst_a)],
                ..transfer_outcome("", "")
            }),
        );
        assert!(!has_tag(dst_a));
        assert!(state.ui.undo.undo_stack.is_empty());
        assert_eq!(state.ui.undo.redo_stack.len(), 2);
    }

    /// The following of a transfer is settled by the **results**. Even an item that was posted
    /// is not touched if it does not appear in the results.
    #[test]
    fn a_move_that_reports_no_outcome_leaves_the_tag_alone() {
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        let src_key = VirtualPath::from_string(r"C:\src\a.txt").to_canonical_url();
        let (mut state, store, _) = state_with_tagged(&src_key, vec![]);
        let _rx = attach_listing_job_manager(&mut state);
        let fs = state.services.file_system.clone();

        let sources = TransferSource::all_from(
            vec![PathBuf::from(r"C:\src\a.txt")],
            vec!["a.txt".to_string()],
            &fs,
        );
        let tag_keys = crate::application::tag_follow::TagSourceKeys::single_fs(
            fs.clone(),
            crate::application::tag_follow::source_keys(
                Some(&VirtualPath::from_string(r"C:\src")),
                [(Path::new(r"C:\src\a.txt"), "a.txt")],
            ),
        );
        let job = FileOperationController::submit_transfer(
            &mut state,
            true,
            sources,
            VirtualPath::from_string(r"D:\dst"),
            fs,
            HWND(std::ptr::null_mut()),
            Some(PathBuf::from(r"C:\src")),
            tag_keys,
            PasteFollowUp::default(),
        )
        .expect("a job id should be assigned");

        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::MOVE_ITEMS,
            false,
            None,
        );
        assert_eq!(
            store.tags_for(&src_key).len(),
            1,
            "the source tag is left as is"
        );
        assert!(
            store
                .tags_for(&VirtualPath::from_string(r"D:\dst\a.txt").to_canonical_url())
                .is_empty(),
            "do not move the tag to a destination that was not created"
        );
    }

    /// Sending to the Recycle Bin does not drop the assignment (the tag should still be there
    /// after a restore). Permanent deletion drops it.
    #[test]
    fn only_the_permanent_delete_forgets_the_tag() {
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;

        for permanent in [false, true] {
            let key = VirtualPath::from_string(r"C:\a.txt").to_canonical_url();
            let (mut state, store, _) = state_with_tagged(&key, vec![]);
            let _rx = attach_listing_job_manager(&mut state);
            let fs = state.services.file_system.clone();

            FileOperationController::submit_delete(
                &mut state,
                TransferSource::all_from(
                    vec![PathBuf::from(r"C:\a.txt")],
                    vec!["a.txt".to_string()],
                    &fs,
                ),
                crate::application::tag_follow::TagSourceKeys::single_fs(
                    fs.clone(),
                    crate::application::tag_follow::source_keys(
                        Some(&VirtualPath::from_string(r"C:\")),
                        [(Path::new(r"C:\a.txt"), "a.txt")],
                    ),
                ),
                HWND(std::ptr::null_mut()),
                permanent,
                true,
            );
            let job = *state
                .ui
                .undo
                .tag_follow
                .keys()
                .next()
                .or_else(|| state.ui.undo.pending.keys().next())
                .expect("a job id should be assigned");
            UndoController::handle_completion(
                &mut state,
                job,
                crate::application::job_manager::file_op::DELETE_ITEMS,
                true,
                None,
            );

            assert_eq!(
                store.tags_for(&key).is_empty(),
                permanent,
                "permanent={permanent}"
            );
        }
    }

    // ===== The source key is built from the location before it is lowered to the boundary form
    // (#2069) =====

    /// Puts the tag store into the "in use" state. It adds, after the fact, the same steps as
    /// [`state_with_tagged`] (`TagManager::new()` → `create` → `assign` → `TagState::new`) to a
    /// `state` that was already built in a different setup.
    ///
    /// `transfer_tag_keys` / `selection_transfer_sources_with_tag_keys` are contracted to return
    /// an empty table without paying the derivation cost when the store is empty, so one
    /// assignment is made regardless of the key's value.
    fn stand_up_tag_store(
        state: &mut WindowState,
        assigned_key: &str,
    ) -> std::sync::Arc<crate::application::tag_manager::TagManager> {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;

        let store = std::sync::Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        store.assign(assigned_key, &tag);
        state.ui.tags = TagState::new(store.clone());
        store
    }

    /// The source key of a transfer / deletion (the second element of
    /// `selection_transfer_sources_with_tag_keys`) is built from **the location before it is
    /// lowered to the FS boundary form** (#2069).
    ///
    /// The old implementation that looked up `identity_key_of` from the boundary path (`abc123`)
    /// collapses to the key `file:///abc123`, which nobody points at, for both a Google Drive
    /// node of the tree and a row of the cross-FS aggregated listing — on an ordinary local
    /// listing the boundary form = the canonical form, so this discrepancy cannot be detected
    /// (the same structure as PR#2068 review P2 /
    /// `tree_controller.rs::drop_keys_come_from_the_location_not_the_boundary_path`).
    #[test]
    fn transfer_keys_come_from_the_location_not_the_boundary_path() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::gd_path;
        use crate::tests::mocks::{MockFileSystem, MockTreeView};
        use std::sync::Arc;

        let expected_key = VirtualPath::from_string("gdrive://abc123").to_canonical_url();
        assert!(
            !expected_key.starts_with("file://"),
            "precondition: the old implementation looking up identity_key_of from abc123 gets file:///abc123"
        );

        // (description, how the state is built)
        type Build = fn() -> WindowState;
        let cases: &[(&str, Build)] = &[
            ("Google Drive node of the tree", || {
                let local = Arc::new(MockFileSystem::new(vec![]));
                let mut state = cross_fs_source_state_with(
                    local,
                    VirtualPath::from_string("tag://t1"),
                    &[],
                    None,
                );
                let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
                state.services.cloud_fs.set_google_drive(Some(gd));
                stand_up_tag_store(&mut state, "unused");

                let tv = MockTreeView::new(vec![FileItem::new(
                    "node".to_string(),
                    PathBuf::from("abc123"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )]);
                TreeViewOperation::select_node(&tv, 0);
                state.ui.tree_view_state.view = Some(Box::new(tv));
                state.ui.tree_view_state.item_map.insert(
                    0,
                    gd_path(&[("root", "Google Drive"), ("abc123", "報告書")]),
                );
                state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
                state
            }),
            ("Google Drive row of the tag://t1 listing", || {
                let local = Arc::new(MockFileSystem::new(vec![]));
                let mut state = cross_fs_source_state_with(
                    local,
                    VirtualPath::from_string("tag://t1"),
                    &["gdrive://abc123"],
                    None,
                );
                let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
                state.services.cloud_fs.set_google_drive(Some(gd));
                stand_up_tag_store(&mut state, "unused");
                state
            }),
        ];

        for (why, build) in cases {
            let mut state = build();
            let (sources, tag_keys) =
                FileOperationController::selection_transfer_sources_with_tag_keys(
                    &mut state,
                    TransferPlacement::Flat,
                )
                .unwrap_or_else(|e| panic!("{why}: can be a source: {e:?}"));
            assert_eq!(sources.len(), 1, "{why}");
            assert_eq!(sources[0].path, PathBuf::from("abc123"), "{why}");
            assert_eq!(
                tag_keys.get(sources[0].fs.as_ref(), Path::new("abc123")),
                Some(&expected_key),
                "{why}"
            );
        }
    }

    /// Moving a Google Drive row of the cross-FS aggregated listing (`tag://{id}`) detaches the
    /// tag from the source by the canonical key of the flat ID and attaches it to the
    /// destination's canonical key (#2069).
    #[test]
    fn a_move_from_a_cross_fs_listing_carries_the_flat_id_key() {
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &["gdrive://abc123"],
            None,
        );
        let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd.clone()));
        let gd_key = VirtualPath::from_string("gdrive://abc123").to_canonical_url();
        let store = stand_up_tag_store(&mut state, &gd_key);
        let _rx = attach_listing_job_manager(&mut state);

        FileOperationController::handle_transfer_paths(
            &mut state,
            HWND::default(),
            true,
            TransferPlacement::Flat,
        );
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "should be posted without being rejected by the gatekeeper"
        );

        let job = *state
            .ui
            .undo
            .tag_follow
            .keys()
            .next()
            .expect("a plan should be registered when the key table is not empty");
        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::MOVE_ITEMS,
            true,
            Some(crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                items: vec![(PathBuf::from("abc123"), PathBuf::from(r"C:\報告書"))],
                // The source FS (#2073). The table that `transfer_tag_keys` built is also keyed by
                // the same `gd`.
                item_src_fs: vec![crate::application::job_manager::SourceFs(gd.clone())],
                ..transfer_outcome("abc123", r"C:\報告書")
            }),
        );

        assert!(
            store.tags_for(&gd_key).is_empty(),
            "it leaves the source (the canonical form of the flat ID)"
        );
        assert_eq!(
            store
                .tags_for(&VirtualPath::from_string(r"C:\報告書").to_canonical_url())
                .len(),
            1,
            "it attaches to the destination"
        );
    }

    /// Permanently deleting a Google Drive row of the cross-FS aggregated listing
    /// (`tag://{id}`) forgets the assignment by the canonical key of the flat ID (#2069).
    #[test]
    fn a_permanent_delete_from_a_cross_fs_listing_forgets_the_flat_id_key() {
        use crate::domain::tag::TagStore;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &["gdrive://abc123"],
            None,
        );
        let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd));
        let gd_key = VirtualPath::from_string("gdrive://abc123").to_canonical_url();
        let store = stand_up_tag_store(&mut state, &gd_key);
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths_permanently(s, w)
        });

        let job = *state
            .ui
            .undo
            .tag_follow
            .keys()
            .next()
            .expect("a Forget plan should be registered when the key table is not empty");
        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::DELETE_ITEMS,
            true,
            Some(crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                deleted_paths: vec![PathBuf::from("abc123")],
                ..transfer_outcome("abc123", "abc123")
            }),
        );

        assert!(
            store.tags_for(&gd_key).is_empty(),
            "it is forgotten from the canonical form of the flat ID"
        );
    }

    /// Even when **the same boundary path on different connection targets**
    /// (`sftp://host-a/home/a.txt` and `sftp://host-b/home/a.txt` are both `/home/a.txt`) are
    /// moved at the same time in a cross-FS aggregated listing, each tag attaches to its own
    /// destination (#2073). An implementation that keeps only one, drops both, or looks up by
    /// path alone breaks in one of these ways: one destination gets no tag, both get it, or they
    /// get it crosswise.
    #[test]
    fn a_move_of_two_hosts_with_the_same_boundary_path_follows_each_tag() {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &["sftp://host-a/home/a.txt", "sftp://host-b/home/a.txt"],
            None,
        );

        // Set a separate-instance SFTP FS on each host (the premise that the same boundary path
        // can still be told apart).
        let fs_a: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let fs_b: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.ui.pane_manager.panes[1]
            .sftp_connections
            .inject_for_test("host-a", 22, fs_a.clone());
        state.ui.pane_manager.panes[1]
            .sftp_connections
            .inject_for_test("host-b", 22, fs_b.clone());

        let key_a = VirtualPath::from_string("sftp://host-a/home/a.txt").to_canonical_url();
        let key_b = VirtualPath::from_string("sftp://host-b/home/a.txt").to_canonical_url();
        let store = Arc::new(TagManager::new());
        let tag_a = store.create("tag-a", TagColor::Red).id;
        let tag_b = store.create("tag-b", TagColor::Blue).id;
        store.assign(&key_a, &tag_a);
        store.assign(&key_b, &tag_b);
        state.ui.tags = TagState::new(store.clone());
        let _rx = attach_listing_job_manager(&mut state);

        FileOperationController::handle_transfer_paths(
            &mut state,
            HWND::default(),
            true,
            TransferPlacement::Flat,
        );
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "should be posted without being rejected by the gatekeeper"
        );

        let job = *state
            .ui
            .undo
            .tag_follow
            .keys()
            .next()
            .expect("a plan should be registered when the key table is not empty");
        // Note the plan before it is consumed, for the verification with the order swapped.
        let plan = state
            .ui
            .undo
            .tag_follow
            .get(&job)
            .cloned()
            .expect("the plan just checked");

        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::MOVE_ITEMS,
            true,
            Some(crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                items: vec![
                    (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\a.txt")),
                    (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\a (2).txt")),
                ],
                item_src_fs: vec![
                    crate::application::job_manager::SourceFs(fs_a.clone()),
                    crate::application::job_manager::SourceFs(fs_b.clone()),
                ],
                ..transfer_outcome("/home/a.txt", r"C:\a.txt")
            }),
        );

        assert_eq!(
            store
                .tags_for(&VirtualPath::from_string(r"C:\a.txt").to_canonical_url())
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec![tag_a.clone()],
            "the host-a destination gets only the host-a tag"
        );
        assert_eq!(
            store
                .tags_for(&VirtualPath::from_string(r"C:\a (2).txt").to_canonical_url())
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec![tag_b.clone()],
            "the host-b destination gets only the host-b tag"
        );
        assert!(
            store.tags_for(&key_a).is_empty(),
            "the host-a source becomes empty"
        );
        assert!(
            store.tags_for(&key_b).is_empty(),
            "the host-b source becomes empty"
        );

        // Even if the order of the source FSs is swapped, A/B attach swapped as long as the
        // table is looked up by FS (if the table were looked up by path alone, this swap should
        // change nothing).
        let store2 = Arc::new(TagManager::new());
        let tag_a2 = store2.create("tag-a", TagColor::Red).id;
        let tag_b2 = store2.create("tag-b", TagColor::Blue).id;
        store2.assign(&key_a, &tag_a2);
        store2.assign(&key_b, &tag_b2);
        let changes = plan.resolve(
            &store2,
            true,
            Some(&crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                items: vec![
                    (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\a.txt")),
                    (PathBuf::from("/home/a.txt"), PathBuf::from(r"C:\a (2).txt")),
                ],
                item_src_fs: vec![
                    crate::application::job_manager::SourceFs(fs_b.clone()),
                    crate::application::job_manager::SourceFs(fs_a.clone()),
                ],
                ..transfer_outcome("/home/a.txt", r"C:\a.txt")
            }),
        );
        crate::application::tag_follow::apply_all(&store2, &changes);
        assert_eq!(
            store2
                .tags_for(&VirtualPath::from_string(r"C:\a.txt").to_canonical_url())
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec![tag_b2.clone()],
            "swapping the FS order swaps how the destinations get tags (proof the table is by FS)"
        );
        assert_eq!(
            store2
                .tags_for(&VirtualPath::from_string(r"C:\a (2).txt").to_canonical_url())
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec![tag_a2.clone()],
            "after the swap it attaches to the opposite destination"
        );
    }

    /// When **the same boundary path on different connection targets** is permanently deleted
    /// at the same time in a cross-FS aggregated listing and fails partially (only host-b was
    /// deleted), only the assignment of host-b is forgotten (#2073). An implementation that looks
    /// up by path alone either wipes out the host-a assignment as collateral or leaves host-b.
    #[test]
    fn a_permanent_delete_of_two_hosts_with_the_same_boundary_path_forgets_only_what_was_deleted() {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::{TagColor, TagStore};
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &["sftp://host-a/home/a.txt", "sftp://host-b/home/a.txt"],
            None,
        );

        let fs_a: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let fs_b: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.ui.pane_manager.panes[1]
            .sftp_connections
            .inject_for_test("host-a", 22, fs_a.clone());
        state.ui.pane_manager.panes[1]
            .sftp_connections
            .inject_for_test("host-b", 22, fs_b.clone());

        let key_a = VirtualPath::from_string("sftp://host-a/home/a.txt").to_canonical_url();
        let key_b = VirtualPath::from_string("sftp://host-b/home/a.txt").to_canonical_url();
        let store = Arc::new(TagManager::new());
        let tag_a = store.create("tag-a", TagColor::Red).id;
        let tag_b = store.create("tag-b", TagColor::Blue).id;
        store.assign(&key_a, &tag_a);
        store.assign(&key_b, &tag_b);
        state.ui.tags = TagState::new(store.clone());
        let _rx = attach_listing_job_manager(&mut state);
        dialogs.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths_permanently(s, w)
        });

        let job = *state
            .ui
            .undo
            .tag_follow
            .keys()
            .next()
            .expect("a Forget plan should be registered when the key table is not empty");

        // Only host-b was deleted, and host-a failed (a partial failure).
        UndoController::handle_completion(
            &mut state,
            job,
            crate::application::job_manager::file_op::DELETE_ITEMS,
            false,
            Some(crate::application::job_manager::TransferUndoInfo {
                links: Default::default(),
                deleted_paths: vec![PathBuf::from("/home/a.txt")],
                deleted_src_fs: vec![crate::application::job_manager::SourceFs(fs_b.clone())],
                ..transfer_outcome("/home/a.txt", "/home/a.txt")
            }),
        );

        assert!(
            store.tags_for(&key_b).is_empty(),
            "only host-b is forgotten"
        );
        assert_eq!(
            store
                .tags_for(&key_a)
                .into_iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            vec![tag_a.clone()],
            "the host-a assignment stays"
        );
    }

    /// [`TagController::transfer_tag_keys`] builds the key **keeping the scheme** of the source,
    /// for both a row of the cross-FS aggregated listing and a node of the tree (#2069). If it
    /// were derived again from the boundary form (`/home/alice/a.txt`), it would be interpreted
    /// as local and flow into `file:///…`.
    #[test]
    fn transfer_tag_keys_keep_the_scheme_of_a_cross_fs_row() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::{MockFileSystem, MockTreeView};
        use std::sync::Arc;

        // An SFTP row of the cross-FS aggregated listing. The boundary path
        // (`/home/alice/a.txt`) is ignored, and the canonical URL is built from the row's value
        // (before it is lowered to the boundary form).
        {
            let sftp_row = "sftp://host/home/alice/a.txt";
            let local = Arc::new(MockFileSystem::new(vec![]));
            let mut state = cross_fs_source_state_with(
                local,
                VirtualPath::from_string("tag://t1"),
                &[sftp_row],
                None,
            );
            stand_up_tag_store(&mut state, "unused");
            let expected_key = VirtualPath::from_string(sftp_row).to_canonical_url();
            assert!(!expected_key.starts_with("file://"));

            let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            let entries = [(
                Path::new(sftp_row),
                "pin0",
                &fs,
                PathBuf::from("/home/alice/a.txt"),
            )];
            let table = TagController::transfer_tag_keys(&state, entries);
            assert_eq!(
                table.get(fs.as_ref(), Path::new("/home/alice/a.txt")),
                Some(&expected_key),
                "SFTP row of the listing"
            );
        }

        // An SFTP node of the tree. The boundary path passed in (`/home/alice`) is ignored, and
        // the key is derived from the selected node's `VirtualPath`.
        {
            let sftp_node = "sftp://host/home/alice";
            let local = Arc::new(MockFileSystem::new(vec![]));
            let mut state =
                cross_fs_source_state_with(local, VirtualPath::from_string("tag://t1"), &[], None);
            stand_up_tag_store(&mut state, "unused");

            let tv = MockTreeView::new(vec![FileItem::new(
                "alice".to_string(),
                PathBuf::from("/home/alice"),
                FileType::Directory,
                0,
                None,
                0,
            )]);
            TreeViewOperation::select_node(&tv, 0);
            state.ui.tree_view_state.view = Some(Box::new(tv));
            state
                .ui
                .tree_view_state
                .item_map
                .insert(0, VirtualPath::from_string(sftp_node));
            state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

            let expected_key = crate::application::navigator::location_identity_key(
                &VirtualPath::from_string(sftp_node),
            )
            .expect("an SFTP location can derive a key");
            assert!(!expected_key.starts_with("file://"));

            let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
            let entries = [(
                Path::new("/home/alice"),
                "alice",
                &fs,
                PathBuf::from("/home/alice"),
            )];
            let table = TagController::transfer_tag_keys(&state, entries);
            assert_eq!(
                table.get(fs.as_ref(), Path::new("/home/alice")),
                Some(&expected_key),
                "SFTP node of the tree"
            );
        }
    }

    /// Even when **the same boundary path on different connection targets** is selected at the
    /// same time in a cross-FS aggregated listing, the key is now the pair
    /// `(source FS, boundary path)`, so both stay in the table and can be looked up with their
    /// own FS (#2073).
    #[test]
    fn transfer_tag_keys_keep_both_keys_when_boundary_paths_collide_across_filesystems() {
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let host_a = "sftp://host-a/home/a.txt";
        let host_b = "sftp://host-b/home/a.txt";
        let other = "sftp://host-a/home/b.txt";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let mut state = cross_fs_source_state_with(
            local,
            VirtualPath::from_string("tag://t1"),
            &[host_a, host_b, other],
            None,
        );
        stand_up_tag_store(&mut state, "unused");

        // FSs of separate instances (the premise that the same boundary path can still be told
        // apart).
        let fs_a: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let fs_b: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));

        let entries = [
            (
                Path::new(host_a),
                "pin0",
                &fs_a,
                PathBuf::from("/home/a.txt"),
            ),
            (
                Path::new(host_b),
                "pin1",
                &fs_b,
                PathBuf::from("/home/a.txt"),
            ),
            (
                Path::new(other),
                "pin2",
                &fs_a,
                PathBuf::from("/home/b.txt"),
            ),
            // The same item appearing twice is fine (it just overwrites the same key for the same
            // FS).
            (
                Path::new(other),
                "pin2",
                &fs_a,
                PathBuf::from("/home/b.txt"),
            ),
        ];
        let table = TagController::transfer_tag_keys(&state, entries);
        assert_eq!(
            table.get(fs_a.as_ref(), Path::new("/home/a.txt")),
            Some(&VirtualPath::from_string(host_a).to_canonical_url()),
            "the host-a boundary path can be looked up with the host-a FS"
        );
        assert_eq!(
            table.get(fs_b.as_ref(), Path::new("/home/a.txt")),
            Some(&VirtualPath::from_string(host_b).to_canonical_url()),
            "the same boundary path of host-b can be looked up with the host-b FS"
        );
        assert_eq!(
            table.get(fs_a.as_ref(), Path::new("/home/b.txt")),
            Some(&VirtualPath::from_string(other).to_canonical_url()),
            "an item that does not collide can be looked up too"
        );
        assert_eq!(table.len(), 3);
    }

    /// When tags are not in use (there is no store, or there are definitions but no assignments),
    /// an empty table is returned without paying the derivation cost (#2069).
    #[test]
    fn transfer_tag_keys_are_empty_without_tags() {
        use crate::application::tag_manager::TagManager;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let sftp_row = "sftp://host/home/alice/a.txt";
        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let entries = || {
            [(
                Path::new(sftp_row),
                "pin0",
                &fs,
                PathBuf::from("/home/alice/a.txt"),
            )]
        };

        // The store is not wired (the default).
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let state = cross_fs_source_state_with(
                local,
                VirtualPath::from_string("tag://t1"),
                &[sftp_row],
                None,
            );
            assert!(
                state.ui.tags.store().is_none(),
                "precondition: no store by default"
            );
            assert!(
                TagController::transfer_tag_keys(&state, entries()).is_empty(),
                "no store"
            );
        }

        // There is a store, but no tag definitions or assignments.
        {
            let local = Arc::new(MockFileSystem::new(vec![]));
            let mut state = cross_fs_source_state_with(
                local,
                VirtualPath::from_string("tag://t1"),
                &[sftp_row],
                None,
            );
            state.ui.tags = TagState::new(Arc::new(TagManager::new()));
            assert!(
                TagController::transfer_tag_keys(&state, entries()).is_empty(),
                "zero tag definitions"
            );
        }
    }

    /// Extracts the Undo context (`ForwardTransfer`) right after a transfer to a bookmark was
    /// posted, together with the source key table of the tag following (the observation point of
    /// #2079).
    ///
    /// `src_fs` is `Some(that FS)` when the item list is on a single FS — "whether the FS derived
    /// from the target was carried rather than the pane's current FS" is read here. The key
    /// table is keyed by `(source FS, boundary path)`, so it can be looked up only when both the
    /// FS and the path form of the posted item list are correct.
    fn registered_folder_transfer_outcome(
        state: &WindowState,
    ) -> (
        Option<std::sync::Arc<dyn crate::domain::FileSystem>>,
        crate::application::tag_follow::TagSourceKeys,
    ) {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        let (job, ctx) = state
            .ui
            .undo
            .pending
            .iter()
            .next()
            .expect("a transfer job should be posted and an Undo context registered");
        let JobHistoryContext::ForwardTransfer(pt) = ctx else {
            panic!("a transfer should be registered with a ForwardTransfer context");
        };
        let plan = state
            .ui
            .undo
            .tag_follow
            .get(job)
            .cloned()
            .expect("a tag-following plan is registered because a tagged item is carried");
        let crate::application::tag_follow::TagFollowPlan::Transfer {
            sources, dest_fs, ..
        } = plan
        else {
            panic!("the tag-following plan of a transfer is Transfer");
        };
        // The plan's destination FS is the very destination FS handed to the job (#2755). If it
        // is `None` or a different FS, only the tag following of a move within MEGA silently
        // stops (the tests on the following side build the plan directly, so they cannot see it).
        let dest_fs = dest_fs.expect("a posted transfer's plan has a destination FS (#2755)");
        assert!(
            is_same_filesystem(dest_fs.0.as_ref(), pt.dest_fs.as_ref()),
            "the plan's destination FS is the same instance as the Undo context's (= the job's)"
        );
        (pt.src_fs.clone(), sources)
    }

    /// A transfer to a bookmark is posted with **the node's FS** when the tree has focus
    /// (#2079).
    ///
    /// With the active pane staying on local `C:\`, it runs after selecting a Google Drive node
    /// in the tree. Previously the FS was taken unconditionally from the pane's current one, so
    /// the local FS was carried in `src_fs`, and the bare ID `abc123` was passed to the local FS
    /// as a relative path (the accident form of #1545). The tag-following table was also keyed
    /// by the same `active_fs`, so looking it up with the correct FS gives an empty result.
    #[test]
    fn a_registered_folder_transfer_from_the_tree_uses_the_node_fs() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_listing_job_manager, create_test_state_observing_dialogs,
        };
        use crate::tests::mocks::{MockFileSystem, MockTreeView};
        use std::sync::Arc;

        let gd_node = "gdrive://root/abc123";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(local.clone());
        let gd: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd.clone()));

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        let tv = MockTreeView::new(vec![FileItem::new(
            "報告書".to_string(),
            PathBuf::from("abc123"),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::from_string(gd_node));

        let gd_key = crate::application::navigator::location_identity_key(
            &VirtualPath::from_string(gd_node),
        )
        .expect("a Google Drive node can derive a key");
        stand_up_tag_store(&mut state, &gd_key);
        state
            .services
            .registered_folder_manager
            .add(r"D:\dest".to_string());
        dialogs.push_registered_folder_result((
            Some(
                crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                    r"D:\dest".to_string(),
                ),
            ),
            false,
        ));
        let _rx = attach_listing_job_manager(&mut state);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, true)
        });
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "should be posted without being rejected by the gatekeeper"
        );

        let (src_fs, tag_keys) = registered_folder_transfer_outcome(&state);
        let src_fs = src_fs.expect("a single-FS item list settles on one source FS");
        assert!(
            Arc::ptr_eq(&src_fs, &gd),
            "the source FS with tree focus comes from the node (Google Drive). Using the pane's \
             current one would throw the bare ID at the local FS (#1545 / #2079)"
        );
        assert!(
            !is_same_filesystem(src_fs.as_ref(), local.as_ref()),
            "it is not the pane's local FS"
        );
        assert_eq!(
            tag_keys.get(gd.as_ref(), Path::new("abc123")),
            Some(&gd_key),
            "the tag table is keyed by the posted items' (source FS, boundary path) (#2073)"
        );
    }

    /// A transfer to a bookmark posts the rows of a cross-FS aggregated listing (`tag://{id}`)
    /// with **each row's real FS** and its **boundary-form path** (#2079).
    ///
    /// The SFTP row `sftp://host-a/home/a.txt` should be posted with the connection target's FS
    /// and `/home/a.txt`. Previously it was posted with the pane's current FS (a read-only
    /// section pseudo file system) and the row's value as is, `sftp://…`, so looking the table up
    /// with the correct FS and boundary path gives an empty result.
    #[test]
    fn a_registered_folder_transfer_from_a_tag_listing_resolves_the_fs_per_row() {
        use crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;

        let sftp_row = "sftp://host-a/home/a.txt";
        let local = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, dialogs) = cross_fs_source_state_observing_dialogs(
            local,
            VirtualPath::from_string("tag://t1"),
            &[sftp_row],
            None,
        );
        let fs_a: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.ui.pane_manager.panes[1]
            .sftp_connections
            .inject_for_test("host-a", 22, fs_a.clone());
        let section_fs = state.ui.pane_manager.panes[1].get_current_fs();

        let key_a = VirtualPath::from_string(sftp_row).to_canonical_url();
        stand_up_tag_store(&mut state, &key_a);
        state
            .services
            .registered_folder_manager
            .add(r"D:\dest".to_string());
        dialogs.push_registered_folder_result((
            Some(
                crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                    r"D:\dest".to_string(),
                ),
            ),
            false,
        ));
        let _rx = attach_listing_job_manager(&mut state);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "should be posted without being rejected by the gatekeeper"
        );

        let (src_fs, tag_keys) = registered_folder_transfer_outcome(&state);
        let src_fs = src_fs.expect("with a single row, the source FS settles on one");
        assert!(
            Arc::ptr_eq(&src_fs, &fs_a),
            "a row of the cross-FS aggregated listing is posted with its resolved real FS (SFTP)"
        );
        assert!(
            !is_same_filesystem(src_fs.as_ref(), section_fs.as_ref()),
            "it is not the pane's current one (the section pseudo file system)"
        );
        assert_eq!(
            tag_keys.get(fs_a.as_ref(), Path::new("/home/a.txt")),
            Some(&key_a),
            "the path is in boundary form (`/home/a.txt`), and the table key matches it"
        );
    }
}

/// The **destination resolution** of pasting into the selected subfolder (#1501).
///
/// The transfer itself goes through the same implementation as a plain paste, so the
/// correctness specific to this command comes down to "which location and which FS are chosen as
/// the destination".
#[cfg(test)]
mod paste_into_folder_tests {
    use super::*;
    use crate::domain::file_system::{FileItem, FileType};
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, gd_path, show_gdrive_folder,
    };
    use crate::tests::mocks::{MockFileSystem, MockListView};
    use std::sync::Arc;

    /// Sets `items` as pane 0's listing, with the cursor on the `focused` row and marks on the
    /// `checked` rows.
    fn show_rows_with(
        state: &mut WindowState,
        items: Vec<FileItem>,
        focused: Option<i32>,
        checked: Vec<i32>,
    ) {
        let lv = MockListView::new();
        *lv.item_count.lock().unwrap() = items.len() as i32;
        *lv.model_items.lock().unwrap() = items;
        *lv.selected_index.lock().unwrap() = focused;
        *lv.checked_indices.lock().unwrap() = checked;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    }

    /// Puts the cursor on the `focused` row only, with no marks (the most ordinary state).
    fn show_rows(state: &mut WindowState, items: Vec<FileItem>, focused: i32) {
        show_rows_with(state, items, Some(focused), Vec::new());
    }

    fn dir_row(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn show_local_folder(state: &mut WindowState, path: &str) {
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(path)));
    }

    /// When an ordinary folder is open, the selected row under the current folder is the
    /// destination.
    #[test]
    fn the_destination_is_the_selected_row_under_the_current_folder() {
        let mut state = create_test_state();
        show_local_folder(&mut state, "C:\\work");
        show_rows(&mut state, vec![dir_row("sub", "C:\\work\\sub")], 0);

        let dest = FileOperationController::selected_folder_paste_dest(&mut state)
            .expect("it resolves when one folder is selected");

        assert_eq!(
            dest.dest,
            VirtualPath::from_physical(PathBuf::from("C:\\work\\sub")),
            "the selected folder itself should be the destination (not the current folder)"
        );
        assert_eq!(
            dest.dest.fs_boundary_path(),
            PathBuf::from("C:\\work\\sub"),
            "the boundary form handed to the transfer should also point at the selected folder"
        );
    }

    /// On a flat-ID cloud (Google Drive), the destination is built from **the row's ID**
    /// (#774 / #1501).
    ///
    /// With `current.join(&item.name)`, the display name would be put in the ID's position, so
    /// the API returns 404. The moment the derivation is taken out of `child_location_of`, this
    /// turns red.
    #[test]
    fn the_destination_of_a_flat_id_cloud_row_is_built_from_its_id() {
        let mut state = create_test_state();
        let fs = Arc::new(MockFileSystem::new(vec![]));
        show_gdrive_folder(&mut state, &[("root-id", "マイドライブ")], fs);
        // The row's path is an opaque ID, not the display name (the form the listing carries).
        show_rows(&mut state, vec![dir_row("報告書", "gdrive://child-id")], 0);

        let dest = FileOperationController::selected_folder_paste_dest(&mut state)
            .expect("a cloud folder row resolves too");

        assert_eq!(
            dest.dest,
            gd_path(&[("root-id", "マイドライブ"), ("child-id", "報告書")]),
            "the child should be built from the row's ID (do not concatenate the display name)"
        );
    }

    /// If a search-result hit row is a folder, **the real entity restored from the origin** is
    /// the destination (#1774 / #1501).
    ///
    /// What the row holds is the base FS's boundary path, not a canonical URL. The current
    /// location (`search://`) has no real entity, but the destination is a real entity, so the
    /// paste works.
    #[test]
    fn a_search_hit_folder_resolves_to_the_real_location_under_the_base() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        let base = VirtualPath::from_physical(PathBuf::from("C:\\work"));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(base),
                query: Box::new(SearchQuery::new("sub")),
            });
        show_rows(&mut state, vec![dir_row("sub", "C:\\work\\deep\\sub")], 0);

        let dest = FileOperationController::selected_folder_paste_dest(&mut state)
            .expect("a search-result folder row resolves too");

        assert_eq!(
            dest.dest,
            VirtualPath::from_physical(PathBuf::from("C:\\work\\deep\\sub")),
            "the real entity the hit row points at (under the origin) should be the destination"
        );
        assert!(
            !dest.dest.is_synthetic_view(),
            "if the destination stayed a synthetic view, `submit_clipboard_paste` would reject it as the last line of defense"
        );
    }

    /// Nothing resolves while the tree has focus (#1501).
    ///
    /// The user's target at that point is a node of the tree, and running it with the listing's
    /// selection would paste into a different place. `Pane::get_selected_file_items` does not
    /// look at where the focus is, so unless it is excluded here, it becomes "pasting into the
    /// listing's cursor row while operating the tree".
    #[test]
    fn nothing_resolves_while_the_tree_has_focus() {
        let mut state = create_test_state();
        show_local_folder(&mut state, "C:\\work");
        show_rows(&mut state, vec![dir_row("sub", "C:\\work\\sub")], 0);
        // Control: it must be a state that resolves if the listing has focus.
        assert!(FileOperationController::selected_folder_paste_dest(&mut state).is_ok());

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

        assert_eq!(
            FileOperationController::selected_folder_paste_dest(&mut state).err(),
            Some(PasteDestRefusal::NoSingleFolder),
            "the listing's selection must not be the destination while the tree is being operated"
        );
    }

    /// In a place where **child locations cannot be built**, such as a section heading
    /// (`drives://` etc.), it does not resolve even if the selected row is a folder (#1501).
    ///
    /// What is checked is that the reason is separated from `NoSingleFolder` — if they were the
    /// same, the user would get a warning with a wrong reason, "select a folder", even though a
    /// folder is selected (the pattern of #1274).
    #[test]
    fn a_listing_without_derivable_children_refuses_for_a_different_reason() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_string("drives://"));
        show_rows(&mut state, vec![dir_row("C:", "C:\\")], 0);

        assert_eq!(
            FileOperationController::selected_folder_paste_dest(&mut state).err(),
            Some(PasteDestRefusal::Unresolvable),
            "a place that does not work even after reselecting should be distinguished from `NoSingleFolder`"
        );
    }

    /// It does not resolve unless the target settles on exactly one folder (#1501).
    #[test]
    fn nothing_resolves_without_exactly_one_selected_folder() {
        let rows = vec![
            dir_row("sub", "C:\\work\\sub"),
            dir_row("sub2", "C:\\work\\sub2"),
            FileItem::new(
                "a.txt".to_string(),
                PathBuf::from("C:\\work\\a.txt"),
                FileType::File,
                0,
                None,
                0,
            ),
        ];
        for (why, focused, checked) in [
            ("cursor on a file row", Some(2), vec![]),
            ("two folders checked", Some(0), vec![0, 1]),
            ("no cursor and no selection", None, vec![]),
        ] {
            let mut state = create_test_state();
            show_local_folder(&mut state, "C:\\work");
            show_rows_with(&mut state, rows.clone(), focused, checked);

            assert_eq!(
                FileOperationController::selected_folder_paste_dest(&mut state).err(),
                Some(PasteDestRefusal::NoSingleFolder),
                "{why}: should be a refusal of the kind that works after reselecting"
            );
        }
    }
}

/// Verification that copying path text (#863) **does not drop material from the selected rows**
/// (#1873).
///
/// The pure-logic side (`path_text`) is covered by the tests of the same-named module. What is
/// checked here is the step before it — the projection that builds `SelectedEntry` from the
/// listing's `FileItem`, a layer where dropping the kind that `FileItem` carried **still
/// compiles, and all the existing tests stay green**. In fact, in #1859 this passed only the two
/// values of `is_dir`, and the symptom was "the pasted URL is a 404 inside Box".
#[cfg(test)]
mod copy_path_text_tests {
    use super::*;
    use crate::domain::file_system::{FileItem, FileType, ItemSubkind};
    use crate::presentation::itemviews::clipboard::path_text::build_text;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use crate::tests::mocks::MockListView;

    /// Sets `items` as pane 0's listing and puts a mark on every row.
    fn show_marked_rows(state: &mut WindowState, items: Vec<FileItem>) {
        let lv = MockListView::new();
        *lv.item_count.lock().unwrap() = items.len() as i32;
        *lv.checked_indices.lock().unwrap() = (0..items.len() as i32).collect();
        *lv.model_items.lock().unwrap() = items;
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    }

    fn box_row(name: &str, id: &str, file_type: FileType) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("box://{id}")),
            file_type,
            0,
            None,
            0,
        )
    }

    /// A Box bookmark (`web_link`) is `/web_link/{id}`. Measured on 2026-08-26 (#1859):
    /// `/file/{id of the web_link}` is a 404 inside Box, while `/web_link/{id}` is redirected by
    /// Box to the referenced target.
    ///
    /// Ordinary files and folders are mixed into the same listing in order to check that **the
    /// three routes are decided separately within a single selection** (an implementation that
    /// treats the kinds uniformly is bound to get one of them wrong).
    #[test]
    fn box_bookmark_row_copies_the_web_link_url() {
        let mut state = create_test_state();
        show_marked_rows(
            &mut state,
            vec![
                box_row("memo.txt", "123", FileType::File),
                box_row("Docs", "456", FileType::Directory),
                box_row("Folder1 へのリンク", "48284096920", FileType::File)
                    .with_subkind(Some(ItemSubkind::Bookmark)),
            ],
        );

        let entries = FileOperationController::selected_path_entries(&state);
        assert_eq!(entries.len(), 3, "the 3 marked rows should be the target");
        assert_eq!(
            build_text(&entries, PathTextKind::Full, &PathFormatter::native())
                .unwrap()
                .text,
            "https://app.box.com/file/123\r\n\
             https://app.box.com/folder/456\r\n\
             https://app.box.com/web_link/48284096920"
        );
    }

    /// Sets one node for `path` in pane 0's tree and selects it.
    ///
    /// The node's display text and the `VirtualPath` of `item_map` are passed separately, the
    /// same shape as the real thing — because some FSs, like `gdrive://{id}`, have a path that
    /// does not match the display name.
    fn select_tree_node(state: &mut WindowState, path: &str, name: &str) {
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let vpath = VirtualPath::from_string(path);
        let item = FileItem::new(
            name.to_string(),
            vpath.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        );
        let tv = MockTreeView::new(vec![item]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state.ui.tree_view_state.item_map.insert(0, vpath);
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
    }

    /// A tree node is always a folder and cannot carry a subkind.
    ///
    /// **Select a node for real** — if the selection were left empty, the test would pass on
    /// "there are 0 targets, so there is nothing to say", and an implementation that writes a
    /// wrong kind on the tree side would stay green (the same trap as #1274).
    #[test]
    fn a_tree_node_carries_no_subkind() {
        let mut state = create_test_state();
        select_tree_node(&mut state, "box://394572347602", "Folder1");

        let entries = FileOperationController::selected_path_entries(&state);
        assert_eq!(
            entries.len(),
            1,
            "the selected tree node should be the target"
        );
        assert_eq!(entries[0].subkind, None);
        assert!(entries[0].is_dir);
    }

    /// The path text of a node selected in the tree is **decided directly by the node's
    /// `VirtualPath`** (#1880).
    ///
    /// Previously the lossy form (`to_path_buf()`) was restored with `VirtualPath::from_string`,
    /// so only FSs that do not round-trip — Google Drive / Box with flat IDs — collapsed to a bare
    /// ID. **Measured on 2026-08-27 (real app, `SetFocus` on the tree and `IDM_COPY_PATH`)**:
    /// Box's `Folder1` gives `394572347602`, and the Google Drive root gives `root`. Copying the
    /// same item from a listing row gives a URL, so only the tree route was broken.
    ///
    /// Local and pseudo roots are mixed in so that **the side that is easy to break by dropping
    /// the round trip** is covered by the same table. A pseudo root (`drives://` etc.) is looked
    /// at by `is_navigation_pseudo_path` against `VirtualPath::Physical`, so it is the first to
    /// go wrong if the form passed in changes.
    #[test]
    fn tree_node_path_text_uses_the_node_virtual_path() {
        // (the node's VirtualPath, display name, expected Full, expected Parent)
        let cases: &[(&str, &str, Option<&str>, Option<&str>)] = &[
            (
                "box://0:Box/394572347602:Folder1",
                "Folder1",
                Some("https://app.box.com/folder/394572347602"),
                Some("https://app.box.com/folder/0"),
            ),
            (
                "gdrive://root:Google%20Drive/abc123:Docs",
                "Docs",
                Some("https://drive.google.com/open?id=abc123"),
                // The root is My Drive, which has no ID, so a fixed URL (`google_drive_web_url`).
                Some("https://drive.google.com/drive/my-drive"),
            ),
            (
                "sftp://user@host:22/upload/sub",
                "sub",
                Some("sftp://user@host:22/upload/sub"),
                Some("sftp://user@host:22/upload"),
            ),
            ("C:\\dir\\sub", "sub", Some("C:\\dir\\sub"), Some("C:\\dir")),
            // A section heading is not a path, so no line is produced for either kind.
            ("drives://", "ドライブ", None, None),
        ];

        for (path, name, full, parent) in cases {
            let mut state = create_test_state();
            select_tree_node(&mut state, path, name);
            let entries = FileOperationController::selected_path_entries(&state);
            assert_eq!(
                entries.len(),
                1,
                "{path}: the selected tree node should be the target"
            );

            assert_eq!(
                build_text(&entries, PathTextKind::Full, &PathFormatter::native()).map(|c| c.text),
                full.map(str::to_string),
                "{path}: copying the full path"
            );
            assert_eq!(
                build_text(&entries, PathTextKind::Parent, &PathFormatter::native())
                    .map(|c| c.text),
                parent.map(str::to_string),
                "{path}: copying the parent folder's path"
            );
            assert_eq!(
                build_text(&entries, PathTextKind::Name, &PathFormatter::native()).map(|c| c.text),
                Some((*name).to_string()),
                "{path}: copying the name gives the node's display text"
            );
        }
    }
}

#[cfg(test)]
mod dest_input_tests {
    //! Alias expansion of the destination dialog's input (#2706). It checks only the rules of
    //! `expand_dest_input`.
    use super::FileOperationController;
    use crate::application::location_alias::{AliasSources, BuiltinFolder, Volume};
    use crate::domain::config::RegisteredFolder;
    use crate::domain::error::AppError;

    /// `proj` → `C:\p`; home resolves only when `home` is true.
    struct Sources {
        home: bool,
    }

    impl AliasSources for Sources {
        fn registered(&self) -> Vec<RegisteredFolder> {
            let mut f = RegisteredFolder::new(r"C:\p".to_string());
            f.alias = Some("proj".to_string());
            vec![f]
        }
        fn builtin(&self, folder: BuiltinFolder) -> Option<String> {
            (self.home && folder == BuiltinFolder::Home).then(|| r"C:\Users\u".to_string())
        }
        fn volumes(&self) -> Vec<Volume> {
            Vec::new()
        }
    }

    fn dest(raw: &str, home: bool) -> Result<String, AppError> {
        FileOperationController::expand_dest_input(raw, &Sources { home })
    }

    /// An alias is expanded after trimming the surrounding whitespace.
    #[test]
    fn aliases_expand_after_trimming() {
        assert_eq!(dest("/proj", true).unwrap(), r"C:\p");
        assert_eq!(dest(" /proj\\sub ", true).unwrap(), r"C:\p\sub");
        assert_eq!(dest("~\\Documents", true).unwrap(), r"C:\Users\u\Documents");
    }

    /// Input that is not an alias is returned **as is, whitespace included** (the destination
    /// field is contracted not to trim, #1894). UNC-like input, root-relative input starting
    /// with `\`, and `~user` are not alias forms either, so they pass through.
    #[test]
    fn non_alias_input_is_returned_verbatim() {
        for raw in [" C:\\a b ", "//srv/share", "\\proj", "~user", "C:\\x", "/"] {
            assert_eq!(dest(raw, true).unwrap(), raw, "{raw:?}");
        }
    }

    /// An alias form that does not match is stopped rather than falling to a root-relative or
    /// cwd-relative path.
    #[test]
    fn unmatched_alias_forms_are_errors() {
        for (raw, name) in [("/nosuch", "nosuch"), (" /nosuch\\x", "nosuch")] {
            assert!(
                matches!(dest(raw, true), Err(AppError::LocationAliasNotFound(n)) if n == name),
                "{raw:?}"
            );
        }
        assert!(matches!(
            dest("~", false),
            Err(AppError::LocationAliasNotFound(n)) if n == "~"
        ));
        // A volume label stays the expansion side's own error. A bare `/$` is the same kind, as a
        // forgotten label.
        assert!(matches!(
            dest("/$usb", true),
            Err(AppError::VolumeLabelNotFound(_))
        ));
        assert!(matches!(
            dest("/$", true),
            Err(AppError::VolumeLabelNotFound(l)) if l.is_empty()
        ));
    }

    /// `~` gets no "start with `\`" guidance (`\~` is a different thing). `/name` gets it.
    #[test]
    fn the_root_hint_is_only_for_slash_names() {
        assert_eq!(
            AppError::LocationAliasNotFound("~".into()).message_key(),
            "error-location-alias-not-found"
        );
        assert_eq!(
            AppError::LocationAliasNotFound("nosuch".into()).message_key(),
            "error-location-alias-not-found-root-hint"
        );
    }
}

/// The check of the route that pastes from the clipboard history (#1433), and the consumption of
/// the cut generation when a move completes.
#[cfg(test)]
mod clipboard_history_tests {
    use super::*;

    /// Pushes one generation (a local copy) onto the history and returns its id.
    fn push_local_history(state: &mut WindowState, path: &str, cut: bool) -> u64 {
        state
            .ui
            .clipboard
            .history_mut()
            .push(
                HistoryPayload::Local {
                    paths: vec![PathBuf::from(path)],
                    cut,
                },
                chrono::Local::now(),
                15,
            )
            .expect("it is recorded with a limit of 15")
    }

    /// A generation pasted from the history is refused **before it is put back on the
    /// clipboard** in a place that cannot be written to or in a synthetic view (#1433).
    ///
    /// **Fails when**: the earlier stage looks only at writability (`writable_or_warn`) — a
    /// search result's FS delegates `as_writable()` to the base FS and returns true, so the plan
    /// passes at `search://`, and the clipboard is swapped to the chosen generation before the
    /// refusal. The control, a physical folder, must go through.
    #[test]
    fn history_paste_is_refused_before_touching_the_clipboard_where_it_cannot_land() {
        use crate::domain::virtual_path::SearchQuery;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::{MockFileSystem, MockReadOnlyFs};
        use std::sync::Arc;

        // Control: for a local physical folder, the generation and the destination are decided.
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        let id = push_local_history(&mut state, r"C:\src\a.txt", false);
        let (payload, dest) = FileOperationController::history_paste_plan(&mut state, id)
            .expect("a physical folder goes through");
        assert!(!payload.is_cut());
        assert_eq!(
            dest.dest,
            VirtualPath::from_physical(PathBuf::from(r"C:\work"))
        );

        // Search results (a synthetic view).
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\work"))),
                query: Box::new(SearchQuery::new("a")),
            });
        let id = push_local_history(&mut state, r"C:\src\a.txt", false);
        assert!(
            FileOperationController::history_paste_plan(&mut state, id).is_none(),
            "not put back on the clipboard for search results"
        );

        // A read-only FS (inside an archive, for example).
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));
        let id = push_local_history(&mut state, r"C:\src\a.txt", false);
        assert!(
            FileOperationController::history_paste_plan(&mut state, id).is_none(),
            "not put back on the clipboard in a read-only place"
        );
    }

    /// Nothing is done for the id of a generation that was evicted while the popup was open
    /// (#1433).
    ///
    /// **Fails when**: rows are carried over by their index in the sort order, or ids are
    /// reused — after an eviction, a generation other than the row that was shown gets pasted.
    #[test]
    fn history_paste_does_nothing_for_an_evicted_generation() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\work")));
        let shown = push_local_history(&mut state, r"C:\src\a.txt", false);
        // While it was open, another generation was pushed with a limit of 1 and `shown` was
        // evicted.
        state.ui.clipboard.history_mut().push(
            HistoryPayload::Local {
                paths: vec![PathBuf::from(r"C:\src\b.txt")],
                cut: false,
            },
            chrono::Local::now(),
            1,
        );
        assert!(FileOperationController::history_paste_plan(&mut state, shown).is_none());
    }

    /// When the move of a paste completes, the cut generation of the same set is removed from
    /// the history (#1433).
    ///
    /// **Fails when**: the completion handling (`finish_paste_move`) does not call
    /// `consume_cut`, or passes a set other than the items at posting time
    /// (`PendingPasteMove::paths`) — a row pointing at the already-moved place remains, and
    /// choosing it fails with "not found". The cut generation of a different set must remain.
    #[test]
    fn a_completed_paste_move_consumes_the_matching_cut_generation() {
        use crate::presentation::itemviews::shell_binding::tests::HdropDataObject;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use windows::Win32::System::Com::IDataObject;

        let mut state = create_test_state();
        let other = push_local_history(&mut state, r"C:\src\other.txt", true);
        let moved = push_local_history(&mut state, r"C:\src\a.txt", true);
        let data: IDataObject = HdropDataObject {
            paths: Some(vec![r"C:\src\a.txt".into()]),
        }
        .into();

        FileOperationController::finish_paste_move(
            &mut state,
            &data,
            &[PathBuf::from(r"C:\src\a.txt")],
        );

        let history = state.ui.clipboard.history();
        assert!(
            history.get(moved).is_none(),
            "the cut generation whose move finished disappears"
        );
        assert!(
            history.get(other).is_some(),
            "the cut generation of another set stays"
        );
    }
}
