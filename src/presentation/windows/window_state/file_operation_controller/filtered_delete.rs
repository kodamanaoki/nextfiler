//! The command body of filtered delete (#2240).
//!
//! It picks a saved filter (`[[saved_filters]]`), collects only the matching files under a
//! folder while keeping the hierarchy, and targets directly selected files only when they match
//! too — the collection rules are the same as
//! [`FileOperationController::selection_transfer_sources_filtered_with_tag_keys`] (filtered
//! copy / move, #1451). It submits a scan job (`FilteredDeleteScanJob`, read-only) that fixes the
//! number of targets before the confirmation, then, after it completes, shows the confirmation
//! dialog and submits **a send to the Recycle Bin only**. The folders themselves are never
//! deleted.
//!
//! The reasons for refusing and their wording are shared with
//! [`super::operations::filtered_refusal_message`] (the same rule regardless of the verb).

use super::FileOperationController;
use super::operations::filtered_refusal_message;
use crate::application::job_manager::FilteredDeleteScan;
use crate::application::job_manager::JobId;
use crate::domain::file_system::{RelativeLocation, TransferPlacement, TransferSource};
use crate::presentation::windows::main_window::app_message::ModalDialogKind;
use crate::presentation::windows::window_state::FocusedPane;
use crate::presentation::windows::window_state::OpLabel;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::state::WindowState;
use windows::Win32::Foundation::HWND;

/// Information looked up when the scan job completes.
///
/// The registered name and the condition go into the heading of the confirmation dialog
/// ([`FileOperationController::on_filtered_delete_scan_complete`]).
pub struct PendingFilteredDelete {
    pub collected: std::sync::Arc<std::sync::Mutex<FilteredDeleteScan>>,
    /// The registered name of the chosen saved filter.
    pub filter_name: String,
    /// The condition expression of the chosen saved filter.
    pub query: String,
}

/// Puts the location of each row of a cross-FS aggregated listing ([`RelativeLocation::display`])
/// into `sources[i].rel_dir` as the head of the location shown on the confirmation screen.
/// `locations` must be in the same order and of the same length as `sources`.
///
/// The boundary-form path (`TransferSource::path`) is not used — on Google Drive / Box it is only
/// the trailing file ID, and the parent cannot be derived from it (PR#2242 re-review). If the
/// counts do not match, or a row has no location, nothing is put in (the confirmation screen then
/// shows the name only).
fn put_absolute_locations(sources: &mut [TransferSource], locations: &[Option<RelativeLocation>]) {
    if locations.len() != sources.len() {
        log::warn!(
            "Filtered delete: cross-FS listing rows ({}) and sources ({}) differ, so no location is set",
            locations.len(),
            sources.len()
        );
        return;
    }
    for (source, location) in sources.iter_mut().zip(locations) {
        // Drop the separator at a drive root (`C:\`) — the confirmation screen adds a `\`, so it
        // would be doubled.
        source.rel_dir = location
            .as_ref()
            .map(|r| r.display().trim_end_matches(['\\', '/']).to_string())
            .filter(|head| !head.is_empty())
            .map(|head| vec![head])
            .unwrap_or_default();
    }
}

impl FileOperationController {
    /// The entry point of `delete-filtered`. Narrows the targets by the chosen saved filter's
    /// condition `query` and submits the pre-confirmation scan job. The actual deletion is
    /// submitted after the scan completes, via the confirmation dialog
    /// ([`Self::on_filtered_delete_scan_complete`]).
    pub fn handle_delete_filtered(
        state: &mut WindowState,
        window: HWND,
        query: &str,
        filter_name: &str,
    ) {
        // If the selection is empty, return silently (the same rule as `handle_transfer_filtered`).
        if Self::selection_operation_items(state).is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // The Recycle Bin listing, pin records and synced-folder roots (a tree section row, a row
        // of the `sync://` listing) are not targets of filtered delete (the same check as
        // `handle_delete_selection`, but the wording is specific to filtered delete — it says
        // "isn't available" rather than "cannot be deleted", telling the user that it does not fall
        // back to a normal delete).
        if Self::is_recycle_bin_list_selection(state)
            || Self::pin_record_selection(state).is_some()
            || Self::synced_root_selection(state)
        {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-filtered-delete-unsupported-location"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        if let Some(message) = filtered_refusal_message(query) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &message,
            );
            LayoutController::restore_focus(state);
            return;
        }

        if Self::selection_contains_root(state) {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-root-not-deletable"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        // Resolve the placement with `KeepFolders` — a delete has no destination, but this makes
        // the location the listing carries (`FileItem::relative_dir` of a recursive search or
        // search results) get mapped into `rel_dir`. The confirmation screen lists `rel_dir\name`,
        // so same-named files in different folders can be told apart even when selected directly
        // (PR#2242 review P2). `DeleteJob` does not look at `rel_dir`.
        let cross_listing = state.ui.layout_state.last_focused_pane != FocusedPane::TreeView
            && crate::application::navigator::is_cross_fs_listing(
                state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
                    .get_current_path(),
            );
        let (mut sources, _tag_keys) = match Self::selection_transfer_sources_filtered_with_tag_keys(
            state,
            TransferPlacement::KeepFolders,
            query,
        ) {
            Ok(sources_and_keys) => sources_and_keys,
            Err(failure) => {
                Self::notify_source_resolve_failure(state, window, &failure);
                return;
            }
        };
        // A cross-FS aggregated listing (`tag://{id}` etc.) has no origin, and its placement always
        // falls to `Flat` (the location does not land in `rel_dir` — `placement_segments` discards
        // the absolute location). The **display of the absolute location** that the listing's row
        // holds (`RelativeLocation::display`, #1772; the same string as the "Location" column) is
        // put in as the head of the location, so the confirmation screen shows the full path. The
        // scan's expansion stacks `[folder name, sub…]` on top of this `rel_dir`, so the files
        // under a folder take the same form.
        //
        // The parent must not be derived from the boundary-form path (`source.path`) — on Google
        // Drive / Box the boundary form is only the trailing file ID, and the parent cannot be
        // restored (PR#2242 re-review).
        //
        // The rows are looked up again with the same function and in the same order that
        // `selection_sources_inner` used to pick the filtered sources (a cross-FS aggregated
        // listing makes the whole result `Err` if even one row cannot be resolved, so the counts
        // match too). If they do not match, it falls to the side of not putting locations in.
        if cross_listing {
            let entries = Self::pane_selection_entries_matching(state, query);
            let locations: Vec<Option<RelativeLocation>> =
                entries.into_iter().map(|(_, _, rel, _)| rel).collect();
            put_absolute_locations(&mut sources, &locations);
        }
        // `..` (`ParentDir`) is not a target (the same guard as `delete_paths_inner`).
        sources.retain(|s| s.name != "..");
        if sources.is_empty() {
            crate::presentation::error_notification::ErrorPresenter::post_message(
                window,
                &crate::fl!("error-title-default"),
                &crate::fl!("error-filtered-transfer-no-match"),
            );
            LayoutController::restore_focus(state);
            return;
        }

        if !Self::sources_writable_or_warn(state, &sources) {
            return;
        }

        let pending = PendingFilteredDelete {
            collected: std::sync::Arc::new(std::sync::Mutex::new(FilteredDeleteScan::default())),
            filter_name: filter_name.to_string(),
            query: query.to_string(),
        };
        let collected = pending.collected.clone();

        state.ui.current_op_label = Some(OpLabel::new(crate::fl!(
            "progress-operation-filtered-delete-scan"
        )));
        let mut submitted: Option<JobId> = None;
        Self::with_job_manager_history(state, None, |jm| {
            let id = jm.request_filtered_delete_scan(sources, collected);
            submitted = Some(id);
            Some(id)
        });
        if let Some(id) = submitted {
            state.ui.pending_filtered_delete.insert(id, pending);
        }
    }

    /// Checks the result when the scan job completes and, if there are targets, proceeds to the
    /// confirmation dialog.
    ///
    /// The caller (the generic route for completion notifications) calls this after it has closed
    /// the scan's progress dialog — the scan is `GenericNoRefresh` and has a progress dialog and
    /// cancellation, so showing the confirmation before that closes would overlap the progress
    /// (the same as the duplicate-file search, #879). The confirmation is **posted, not opened**
    /// (#1942).
    ///
    /// The confirmation is always shown, without looking at the delete-confirmation setting
    /// (#1484). The heading carries the condition and the number of files that will actually be
    /// deleted, as fixed by the scan.
    pub fn on_filtered_delete_scan_complete(
        state: &mut WindowState,
        window: HWND,
        pending: PendingFilteredDelete,
    ) {
        let PendingFilteredDelete {
            collected,
            filter_name,
            query,
        } = pending;
        let scan = collected.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut files = scan.files;
        files.retain(|s| s.name != "..");

        if files.is_empty() {
            if let Some(toast) = &mut state.ui.toast_manager {
                use crate::presentation::components::toast_notification::ToastOptions;
                let message = crate::fl!(
                    "toast-filtered-delete-none",
                    skipped = scan.unfinished_count
                );
                toast.show(ToastOptions::info(message));
            }
            LayoutController::restore_focus(state);
            return;
        }

        // Abnormal names that cannot be sent to the Recycle Bin (#1706) are removed before the
        // confirmation (the removed ones are reported in a toast). The count is taken after the
        // removal — so the approved number and the number actually deleted do not diverge.
        let Some(files) = Self::split_off_untrashable(window, files) else {
            LayoutController::restore_focus(state);
            return;
        };

        let names: Vec<String> = files
            .iter()
            .map(|s| {
                if s.rel_dir.is_empty() {
                    s.name.clone()
                } else {
                    format!("{}\\{}", s.rel_dir.join("\\"), s.name)
                }
            })
            .collect();

        // The condition's name is user input, so bidirectional control characters are opened up
        // (made visible) before it goes into the heading (the same reason as #1987: if the last
        // screen for confirming what will be deleted shows a registered name containing
        // `<U+202E>` without opening it, the user is made to press "Yes" while a confusing name is
        // on display).
        // The condition expression is user input too, so it is opened up the same way.
        let safe_filter_name = crate::domain::suspicious_name::display_safe(&filter_name);
        let safe_query = crate::domain::suspicious_name::display_safe(&query);
        let summary = crate::fl!(
            "confirmation-delete-filtered",
            name = safe_filter_name.as_ref(),
            query = safe_query.as_ref(),
            count = files.len(),
            skipped = scan.unfinished_count
        );

        Self::post_modal(
            window,
            ModalDialogKind::DeleteConfirm {
                sources: files,
                names,
                permanent: false,
                tag_keys: crate::application::tag_follow::TagSourceKeys::default(),
                summary: Some(summary),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::put_absolute_locations;
    use crate::domain::FileSystem;
    use crate::domain::file_system::{RelativeLocation, TransferSource};
    use crate::tests::mocks::MockFileSystem;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// Same-named files in a cross-FS aggregated listing are told apart by the row's absolute
    /// location (PR#2242 re-review).
    ///
    /// The boundary-form path on Google Drive / Box is only the trailing file ID, so deriving the
    /// location from `path.parent()` gives an empty one and two `\a.log` rows line up. Using the
    /// location display tells them apart.
    ///
    /// Fails when: the parent is derived from the boundary-form path (the location is empty for an
    /// ID-form path).
    #[test]
    fn cross_listing_rows_use_the_location_display_not_the_boundary_path() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let mut sources = TransferSource::all_from(
            vec![PathBuf::from("1AbCdEf"), PathBuf::from("C:\\a.log")],
            vec!["a.log".to_string(), "a.log".to_string()],
            &fs,
        );
        let locations = vec![
            RelativeLocation::absolute(
                "gdrive://",
                vec![Arc::from("Projects"), Arc::from("2026")],
                '/',
            ),
            // Do not double the separator at a drive root.
            RelativeLocation::absolute("C:\\", vec![], '\\'),
        ];

        put_absolute_locations(&mut sources, &locations);

        let heads: Vec<Vec<String>> = sources.iter().map(|s| s.rel_dir.clone()).collect();
        assert!(
            heads[0].len() == 1 && heads[0][0].ends_with("Projects/2026"),
            "the location display is put in even for an ID-form path: {heads:?}"
        );
        assert_eq!(heads[1], vec!["C:".to_string()]);
    }

    /// If the row counts do not match, nothing is put in (a location is never mixed up with
    /// another row's).
    #[test]
    fn mismatched_rows_leave_the_location_empty() {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let mut sources = TransferSource::all_from(
            vec![PathBuf::from("C:\\x\\a.log")],
            vec!["a.log".to_string()],
            &fs,
        );
        put_absolute_locations(&mut sources, &[]);
        assert!(sources[0].rel_dir.is_empty());
    }
}
