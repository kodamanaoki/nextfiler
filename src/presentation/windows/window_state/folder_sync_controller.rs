//! The command body of the folder sync (#940).
//!
//! Transfers the differences from the active pane (left) to the opposite pane (right), after
//! previewing them. It has 3 stages, scan → preview → execute, and the scan and the execution are
//! handed to jobs (with progress and cancel).
//!
//! The scan is asynchronous, so the command returns once it has submitted the scan job. The
//! continuation is handled by [`on_scan_complete`], which receives the scan's completion
//! notification (`op_type = SYNC_SCAN`). Running the scan synchronously on the UI thread would
//! freeze on a deep folder and could not even be canceled.
//!
//! The judgment belongs to [`folder_sync`](crate::application::folder_sync); this module is only
//! responsible for "which side is synchronized to which" and "how the dialogs are interposed".
//!
//! [`on_scan_complete`]: FolderSyncController::on_scan_complete

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::folder_sync::{FolderNameRule, SyncOverrides, SyncScan, paths_overlap};
use crate::domain::FileSystem;
use crate::domain::file_system::{NameEquivalence, is_same_filesystem};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::sync_preview_dialog::{SyncPreviewOutcome, SyncPreviewRequest};
use crate::presentation::utils::is_non_folder_listing;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use std::path::Path;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// The rule of `dir` for the overlap check (#3397).
///
/// [`NameEquivalence::IgnoreCaseAsWindows`] is also what the local file system answers for a
/// network folder whose rule it cannot read, so that rule alone is checked for where the folder
/// leads (`stays_on_local_volumes` reads only the links on the local volumes). The other rules are
/// declared by their file system and need no such test.
fn folder_name_rule(fs: &dyn FileSystem, dir: &Path) -> FolderNameRule {
    let rule = fs.name_equivalence_in(dir, &[]);
    FolderNameRule {
        rule,
        known: rule != NameEquivalence::IgnoreCaseAsWindows
            || crate::infrastructure::local_filesystem::query::stays_on_local_volumes(dir),
    }
}

/// Whether Windows takes two names for one (`CompareStringOrdinal`), for the overlap check.
fn same_as_windows(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> bool {
    use crate::infrastructure::path_identity::{same_wide, wide};
    same_wide(&wide(Path::new(left)), &wide(Path::new(right)))
}

/// The information looked up on the completion of the scan job: the collection destination shared
/// with the scan worker, and the identity of the left and right sides needed for execution.
///
/// So that the sync can target what was submitted even if the user moves the panes during the
/// scan, the paths and file systems are held here (re-reading them from the panes on completion
/// would synchronize a different folder).
pub struct PendingSync {
    pub collected: Arc<Mutex<SyncScan>>,
    pub source_root: VirtualPath,
    pub target_root: VirtualPath,
    pub source_fs: Arc<dyn FileSystem>,
    pub target_fs: Arc<dyn FileSystem>,
    /// The modification-time tolerance handed to the scan (#1485). **The same value is carried to
    /// the execution as well** — even if the settings are changed during the scan, the differences
    /// shown in the preview and the "newer" mark of the overwrite confirmation that may appear
    /// during execution are decided by the same rule (the same reason the paths and file systems
    /// are held here).
    pub timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// Per-row overrides (#1383). Empty on the first scan; when rescanning because "Compare content
    /// (rescans)" was toggled, it holds what was carried over from the preview (the key is the
    /// relative path, so it applies as it is to the rescan's result).
    pub overrides: SyncOverrides,
}

/// The reasons a location cannot be set as the sync source or the sync target (#2256 / #2289 /
/// #2297). The toast text differs by reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncRefusal {
    /// A listing that is not a real folder ([`is_non_folder_listing`]: a synthetic view, a section
    /// heading, a synthetic root, the Recycle Bin). A Shell location that is not a file system
    /// (This PC, etc., #2298), which the predicate also includes, is returned earlier as
    /// [`Self::ShellLocation`] and so never gets here.
    NonFolderListing,
    /// A Shell namespace (This PC, Control Panel, a `shell:` location). `ShellFileSystem` has
    /// neither `open_read` nor `as_writable`, so copying always fails while only the mirror's
    /// deletion takes effect on the sync target. The same goes for something that resolves to a
    /// real folder like `shell:SendTo` — a listing that goes through the Shell can be neither read
    /// nor written. It is refused on the sync target's side too — without `as_writable` neither
    /// copying nor deleting takes effect, and it would only scan and show a plan that cannot be
    /// executed in the preview (do not loosen this to a one-sided guard on the grounds that "it
    /// merely cannot be written and is harmless"). Making a `shell:` location that resolves to a
    /// real folder syncable belongs to the normalization at navigation (#2299) and is not done
    /// here.
    ShellLocation,
    /// The sync target's (right) file system is not writable (`as_writable()` is `None`, #2733).
    /// Mainly inside an archive such as ISO or tar, and inside a nested archive, but a tab restored
    /// while not signed in or not connected (`UnresolvedFileSystem`) and directly under `\\HOST`
    /// (`ServerShareFileSystem`) also return `None`. **They are grouped into this one regardless of
    /// why it cannot be written** (the wording does not flatly say "Read-only" either).
    ///
    /// The sync is an operation whose write destination is the right side, so the default plan (→
    /// for every row, and for a mirror also deleting on the right) cannot be executed. A per-row ←
    /// (#1383) alone would only read the right side, but to import from the right one can make the
    /// right the active pane and the sync source, so it is refused at the entry instead of blocking
    /// row by row in the preview. The sync source (left) is only read, so it is not refused — the ←
    /// that would make the left the write destination is blocked in the preview (#1383,
    /// `source_writable`).
    TargetNotWritable,
}

impl SyncRefusal {
    fn message(self) -> String {
        match self {
            Self::NonFolderListing => crate::fl!("toast-sync-synthetic-view"),
            Self::ShellLocation => crate::fl!("toast-sync-shell-location"),
            Self::TargetNotWritable => crate::fl!("toast-sync-target-not-writable"),
        }
    }
}

/// Returns the reason if the listing cannot be set on either side, or the location cannot be the
/// sync target.
///
/// The sync refuses a Shell namespace **across the board** (including `shell:SendTo`, which
/// resolves to a real folder). [`is_non_folder_listing`], shared with the comparison mark and the
/// bulk apply, includes only the Shell locations that are not file systems (This PC, Control Panel)
/// (#2298), so the Shell check is looked at **first**, to keep the Shell wording for This PC as
/// well (looking at the predicate first would turn only This PC into the listing wording). The
/// Recycle Bin is a Shell location, but it is excluded from the Shell check so as to keep the
/// listing wording.
///
/// Writability (`target_writable`, #2733) is looked at **last**. The file systems of the Shell,
/// section headings and tag aggregation also have `as_writable()` as `None`, so looking at it first
/// would turn their wording into "can't be written". A search result (`search://`) has
/// `as_writable()` delegate to the base file system and return true, so the only way to refuse it
/// is the listing check.
fn sync_refusal(
    source: &VirtualPath,
    target: &VirtualPath,
    target_writable: bool,
) -> Option<SyncRefusal> {
    let shell_location = |p: &VirtualPath| p.is_shell() && !p.is_recycle_bin();
    if shell_location(source) || shell_location(target) {
        return Some(SyncRefusal::ShellLocation);
    }
    if is_non_folder_listing(source) || is_non_folder_listing(target) {
        return Some(SyncRefusal::NonFolderListing);
    }
    if !target_writable {
        return Some(SyncRefusal::TargetNotWritable);
    }
    None
}

pub struct FolderSyncController;

impl FolderSyncController {
    /// The body of `IDM_FOLDER_SYNC`. Submits the scan jobs for the left and right sides.
    ///
    /// If it is not the dual-pane view, it notifies with a toast and does nothing (there is no sync
    /// counterpart). No dialog is shown at this stage (the preview comes after the scan completes),
    /// so no parent window is needed.
    pub fn start(state: &mut WindowState) {
        if state.ui.pane_manager.panes.len() < 2 {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-sync-needs-dual")));
            }
            return;
        }
        let active_index = state.ui.pane_manager.active_pane_index();
        let other_index = if active_index == 0 { 1 } else { 0 };
        let source = &state.ui.pane_manager.panes[active_index];
        let target = &state.ui.pane_manager.panes[other_index];

        // A listing that is not a real folder (a synthetic view `search://` / `tag://{id}`, a
        // section heading such as `pinned://`, a synthetic root, the Recycle Bin —
        // `is_non_folder_listing`) and a Shell namespace (This PC, Control Panel, a `shell:`
        // location) cannot be set on either side (#2256 / #2289 / #2297; see [`sync_refusal`] for
        // details).
        //
        // If the counterpart is a search view, `target_root` becomes `search://…`, "only on the
        // right" entries pile up in the scan result, and it can proceed as far as the mirror's
        // deletion side (execution deletes first). When the sync source is a search view, the
        // relative paths the scan derives are only relative to the order of the search results and
        // have no meaning as the tree structure of the mirror destination. When the sync source is
        // a section heading, the items under it cannot be enumerated with the same file system, so
        // copying always fails while only the mirror's deletion takes effect on the sync target
        // (measured with `pinned://`). The menu is always enabled, so merely searching on one side
        // gets here.
        //
        // A sync target file system that cannot be written (inside a read-only archive, etc.) is
        // also refused before the scan (#2733). Without that, it would proceed to the scan and the
        // preview, and the default plan would fail only once executed (see
        // [`SyncRefusal::TargetNotWritable`] for details).
        if let Some(refusal) = sync_refusal(
            source.get_current_path(),
            target.get_current_path(),
            target.get_current_fs().as_writable().is_some(),
        ) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(refusal.message()));
            }
            return;
        }

        // A combination that is the same location or nested does not even start the scan. A mirror
        // deletes the items that exist "only on the right", so if the target is the source's
        // parent it would **send the sync source itself to the Recycle Bin** (execution deletes
        // first). The check is meaningful only for the same file system (with different file
        // systems, even identical paths are different locations).
        //
        // Each part of the paths is compared by the rule of its own folder (#3397), so `dir` and
        // `DIR` in a case-sensitive folder are two places. Both sides are the same file system, so
        // its answer holds for both. This runs on the UI thread: the local file system answers
        // for a network folder without touching it, and only the links on the local volumes are
        // read to tell whether a folder leads to the network.
        let source_fs = source.get_current_fs();
        let target_fs = target.get_current_fs();
        if is_same_filesystem(source_fs.as_ref(), target_fs.as_ref())
            && paths_overlap(
                source.get_current_path(),
                target.get_current_path(),
                |dir: &Path| folder_name_rule(source_fs.as_ref(), dir),
                same_as_windows,
            )
        {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!("toast-sync-overlapping")));
            }
            return;
        }

        // The tolerance is taken from **the same window as the comparison mark** (#1485). Reading
        // it separately here would make the same 2 folders look like they have different
        // differences in the mark and in the sync preview. It is read once, and the same value is
        // distributed to both the scan and the execution.
        let tolerance =
            super::folder_compare_controller::FolderCompareController::timestamp_tolerance(state);

        let pending = PendingSync {
            collected: Arc::new(Mutex::new(SyncScan::default())),
            source_root: source.get_current_path().clone(),
            target_root: target.get_current_path().clone(),
            source_fs: source.get_current_fs(),
            target_fs: target.get_current_fs(),
            timestamp_tolerance: tolerance,
            overrides: SyncOverrides::default(),
        };
        Self::submit_scan(state, pending);
    }

    /// Submits the scan job and ties `pending` to the JobId so that it can be looked up on
    /// completion.
    ///
    /// The merge point of the first scan ([`Self::start`]) and the rescan caused by toggling
    /// "Compare content (rescans)" ([`Self::open_preview`]). Whether to read the contents is taken
    /// from **the current session's choice** (`sync_options`) — a rescan writes the new choice
    /// there before calling. The origin, file systems and tolerance use as they are the values at
    /// submission that `pending` holds (re-reading the panes on a rescan would synchronize a pane
    /// that was moved in the meantime).
    fn submit_scan(state: &mut WindowState, pending: PendingSync) {
        let compare_content = state
            .ui
            .ui_components
            .sync_options
            .unwrap_or_default()
            .compare_content;
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-sync-scan")));
        let collected = pending.collected.clone();
        let source_root = pending.source_root.clone();
        let target_root = pending.target_root.clone();
        let source_fs = pending.source_fs.clone();
        let target_fs = pending.target_fs.clone();
        let tolerance = pending.timestamp_tolerance;
        // `pending` has to be tied to the JobId that gets assigned, so carry what was submitted out
        // of the closure. No Undo context is registered (a sync mixes copies and deletions and
        // cannot be reverted in one step).
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_sync_scan(
                source_root,
                target_root,
                source_fs,
                target_fs,
                collected,
                tolerance,
                compare_content,
            );
            submitted = Some(id);
            Some(id)
        });
        if let Some(id) = submitted {
            state.ui.pending_folder_sync.insert(id, pending);
        }
    }

    /// Whether the scan result may end with the "No differences found" toast without opening the
    /// preview.
    ///
    /// Showing the preview for zero differences would be an operation that merely closes an empty
    /// list, so as a rule it returns with a toast. But if any of the following applies, the preview
    /// is opened even when empty (the execute button stays disabled since there is nothing to
    /// execute).
    ///
    /// - **There is a folder that could not be read** (#940). The result is incomplete by the
    ///   branches that could not be scanned, and "No differences found" would mislead into thinking
    ///   it is already synchronized.
    /// - **There is a file whose contents could not be read** (#1383). A pair with the same date
    ///   and size whose contents could not be compared drops out of the list, so unless the count
    ///   is shown in the summary it looks as if the match had been confirmed.
    /// - **The contents were not compared** (#1383). A file with the same date and size but only
    ///   different contents does not appear as a difference without the content comparison. The
    ///   "Compare content (rescans)" checkbox exists only in the preview, so closing here would
    ///   remove the entry point for starting that comparison.
    /// - **There is a link excluded from the sync targets** (#2732). A junction on the right that
    ///   is paired with a real folder on the left is not descended into and no row is shown for it,
    ///   so unless the count is shown in the summary it looks as if the whole contents of the left
    ///   had already been synchronized.
    fn closes_with_toast(scan: &SyncScan) -> bool {
        scan.entries.is_empty()
            && scan.unreadable == 0
            && scan.unreadable_files == 0
            && scan.skipped_links == 0
            && scan.compared_content
    }

    /// On the completion of the scan job (#940), posts the preview of the differences.
    ///
    /// The caller (`FileOperationController`) invokes it after closing the progress dialog. If it
    /// were called before closing, the preview would overlap the scan's progress dialog.
    ///
    /// **It posts here instead of opening** (#1942). The caller holds `&mut WindowState`, and the
    /// preview's modal loop would overlap that borrow — merely removing `&mut WindowState` from the
    /// arguments does not close it, so the place that opens it has been moved as a whole to
    /// [`Self::open_preview`]. The scan result is fixed at the time of completion, so `pending` is
    /// carried along as it is.
    pub fn on_scan_complete(window: HWND, pending: PendingSync) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::SyncPreview {
                pending: Box::new(pending),
            }),
        );
    }

    /// Opens the sync preview and, if approved, submits the execution (the delivery target of
    /// [`ModalDialogKind::SyncPreview`], #1942).
    ///
    /// The borrow has 3 stages (the same shape as `popup_host`):
    /// 1. **Before opening** — take the initial mode and the font **by value** (with zero
    ///    differences, close it here).
    /// 2. **While modal** — zero borrows.
    /// 3. **After closing** — re-acquire, and submit the approved plan for execution.
    ///
    /// [`ModalDialogKind::SyncPreview`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::SyncPreview
    ///
    /// # Safety
    ///
    /// `window` must be the main window, and this must be called from the UI thread.
    pub unsafe fn open_preview(window: HWND, pending: PendingSync) {
        let scan = pending
            .collected
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        // --- 1. Before opening: take out the values needed and end the borrow ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if Self::closes_with_toast(&scan) {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!("toast-sync-no-differences")));
            }
            return;
        }
        let mode = state.ui.ui_components.sync_mode.unwrap_or_default();
        let options = state.ui.ui_components.sync_options.unwrap_or_default();
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();
        // The Virtual Trash policy the preview describes is the one the apply job runs with
        // (#3088). It is taken once, here: the settings can change while the preview is open (a
        // `SettingsChanged` from another window is handled inside the modal loop), and reading it
        // again after the modal would run "overwrite without a copy" under a preview that never
        // said so. Read here also so that no borrow of `WindowState` crosses the modal.
        let virtual_trash = state
            .services
            .job_manager
            .as_ref()
            .and_then(|m| m.virtual_trash());
        let overwrites_set_aside = virtual_trash.is_some();

        // --- 2. While modal: zero borrows of `WindowState` ---
        let outcome = dialog_service.show_sync_preview_dialog(
            window,
            SyncPreviewRequest {
                scan,
                source_path: &pending.source_root.address_bar_path(),
                target_path: &pending.target_root.address_bar_path(),
                mode,
                options,
                overrides: pending.overrides.clone(),
                // ← makes the left (the sync source) the write destination. If it is a file system
                // that cannot be written (a read-only archive, etc.), block it in the preview
                // (#1383).
                source_writable: pending.source_fs.as_writable().is_some(),
                overwrites_set_aside,
            },
            h_font,
        );

        // --- 3. After closing: re-acquire, then continue ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let plan = match outcome {
            SyncPreviewOutcome::Cancel => return,
            SyncPreviewOutcome::Rescan {
                mode,
                options,
                overrides,
            } => {
                // The toggling of "Compare content (rescans)" (#1383). Remember the choice, then
                // scan the same origin again. The collection destination is recreated (piling onto
                // the previous result would double the rows).
                state.ui.ui_components.sync_mode = Some(mode);
                state.ui.ui_components.sync_options = Some(options);
                Self::submit_scan(
                    state,
                    PendingSync {
                        collected: Arc::new(Mutex::new(SyncScan::default())),
                        overrides,
                        ..pending
                    },
                );
                return;
            }
            SyncPreviewOutcome::Execute(plan) => plan,
        };
        // The chosen mode and options are remembered within the session and become the initial
        // values for next time (the main use is synchronizing other folders in the same mode. The
        // same treatment as the comparison criteria of #861; they are not persisted to config).
        state.ui.ui_components.sync_mode = Some(plan.mode);
        state.ui.ui_components.sync_options = Some(plan.options);

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("progress-operation-sync-apply")));
        // **The sync does not go through the transfer merge point
        // (`submit_transfer_with_policy`). A permanent exception** (#1916).
        //
        // The reason it cannot be folded in is that what is executed does not reduce to `(sources,
        // dest)`. The plan is "groups of copies split per destination + the mirror's group of
        // deletions", and moreover the order of **running the deletions first** is meaningful (if
        // the order were reversed in a replacement of a different kind, the deletion would carry
        // off the file just placed; `SyncApplyJob::execute`). The merge point can only express a
        // transfer with a single destination, so folding in would require splitting into N jobs,
        // which breaks the overall progress, cancel and the order guarantee all at once.
        //
        // Not stacking the pre-operation confirmation (#1484) on top is also decided here. Before
        // executing, the sync **shows all the differences in a list and obtains approval** — a
        // stronger confirmation than "Copy N items?", and stacking would make the same question
        // appear twice (the same treatment as regarding the destination input dialog of
        // extract / compress as a substitute for the confirmation).
        //
        // **What is permanent is the exception to going through the merge point; the individual
        // gatekeepers are judged one by one.** Those already decided:
        //
        // - **Unattended mode (#1448) does not apply.** `SyncApplyJob::copy_differences` does not
        //   hand the unattended policy to the resolver for unexpected conflicts
        //   (`ConflictResolver::for_policy(.., None, ..)`). An approved overwrite is not asked
        //   about, so the only question left is "a conflict that was not in the preview".
        // - **No completion list (#1904) is built.** The sync shows its result in its own preview
        //   (it does not pass display names to `cross_fs_copy_items` in `jobs.rs`). Items left out
        //   because their name cannot be placed at the destination are named instead in the
        //   partial failure the sync ends with (`AppError::ItemsNotSynced`, #3234).
        //
        // **To whoever adds the next gatekeeper to the merge point**: decide whether this route
        // needs it too, and if you decide it does not, add the reason here in the form above. The
        // list of routes that do not pass through the merge point, and the tests that bind it, are
        // in the comment at the top of the body of `submit_transfer_with_policy` and in
        // `tests/transfer_convergence_test.rs`.
        FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_sync_apply(
                plan,
                pending.source_fs,
                pending.target_fs,
                Some(window.into()),
                pending.timestamp_tolerance,
                // The policy the preview was shown with, not a fresh read (see above).
                virtual_trash,
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::navigator::{NavCommit, NavKind};
    use crate::domain::virtual_path::SearchQuery;
    use crate::infrastructure::search_filesystem::SearchFileSystem;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state_with_fs, push_second_pane,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// Prepares 2 panes and replaces `state.services.job_manager` with a real one. Whether a scan
    /// job was submitted is observed by the registration of [`PendingSync`], so if `job_manager`
    /// stayed `None`, which `with_job_manager_history` passes straight through, "refused by the
    /// guard" could not be told apart from "nothing happened because there is no job_manager".
    fn dual_pane_state() -> WindowState {
        let base = Arc::new(MockFileSystem::new(vec!["C:\\a", "C:\\b"]));
        let mut state = create_test_state_with_fs(base);
        push_second_pane(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        state
    }

    /// Advances the current location of the given pane to a search results location (a synthetic
    /// view).
    fn navigate_pane_to_search(state: &mut WindowState, pane_index: usize) {
        let base_fs = state.services.file_system.clone();
        let query = SearchQuery::new("a");
        let search_fs = Arc::new(SearchFileSystem::new(
            base_fs,
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            query.clone(),
        ));
        state.ui.pane_manager.panes[pane_index]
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
    }

    /// Control experiment: with ordinary 2 panes that involve no synthetic view (different
    /// folders), a scan job is submitted and registered in `pending_folder_sync`. The baseline for
    /// measuring the guard's effect.
    #[test]
    fn sync_starts_scan_when_neither_side_is_a_synthetic_view() {
        let mut state = dual_pane_state();
        // Move both panes to sibling folders (`C:\a` / `C:\b`) so that the combination does not
        // trip the overlap check (if one stays at `C:\`, it becomes an ancestor of the other and
        // they overlap).
        for (index, dir) in [(0usize, "C:\\a"), (1usize, "C:\\b")] {
            state.ui.pane_manager.panes[index]
                .active_tab_mut()
                .navigator
                .begin_navigation(NavCommit {
                    path: VirtualPath::from_physical(PathBuf::from(dir)),
                    fs: state.services.file_system.clone(),
                    kind: NavKind::Push,
                    target_name: None,
                });
        }

        FolderSyncController::start(&mut state);

        assert_eq!(
            state.ui.pending_folder_sync.len(),
            1,
            "a scan job should be submitted when no synthetic view is involved"
        );
    }

    /// `dir` and `DIR` in a case-sensitive folder are two folders, and the sync starts (#3397).
    /// The control: where the folder does not distinguish case they are one folder, and the
    /// overlap check refuses them.
    #[test]
    fn sync_starts_for_case_variants_in_a_case_sensitive_folder() {
        for (sensitive, expected) in [(true, true), (false, false)] {
            let rule = if sensitive {
                NameEquivalence::Exact
            } else {
                NameEquivalence::IgnoreCase
            };
            assert_eq!(
                sync_starts_between("C:\\cs", rule, "C:\\cs\\dir", "C:\\cs\\DIR"),
                expected,
                "case-sensitive folder: {sensitive}"
            );
        }
    }

    /// In an ordinary local folder Windows decides (#3397): `K` U+212A and `k` are two folders and
    /// the sync starts, the final sigma (`ΟΔΟΣ` and `οδοσ`) is one folder and it is refused. On a
    /// network share, whose rule cannot be read, `K` and `k` are refused as one place (the owner's
    /// decision): a server may take them for one name, and the mirror would delete the source.
    #[test]
    fn sync_overlap_asks_windows_locally_and_folds_on_a_share() {
        let ordinary = NameEquivalence::IgnoreCaseAsWindows;
        assert!(sync_starts_between(
            "C:\\w",
            ordinary,
            "C:\\w\\\u{212A}",
            "C:\\w\\k"
        ));
        assert!(!sync_starts_between(
            "C:\\w",
            ordinary,
            "C:\\w\\\u{39F}\u{394}\u{39F}\u{3A3}",
            "C:\\w\\\u{3BF}\u{3B4}\u{3BF}\u{3C3}\\sub",
        ));
        assert!(!sync_starts_between(
            "\\\\nas\\x",
            ordinary,
            "\\\\nas\\x\\\u{212A}\\sub",
            "\\\\nas\\x\\k",
        ));
        // The control: two names apart on the share still start.
        assert!(sync_starts_between(
            "\\\\nas\\x",
            ordinary,
            "\\\\nas\\x\\a",
            "\\\\nas\\x\\b"
        ));
    }

    /// Whether the sync from `left` to `right` submits a scan, when the folder `parent` that holds
    /// both has `rule`.
    fn sync_starts_between(parent: &str, rule: NameEquivalence, left: &str, right: &str) -> bool {
        let base = Arc::new(MockFileSystem::new(vec![parent, left, right]));
        base.set_name_equivalence_in(PathBuf::from(parent), rule);
        let mut state = create_test_state_with_fs(base);
        push_second_pane(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        for (index, dir) in [(0usize, left), (1usize, right)] {
            state.ui.pane_manager.panes[index]
                .active_tab_mut()
                .navigator
                .begin_navigation(NavCommit {
                    path: VirtualPath::from_physical(PathBuf::from(dir)),
                    fs: state.services.file_system.clone(),
                    kind: NavKind::Push,
                    target_name: None,
                });
        }

        FolderSyncController::start(&mut state);

        !state.ui.pending_folder_sync.is_empty()
    }

    /// If the current location of the counterpart pane (the opposite pane) is search results, no
    /// scan job is submitted and it is refused (#2256).
    #[test]
    fn sync_refuses_a_synthetic_view_on_either_side() {
        // (a) The counterpart pane (the opposite pane) is search results
        let mut state = dual_pane_state();
        navigate_pane_to_search(&mut state, 1);
        FolderSyncController::start(&mut state);
        assert!(
            state.ui.pending_folder_sync.is_empty(),
            "no scan job may be submitted when the counterpart pane is search results"
        );

        // (b) The own pane (the active pane) is search results
        let mut state = dual_pane_state();
        navigate_pane_to_search(&mut state, 0);
        FolderSyncController::start(&mut state);
        assert!(
            state.ui.pending_folder_sync.is_empty(),
            "no scan job may be submitted when the own pane is search results"
        );
    }

    /// No scan job is submitted and it is refused wherever a section heading (`pinned://` /
    /// `drives://`) sits (#2289). When the sync source was the Pinned listing, the items under it
    /// could not be enumerated and copying always failed, while only the mirror's deletion took
    /// effect on the sync target. The other side is a real folder (`C:\b`), so what refused it was
    /// this guard, not the overlap check. The control is
    /// `sync_starts_scan_when_neither_side_is_a_synthetic_view`.
    #[test]
    fn sync_refuses_a_section_listing_on_either_side() {
        for section in [
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
            crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
        ] {
            for section_pane in [0usize, 1usize] {
                let mut state = dual_pane_state();
                for index in [0usize, 1usize] {
                    let dir = if index == section_pane {
                        section
                    } else {
                        "C:\\b"
                    };
                    state.ui.pane_manager.panes[index]
                        .active_tab_mut()
                        .navigator
                        .begin_navigation(NavCommit {
                            path: VirtualPath::from_physical(PathBuf::from(dir)),
                            fs: state.services.file_system.clone(),
                            kind: NavKind::Push,
                            target_name: None,
                        });
                }

                FolderSyncController::start(&mut state);

                assert!(
                    state.ui.pending_folder_sync.is_empty(),
                    "no scan job may be submitted when {section} is in pane {section_pane}"
                );
            }
        }
    }

    /// No scan job is submitted and it is refused wherever a Shell namespace (This PC, a `shell:`
    /// location) sits (#2297). `ShellFileSystem` can be neither read nor written, so something that
    /// resolves to a real folder (`shell:SendTo`) is treated the same.
    #[test]
    fn sync_refuses_a_shell_location_on_either_side() {
        let this_pc = VirtualPath::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
        let send_to = VirtualPath::from_string("shell:SendTo");
        assert!(
            send_to.is_shell(),
            "shell:SendTo should be treated as a Shell namespace even though it resolves to a folder"
        );

        for shell_path in [this_pc, send_to] {
            for shell_pane in [0usize, 1usize] {
                let mut state = dual_pane_state();
                for index in [0usize, 1usize] {
                    let fs = state.services.file_system.clone();
                    let path = if index == shell_pane {
                        shell_path.clone()
                    } else {
                        VirtualPath::from_physical(PathBuf::from("C:\\b"))
                    };
                    state.ui.pane_manager.panes[index]
                        .active_tab_mut()
                        .navigator
                        .begin_navigation(NavCommit {
                            path,
                            fs,
                            kind: NavKind::Push,
                            target_name: None,
                        });
                }

                FolderSyncController::start(&mut state);

                assert!(
                    state.ui.pending_folder_sync.is_empty(),
                    "no scan job may be submitted when {shell_path:?} is in pane {shell_pane}"
                );
            }
        }
    }

    /// `sync_refusal` returns the Shell and the Recycle Bin with separate reasons (i.e. separate
    /// wording) (#2297). It detects a swap of the order of the checks or a mix-up of the keys.
    #[test]
    fn sync_refusal_names_the_shell_toast_but_keeps_the_recycle_bin_on_the_listing_toast() {
        let this_pc = VirtualPath::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string());
        let send_to = VirtualPath::from_string("shell:SendTo");
        assert!(send_to.is_shell());
        let recycle_bin =
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string());
        assert!(recycle_bin.is_recycle_bin());
        let a = VirtualPath::from_physical(PathBuf::from("C:\\a"));
        let b = VirtualPath::from_physical(PathBuf::from("C:\\b"));

        // The sync target's writability is looked at after the Shell / listing checks (#2733). The
        // Shell's file system also has `as_writable()` as `None`, so confirm with both values that
        // passing false does not change the reason.
        for target_writable in [true, false] {
            for shell_path in [&this_pc, &send_to] {
                assert_eq!(
                    sync_refusal(shell_path, &b, target_writable),
                    Some(SyncRefusal::ShellLocation)
                );
                assert_eq!(
                    sync_refusal(&a, shell_path, target_writable),
                    Some(SyncRefusal::ShellLocation)
                );
            }

            assert_eq!(
                sync_refusal(&recycle_bin, &b, target_writable),
                Some(SyncRefusal::NonFolderListing)
            );
            assert_eq!(
                sync_refusal(&a, &recycle_bin, target_writable),
                Some(SyncRefusal::NonFolderListing)
            );
        }

        assert_eq!(sync_refusal(&a, &b, true), None);
        assert_eq!(
            sync_refusal(&a, &b, false),
            Some(SyncRefusal::TargetNotWritable)
        );
    }

    /// Advances the current location of the given pane to `dir` on a file system that cannot be
    /// written ([`MockReadOnlyFs`]).
    ///
    /// [`MockReadOnlyFs`]: crate::tests::mocks::MockReadOnlyFs
    fn navigate_pane_to_read_only(state: &mut WindowState, pane_index: usize, dir: &str) {
        let fs: Arc<dyn FileSystem> = Arc::new(crate::tests::mocks::MockReadOnlyFs(
            MockFileSystem::new(vec!["C:\\a", "C:\\b"]),
        ));
        assert!(fs.as_writable().is_none());
        state.ui.pane_manager.panes[pane_index]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::from_physical(PathBuf::from(dir)),
                fs,
                kind: NavKind::Push,
                target_name: None,
            });
    }

    /// If the sync target (the opposite pane) is a file system that cannot be written, no scan job
    /// is submitted and it is refused (#2733). As a control, when only the sync source (the active
    /// pane) cannot be written, it proceeds to the scan — the sync source is only read, and the ←
    /// that would make the left the write destination is blocked in the preview (#1383). Without
    /// the control, even an overly loose check "refuse if a file system that cannot be written is
    /// on either side" would pass.
    #[test]
    fn sync_refuses_a_read_only_target_but_not_a_read_only_source() {
        // (a) The sync target cannot be written → refused
        let mut state = dual_pane_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::from_physical(PathBuf::from("C:\\a")),
                fs: state.services.file_system.clone(),
                kind: NavKind::Push,
                target_name: None,
            });
        navigate_pane_to_read_only(&mut state, 1, "C:\\b");
        FolderSyncController::start(&mut state);
        assert!(
            state.ui.pending_folder_sync.is_empty(),
            "no scan job may be submitted when the sync target cannot be written"
        );
        // Confirm that what refused it was the writability, not another guard (such as the overlap
        // check), by the reason derived from the state of the same panes.
        let (left, right) = (
            &state.ui.pane_manager.panes[0],
            &state.ui.pane_manager.panes[1],
        );
        assert_eq!(
            sync_refusal(
                left.get_current_path(),
                right.get_current_path(),
                right.get_current_fs().as_writable().is_some(),
            ),
            Some(SyncRefusal::TargetNotWritable)
        );

        // (b) Only the sync source cannot be written → scans
        let mut state = dual_pane_state();
        navigate_pane_to_read_only(&mut state, 0, "C:\\a");
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .navigator
            .begin_navigation(NavCommit {
                path: VirtualPath::from_physical(PathBuf::from("C:\\b")),
                fs: state.services.file_system.clone(),
                kind: NavKind::Push,
                target_name: None,
            });
        FolderSyncController::start(&mut state);
        assert_eq!(
            state.ui.pending_folder_sync.len(),
            1,
            "a scan job should be submitted when only the sync source cannot be written"
        );
    }
}
