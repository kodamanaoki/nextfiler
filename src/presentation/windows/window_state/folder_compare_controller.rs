//! The command body of the folder comparison mark (#861).
//!
//! Matches the list of the active pane against the opposite pane and marks, all at once, the rows
//! that fall under the differences chosen in the criteria dialog. After the marking, the existing
//! copy / move / delete can be used as they are, so this makes a differential copy possible.
//!
//! The judgment belongs to [`folder_compare`](crate::application::folder_compare); this module is
//! only responsible for "which pane is the comparison counterpart" and "how the dialog is
//! interposed".
//!
//! Only when "Files with identical contents (reads files)" (#1349) is chosen does it involve
//! reading, so the same-name, same-size pairs are submitted to `ContentCompareJob` and the flow
//! returns, continuing on the completion notification (`op_type = COMPARE_CONTENT`)
//! ([`FolderCompareController::on_content_compare_complete`]). The result is recorded in the index
//! and then passed through the same single marking route as the sync criteria
//! ([`FolderCompareController::apply_marks`]).

use super::{FileOperationController, OpLabel, StatusUiController, WindowState, popup_host};
use crate::application::folder_compare::{
    CompareCriteria, ContentComparePair, ContentCompareResult, FolderIndex,
};
use crate::application::roles_updater::ViewId;
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileType, NameEquivalence};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::service::DialogService;
use crate::presentation::utils::is_non_folder_listing;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

pub struct FolderCompareController;

/// The information looked up on the completion of the content comparison job (#1349).
///
/// The marking is the result of comparing **the 2 listings at the time of submission**, so this
/// holds the material that points to both listings and checks them on completion
/// ([`ShownListing`]).
///
/// - If the own pane has moved to another folder, the marks would land on a different thing with
///   the same name.
/// - Even if only the opposite pane has moved, `index` (and the contents compared against) belong
///   to the old folder and differ from the counterpart now on screen. The operation compares the
///   two panes, so nothing is marked when either of them has changed.
pub struct PendingCompareMark {
    /// Where the job collects its results (the real paths on the own pane's side whose contents
    /// matched, and the number of pairs that could not be read).
    pub collected: Arc<Mutex<ContentCompareResult>>,
    /// The index folded from the opposite pane. On completion the matching rows are recorded in it
    /// before it is used for the marking.
    pub index: FolderIndex,
    pub criteria: CompareCriteria,
    /// The listing of the side to be marked (the own pane), as it was when the pairs were
    /// collected.
    pub own: ShownListing,
    /// The listing of the comparison counterpart (the opposite pane), as it was when the index was
    /// folded.
    pub other: ShownListing,
}

/// The identity of the listing a pane was showing at some point in time (#1349).
///
/// It is judged by the pair of the tab's `view_id` and the path. Switching tabs changes the
/// `view_id`, and moving to another folder in the same tab changes the path.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownListing {
    pub pane: usize,
    pub view_id: ViewId,
    pub path: VirtualPath,
}

impl ShownListing {
    fn capture(state: &WindowState, pane: usize) -> Option<Self> {
        let p = state.ui.pane_manager.panes.get(pane)?;
        Some(Self {
            pane,
            view_id: p.active_tab().view_id,
            path: p.get_current_path().clone(),
        })
    }

    /// Whether the same listing is still shown in that pane.
    fn is_still_shown(&self, state: &WindowState) -> bool {
        Self::capture(state, self.pane).as_ref() == Some(self)
    }
}

/// The material gathered before the criteria dialog is opened (stage 1) (#1942).
///
/// Nothing that borrows `WindowState` goes in — [`FolderIndex`] is an independent value once
/// folded, so it can be held across the modal loop.
struct CompareRequest {
    /// The pane to be marked (the one that was active at the moment of the press).
    active_index: usize,
    /// The index folded from the opposite pane.
    index: FolderIndex,
    /// The path of the comparison counterpart shown in the dialog.
    other_path: String,
    /// The initial values of the checkboxes (the criteria chosen last time).
    initial: CompareCriteria,
    font: HFONT,
    dialog_service: Arc<dyn DialogService>,
    /// The file system that opens the opposite pane's side for the content comparison (#1349). It
    /// is taken **at the same moment as the index is folded** — the counterpart's path comes from
    /// the index, so even if a pane moves while modal, it does not disagree with the contents of
    /// the index. The own pane's file system is taken at the same moment as the pairs (rows) are
    /// collected (`start_content_compare`).
    other_fs: Arc<dyn FileSystem>,
    /// The listing of the opposite pane at the moment the index was folded. When the content
    /// comparison completes, it is checked whether the same one is still shown.
    other_listing: ShownListing,
    /// The listing of the own pane at the moment the dialog is opened. After closing, it is checked
    /// whether the same one is still shown (#2283).
    own_listing: ShownListing,
}

impl FolderCompareController {
    /// Resolves, from the settings, the tolerance within which modification times are regarded as
    /// "the same time" (#1485).
    ///
    /// **This is the one place that reads the comparison tolerance.** The marking (#861) and the
    /// folder sync (#940) go through the same [`FolderIndex`], so if only one of them read it from
    /// a different window, comparing the same two folders would disagree between the marking and
    /// the sync preview. An unset `config_repository` (tests) means the default.
    pub fn timestamp_tolerance(
        state: &WindowState,
    ) -> crate::domain::timestamp_tolerance::TimestampTolerance {
        state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load().timestamp_tolerance())
            .unwrap_or_default()
    }

    /// The entry point of `compare-mark` (`IDM_COMPARE_MARK`).
    ///
    /// The dialog is opened by posting (#1942). Opening it here would carry `&mut WindowState` into
    /// `run_modal_loop`. **No material is attached** — both the 2 panes to compare and the index
    /// can be re-acquired from `WindowState`.
    pub fn mark_differences(window: HWND) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::FolderCompare),
        );
    }

    /// Before the criteria dialog is opened (stage 1), gathers the opposite pane's index and the
    /// display material by value.
    ///
    /// If it is not the dual-pane view, it notifies with a toast and returns `None` (there is no
    /// comparison counterpart).
    fn compare_request(state: &mut WindowState) -> Option<CompareRequest> {
        if state.ui.pane_manager.panes.len() < 2 {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-compare-needs-dual"
                )));
            }
            return None;
        }
        let active_index = state.ui.pane_manager.active_pane_index();
        let other_index = if active_index == 0 { 1 } else { 0 };

        // A listing that is not a real folder (a synthetic view `search://` / `tag://{id}`, a
        // section heading such as `pinned://`, a synthetic root, a Shell namespace that is not a
        // file system such as the Recycle Bin or This PC — `is_non_folder_listing`) is compared on
        // neither side (#2283 / #2289 / #2298).
        //
        // The comparison looks up the opposite pane's counterpart by **name**. If the own pane is a
        // synthetic view, all same-named files of different folders (`x\readme.txt` and
        // `y\readme.txt`) are matched against the same single item of the opposite pane. If the
        // opposite pane is a synthetic view, same names are folded into one item in the index, the
        // last one winning. A section heading merely lines up folders located in different places,
        // so there is no point in matching its names against the names of real folders. It is
        // refused with the same predicate as the folder sync (#2256), so the targets of the two
        // are aligned.
        if is_non_folder_listing(state.ui.pane_manager.panes[active_index].get_current_path())
            || is_non_folder_listing(state.ui.pane_manager.panes[other_index].get_current_path())
        {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-compare-synthetic-view"
                )));
            }
            return None;
        }

        // Fold the opposite pane's listing into the index. The scan hands over references on the
        // model, so even a large folder does not clone every `FileItem`. The folded [`FolderIndex`]
        // does **not borrow** `WindowState`, so it can be held across the modal as it is.
        let other_pane = &state.ui.pane_manager.panes[other_index];
        let other_view = other_pane.active_tab().list_view.as_ref()?;
        // The identity rule of the name matching is the stricter of the two folders' rules
        // (following the convention of #970, the judging side does not lowercase on its own). It is
        // asked per folder because a case-sensitive attribute belongs to a single folder (#3386).
        let case =
            Self::folder_rule(state, active_index).stricter(Self::folder_rule(state, other_index));
        let mut index = FolderIndex::new(case, Self::timestamp_tolerance(state));
        // The counterpart is indexed with **all items, ignoring the filter**. If the comparison ran
        // with `*.jpg` filtered in the opposite pane, an `a.txt` that is merely hidden would be
        // absent from the index and wrongly marked as "missing in the opposite pane", and the user
        // would go on to a differential copy as it is (the own pane's side, conversely, marks only
        // the visible rows, i.e. the target of the operation stays readable from the screen).
        other_view.for_each_unfiltered_item(&mut |item| index.add(item));
        let other_listing = ShownListing::capture(state, other_index)?;
        let own_listing = ShownListing::capture(state, active_index)?;

        Some(CompareRequest {
            active_index,
            index,
            other_path: other_pane.get_current_path().address_bar_path(),
            initial: state.ui.ui_components.compare_criteria.unwrap_or_default(),
            font: state.ui.theme_state.ui_font.unwrap_or_default(),
            dialog_service: state.services.dialog_service.clone(),
            other_fs: other_pane.get_current_fs(),
            other_listing,
            own_listing,
        })
    }

    /// The name rule of the folder shown in a pane (#3386). It looks at **all items, ignoring the
    /// filter**: a hidden case variant proves that the folder distinguishes case just the same.
    /// Copying marks between the panes (#3392) and marking the same kind (#3396) use it too.
    ///
    /// This runs on the UI thread. The local file system answers for a network path without
    /// touching it, so an unresponsive NAS does not stall here.
    pub(crate) fn folder_rule(state: &WindowState, pane_index: usize) -> NameEquivalence {
        let pane = &state.ui.pane_manager.panes[pane_index];
        let mut names: Vec<String> = Vec::new();
        if let Some(view) = pane.active_tab().list_view.as_ref() {
            view.for_each_unfiltered_item(&mut |item| names.push(item.name.clone()));
        }
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        pane.get_current_fs()
            .name_equivalence_in(&pane.get_current_path().to_fs_path(), &names)
    }

    /// The body of the folder comparison mark (the delivery target of
    /// [`ModalDialogKind::FolderCompare`], #1942).
    ///
    /// The borrow is split into 3 stages, "before opening / while modal / after closing" (the
    /// same shape as `popup_host`). Canceling the dialog does not change the marks either. The
    /// assignment is additive, and the existing marks of rows that did not match are not removed
    /// (see [`ItemListController::on_mark_by_compare`]).
    ///
    /// [`ItemListController::on_mark_by_compare`]: crate::presentation::itemviews::controller::ItemListController::on_mark_by_compare
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn open_compare_dialog(window: HWND) {
        // --- 1. Before opening: take out the values needed and end the borrow ---
        let Some(request) =
            (unsafe { popup_host::state_of(window) }).and_then(Self::compare_request)
        else {
            return;
        };
        let CompareRequest {
            active_index,
            index,
            other_path,
            initial,
            font,
            dialog_service,
            other_fs,
            other_listing,
            own_listing,
        } = request;

        // --- 2. While modal: zero borrows of `WindowState` ---
        let criteria =
            dialog_service.show_folder_compare_dialog(window, &other_path, initial, font);

        // --- 3. After closing: re-acquire, then continue ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(criteria) = criteria else {
            return;
        };
        // Remember the chosen criteria as the initial values for next time (the main use is going
        // through other folders with the same criteria).
        state.ui.ui_components.compare_criteria = Some(criteria);

        // If an asynchronous pane navigation completed while modal, do not mark (#2283). The
        // judgments made before opening (not a synthetic view; the index belongs to the opposite
        // pane) concern the listings at the moment of opening: if the own pane has changed to
        // search results, the marks would land on different files of the same name, and if the
        // opposite pane has changed, marking would be done by a comparison against the old index.
        // The reason is the same as on the completion of the content comparison
        // ([`PendingCompareMark`]).
        if !(own_listing.is_still_shown(state) && other_listing.is_still_shown(state)) {
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-compare-view-changed")),
            );
            return;
        }

        // If there is even one pair to compare for "Files with identical contents (reads files)",
        // it goes to the job and the marks are applied together on completion (if the sync criteria
        // alone were applied first, the count toast would split into 2, and canceling midway would
        // leave a half-marked state). With no pairs there is nothing to read, so mark right here.
        let index = if criteria.content_equal {
            match Self::start_content_compare(
                state,
                ContentCompareStart {
                    active_index,
                    index,
                    criteria,
                    other_fs,
                    other_listing,
                },
            ) {
                Ok(()) => return,
                Err(index) => index,
            }
        } else {
            index
        };
        Self::apply_marks(state, active_index, &index, criteria, 0);
    }

    /// Collects the pairs for the content comparison (#1349) and submits the job.
    ///
    /// The pairs are those of **the rows visible in the own pane** for which the opposite pane has
    /// a file of the same name and size ([`FolderIndex::content_counterpart`]). As with the
    /// marking, rows hidden by the instant filter are not targeted — what can be skipped is not
    /// read.
    ///
    /// Once submitted it returns `Ok(())`. When there are 0 pairs, no view, or the submission
    /// failed, it returns the index (`Err(index)`) and the caller marks right there.
    fn start_content_compare(
        state: &mut WindowState,
        start: ContentCompareStart,
    ) -> Result<(), FolderIndex> {
        let ContentCompareStart {
            active_index,
            index,
            criteria,
            other_fs,
            other_listing,
        } = start;
        let Some(pane) = state.ui.pane_manager.panes.get(active_index) else {
            return Err(index);
        };
        // The own pane's file system is taken **at the same moment as the rows are collected**. If
        // the listing changed while modal, the caller has already refused (#2283), but if the
        // sources of the rows and of the file system are aligned to the same moment, there is no
        // combination in which only one is stale (rows from the new listing, file system from the
        // old folder).
        let own_fs = pane.get_current_fs();
        let tab = pane.active_tab();
        let Some(view) = tab.list_view.as_ref() else {
            return Err(index);
        };
        let mut pairs = Vec::new();
        view.for_each_item(&mut |_, _, item| {
            if let Some(other) = index.content_counterpart(item) {
                pairs.push(ContentComparePair {
                    name: item.name.clone(),
                    own_path: item.path.clone(),
                    other_path: other.path.to_path_buf(),
                    size: item.size,
                });
            }
        });
        if pairs.is_empty() {
            return Err(index);
        }
        let Some(own_listing) = ShownListing::capture(state, active_index) else {
            return Err(index);
        };

        let collected = Arc::new(Mutex::new(ContentCompareResult::default()));
        let job_collected = collected.clone();
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("op-compare-content-title")));
        // To tie the waiting information to the JobId that gets assigned, carry what was submitted
        // out of the closure (the same as the duplicate file search). No Undo context is registered
        // (it only reads and changes nothing).
        let mut submitted = None;
        FileOperationController::with_job_manager_history(state, None, |jm| {
            let id = jm.request_content_compare(pairs, own_fs, other_fs, job_collected);
            submitted = Some(id);
            Some(id)
        });
        let Some(id) = submitted else {
            return Err(index);
        };
        state.ui.pending_compare_mark.insert(
            id,
            PendingCompareMark {
                collected,
                index,
                criteria,
                own: own_listing,
                other: other_listing,
            },
        );
        Ok(())
    }

    /// On the completion of the content comparison job (#1349), records the matching pairs in the
    /// index and then marks.
    ///
    /// The caller (`FileOperationController`) invokes it after closing the progress dialog.
    ///
    /// - **Canceled**: nothing is marked (notified with a toast). If marks were applied from the
    ///   results obtained so far, the pairs not yet examined would be mixed into the "does not
    ///   match" side.
    /// - **Other failures**: the error notification is shown by the generic route, so nothing is
    ///   done here.
    /// - **The listing of either pane changed after submission** (tab, folder): nothing is marked.
    ///   The reason is in [`PendingCompareMark`].
    pub fn on_content_compare_complete(
        state: &mut WindowState,
        pending: PendingCompareMark,
        result: &Result<(), AppError>,
    ) {
        match result {
            Ok(()) => {}
            Err(AppError::OperationCancelled) => {
                Self::toast(
                    state,
                    ToastOptions::info(crate::fl!("toast-compare-cancelled")),
                );
                return;
            }
            Err(_) => return,
        }
        let PendingCompareMark {
            collected,
            mut index,
            criteria,
            own,
            other,
        } = pending;
        if !(own.is_still_shown(state) && other.is_still_shown(state)) {
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-compare-view-changed")),
            );
            return;
        }
        let outcome = std::mem::take(&mut *collected.lock().unwrap_or_else(|e| e.into_inner()));
        // Record by the row (the real path on the own pane's side). Recording by name would let the
        // judgment ride over to another row of the same name in the search results
        // (`FolderIndex::record_content_equal`).
        for own_path in &outcome.equal {
            index.record_content_equal(own_path);
        }
        Self::apply_marks(state, own.pane, &index, criteria, outcome.unreadable.len());
    }

    /// Marks the rows that match the criteria and reports the count. Both the case of the sync
    /// criteria alone and the case after the content comparison completes go through here (so the
    /// branching of the judgment is kept to a single one).
    ///
    /// `unreadable` is the number of pairs that could not be read in the content comparison. If it
    /// is not 0, it is reported in a separate toast — those were not confirmed to "not match"; they
    /// merely could not be confirmed.
    fn apply_marks(
        state: &mut WindowState,
        active_index: usize,
        index: &FolderIndex,
        criteria: CompareCriteria,
        unreadable: usize,
    ) {
        let Some(active_view) = state
            .ui
            .pane_manager
            .panes
            .get(active_index)
            .and_then(|pane| pane.active_tab().list_view.as_ref())
        else {
            return;
        };
        active_view.mark_by_compare(index, criteria);

        // When 0 rows match, the screen does not change at all and it looks as if "nothing took
        // effect", so the count is always shown.
        let mut matched = 0usize;
        active_view.for_each_item(&mut |_, _, item| {
            if item.file_type != FileType::ParentDir && index.diff_of(item).matches(criteria) {
                matched += 1;
            }
        });
        Self::toast(
            state,
            ToastOptions::info(crate::fl!("toast-compare-marked", count = matched)),
        );
        if unreadable > 0 {
            Self::toast(
                state,
                ToastOptions::warning(crate::fl!("toast-compare-unreadable", count = unreadable)),
            );
        }
        StatusUiController::update_status_bar(state);
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }
}

/// The material of [`FolderCompareController::start_content_compare`].
struct ContentCompareStart {
    active_index: usize,
    index: FolderIndex,
    criteria: CompareCriteria,
    other_fs: Arc<dyn FileSystem>,
    other_listing: ShownListing,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::{AppConfig, FileOperationsConfig};
    use crate::domain::timestamp_tolerance::TimestampTolerance;
    use crate::presentation::windows::window_state::pane_test_support::{
        FixedConfigStore, create_test_state,
    };
    use std::sync::Arc;

    fn state_with_tolerance(secs: Option<u32>) -> WindowState {
        let mut state = create_test_state();
        state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: None,
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: None,
                timestamp_tolerance_secs: secs,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        })));
        state
    }

    /// The comparison tolerance is resolved from the settings and comes out at this window
    /// (#1485).
    ///
    /// **Measure with a non-default value** — measuring with the default (2 seconds) would pass
    /// green even for an implementation that returns `Default::default()` without reading the
    /// settings. The marking (#861) and the sync (#940) both read this one place, so if it does not
    /// reach the settings, both silently run on the default.
    #[test]
    fn the_tolerance_comes_from_the_config() {
        assert_eq!(
            FolderCompareController::timestamp_tolerance(&state_with_tolerance(Some(0))),
            TimestampTolerance::STRICT
        );
        assert_eq!(
            FolderCompareController::timestamp_tolerance(&state_with_tolerance(Some(3600))),
            TimestampTolerance::from_secs(3600)
        );
        // Unset means the default.
        assert_eq!(
            FolderCompareController::timestamp_tolerance(&state_with_tolerance(None)),
            TimestampTolerance::default()
        );
    }

    /// It also runs on the default without a `config_repository` (tests, headless).
    #[test]
    fn a_state_without_a_config_repository_falls_back_to_the_default() {
        let state = create_test_state();
        assert!(state.services.config_repository.is_none());
        assert_eq!(
            FolderCompareController::timestamp_tolerance(&state),
            TimestampTolerance::default()
        );
    }

    /// Two panes on `C:\l` / `C:\r`; the right one holds `right`.
    fn compare_state(
        left: &[&str],
        right: &[&str],
        fs: Arc<crate::tests::mocks::MockFileSystem>,
    ) -> WindowState {
        use crate::application::item_model::FileItemModel;
        use crate::domain::file_system::FileItem;
        use crate::presentation::components::specs::ListViewOperation;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state_with_fs, push_second_pane,
        };
        use crate::tests::mocks::ui_mock::MockListView;
        let mut state = create_test_state_with_fs(fs);
        push_second_pane(&mut state);
        for (pane, dir, names) in [(0, r"C:\l", left), (1, r"C:\r", right)] {
            let items = names
                .iter()
                .map(|n| {
                    FileItem::new(
                        n.to_string(),
                        std::path::Path::new(dir).join(n),
                        FileType::File,
                        1,
                        None,
                        0,
                    )
                })
                .collect();
            let view = Box::new(MockListView::new());
            view.set_model(Box::new(FileItemModel::new(items)));
            let tab = state.ui.pane_manager.panes[pane].active_tab_mut();
            tab.list_view = Some(view);
            tab.navigator
                .set_current_path_for_test(VirtualPath::from_physical(dir.into()));
        }
        state
    }

    /// The name of the item in the right pane that `name` is matched with.
    fn matched(state: &mut WindowState, name: &str) -> Option<String> {
        let request = FolderCompareController::compare_request(state).expect("comparable panes");
        request
            .index
            .counterpart_of(name)
            .map(|c| c.name.to_string())
    }

    /// The comparison decides the name rule per folder (#3386).
    ///
    /// Fails when: the rule is taken from the whole file system (`a.txt` is matched with an
    /// unrelated `A.txt`), only one of the panes is asked, or an ordinary folder stops folding.
    #[test]
    fn compare_tells_case_variants_apart_in_a_case_sensitive_folder() {
        use crate::tests::mocks::MockFileSystem;
        for (sensitive, expected) in [
            (None, Some("A.txt".to_string())),
            (Some(r"C:\l"), None),
            (Some(r"C:\r"), None),
        ] {
            let fs = Arc::new(MockFileSystem::new(vec![]));
            if let Some(dir) = sensitive {
                fs.set_name_equivalence_in(dir.into(), NameEquivalence::Exact);
            }
            let mut state = compare_state(&["a.txt"], &["A.txt"], fs);
            assert_eq!(matched(&mut state, "a.txt"), expected, "{sensitive:?}");
            assert_eq!(matched(&mut state, "A.txt"), Some("A.txt".to_string()));
        }
    }

    /// Where the attribute cannot be read, a listing with both spellings decides (#3386).
    ///
    /// Fails when: the listing is not looked at, so one of the two hides the other in the index.
    #[test]
    fn compare_takes_both_spellings_in_the_listing_as_evidence() {
        use crate::tests::mocks::MockFileSystem;
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let mut state = compare_state(&["x.txt"], &["A.txt", "a.txt"], fs);
        assert_eq!(matched(&mut state, "A.txt"), Some("A.txt".to_string()));
        assert_eq!(matched(&mut state, "a.txt"), Some("a.txt".to_string()));
    }
}
