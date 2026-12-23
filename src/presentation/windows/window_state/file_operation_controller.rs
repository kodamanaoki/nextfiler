mod context;
mod copy_dir_tree;
mod dedicated_panic;
pub(super) mod filtered_delete;
mod folder_registration;
mod operations;
mod pin;
mod similar_sort;

/// Scan-wait information for the conditional delete (#2240). It must be visible from outside as a
/// field type of `WindowState`.
pub use filtered_delete::PendingFilteredDelete;
/// Material fixed before the dialog is opened (#1942). `AppMessage::ShowModalDialog` carries it,
/// so it must be visible from outside `operations`.
pub use operations::{
    CompressRequest, ExtractRequest, PasteFollowUp, RecycleBinShellOp, SplitRequest,
    TransferConfirmRequest,
};
/// Material carried to the auto-sort (#1368) preview. `ModalDialogKind::SimilarSort` carries it.
pub use similar_sort::SimilarSortModal;

use super::file_operation_logic::FileOperationLogic;
use super::undo_controller::UndoController;
use super::{WindowState, layout_controller::LayoutController};
use crate::application::job_manager::file_op::{self, CompletionRoute};
use crate::domain::error::AppError;
use crate::domain::file_system::ProgressInfo;
use crate::presentation::windows::file_operation_notifier::{CompletePayload, ProgressPayload};
use crate::presentation::windows::main_window::app_message::ModalDialogKind;
use crate::presentation::windows::window_state::{NavigationController, StatusUiController};
use windows::Win32::Foundation::HWND;

/// The "transfer behavior" resolved from the settings (#1583 / #1486).
///
/// **Read exactly once, right before submission.** The forward transfer ([`operations`]) and the
/// Redo ([`UndoController`]) both go through this one struct, so neither can use a stale setting
/// or a different fallback. The access rights of an Undo's return transfer do not go through here
/// — they follow the snapshot noted at forward time, not the settings. Folder modification times
/// have no snapshot, so a return transfer behaves as the settings say.
///
/// When adding a field, keep **this the only place that reads the settings**. A second reading
/// place would mix two generations of the settings within one operation.
pub(super) struct TransferPolicy {
    /// Access-rights adjustment for the copy / duplicate destination (#1583).
    pub(super) copy_acl: crate::domain::acl::AclAction,
    /// Access-rights adjustment for the move destination (#1583).
    pub(super) move_acl: crate::domain::acl::AclAction,
    /// Whether to align the modification time of created folders to the source (#1486).
    pub(super) preserve_dir_timestamps: bool,
    /// Default action of the unattended mode (#1448). `None` is the current behavior of asking at
    /// every conflict.
    ///
    /// **Applies to the forward transfer only.** The Undo's return transfer never reads this and
    /// always passes `None` — if something exists at the restore destination, it is because "the
    /// operation to undo had overwritten it", and silently handling that existing item under an
    /// unattended policy would make the Undo a second destruction.
    ///
    /// For a transfer that goes through the destination-input dialog, this becomes the **initial
    /// value of the combo** and is overridden for **this one transfer only** by the choice at
    /// confirmation (#2017). It is not written back to the settings, so the next transfer and the
    /// Redo start again from the settings value.
    pub(super) unattended: Option<crate::domain::job_ui::UnattendedPolicy>,
    /// Tolerance within which modification times count as "the same time" (#1485). It affects the
    /// "newer" marker of the overwrite confirmation dialog.
    ///
    /// **Follows the settings even in the Undo's return transfer** (unlike `unattended`). The
    /// unattended mode decides "what to do", so it is silenced in a return transfer; this one
    /// decides "what to display as newer" and does not increase what gets rewritten.
    pub(super) timestamp_tolerance: crate::domain::timestamp_tolerance::TimestampTolerance,
    /// Whether to re-read and check the source and destination after a copy (#1387). Affects
    /// copies only (a move uses [`verify_move`](Self::verify_move)).
    ///
    /// It becomes the initial value in the destination-input dialog and is overridden for one
    /// transfer only by the choice at confirmation. It is not written back to the settings.
    pub(super) verify: bool,
    /// Whether to check the source against the destination before a move deletes the source
    /// (#2621). Affects moves only. The convention is the same as [`verify`](Self::verify).
    pub(super) verify_move: bool,
}

impl TransferPolicy {
    /// Resolves from one generation of the settings. **The window on the `AppConfig` side owns
    /// the interpretation of the spelling**, so this only decides "which key to look at".
    ///
    /// It is split out of [`transfer_policy`] so the mapping can be measured without building a
    /// `WindowState` — that a setting did not arrive cannot be seen by a test that looks at the
    /// place it arrived.
    pub(super) fn from_config(config: &crate::domain::config::AppConfig) -> Self {
        Self {
            copy_acl: config.copy_acl_action(),
            move_acl: config.move_acl_action(),
            preserve_dir_timestamps: config.preserve_dir_timestamps(),
            unattended: config.unattended_policy(),
            timestamp_tolerance: config.timestamp_tolerance(),
            verify: config.verify_after_copy(),
            verify_move: config.verify_after_move(),
        }
    }

    /// Builds the [`TransferBehavior`] for job submission. Only `acl` varies with the transfer
    /// direction (copy / move) and with the Undo's return transfer, so the caller passes it.
    /// `is_move` decides which setting the verification flag is taken from (`verify_move` for a
    /// move, `verify` for a copy).
    ///
    /// [`TransferBehavior`]: crate::application::job_manager::TransferBehavior
    pub(super) fn behavior(
        &self,
        acl: crate::domain::acl::AclAction,
        is_move: bool,
    ) -> crate::application::job_manager::TransferBehavior {
        crate::application::job_manager::TransferBehavior {
            acl,
            preserve_dir_timestamps: self.preserve_dir_timestamps,
            unattended: self.unattended,
            timestamp_tolerance: self.timestamp_tolerance,
            verify: if is_move {
                self.verify_move
            } else {
                self.verify
            },
        }
    }
}

/// Resolves the [`TransferPolicy`] from the settings. See the documentation of the type for the
/// convention.
pub(super) fn transfer_policy(state: &WindowState) -> TransferPolicy {
    let config = state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default();
    TransferPolicy::from_config(&config)
}

/// The separator character used when flatten copy / flatten move (#1479) folds the location into
/// a name.
///
/// It is not put into [`TransferPolicy`] because that is a bundle of values that land in the
/// **policy handed to the job** (`TransferBehavior`). The separator lives before the job — it is
/// folded into the name and disappears at the point where the selection is assembled into a
/// [`TransferSource`] — so putting it into the same container would make it look like "a value
/// carried all the way to the job".
///
/// [`TransferSource`]: crate::domain::file_system::TransferSource
pub(super) fn flatten_separator(state: &WindowState) -> char {
    state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default()
        .flatten_separator()
}

/// The name format of the smart paste (#1367). Unset is `None` (falling to the default is owned
/// by [`paste_file_stem`](crate::application::smart_paste::paste_file_stem)).
pub(super) fn paste_name_format(state: &WindowState) -> Option<String> {
    state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default()
        .paste_name_format()
        .map(str::to_string)
}

/// Number of generations the clipboard history (#1433) keeps. The default if the settings cannot
/// be read.
pub(super) fn clipboard_history_size(state: &WindowState) -> usize {
    state
        .services
        .config_repository
        .as_ref()
        .map(|repo| repo.load())
        .unwrap_or_default()
        .clipboard_history_size()
}

pub struct FileOperationController;

impl FileOperationController {
    /// When a single rename completes, replaces the cursor's following target
    /// (`select_after_op`) with the **name of the actual destination** (#2353).
    ///
    /// What is queued at submission is the name the user typed (the plan), but locally the shell
    /// may give an alias such as `b (2).txt` to avoid a conflict. With the planned name left
    /// as it is, the cursor after the re-listing would land on the conflicting **file of someone
    /// else** (`b.txt`). The actual destination is known only from the results of the completion
    /// notification (`transfer_undo`), and the re-listing (`refresh_ui_after_op`) runs after
    /// this, so the replacement is done before it.
    ///
    /// The target is only the active tab that "has the planned name as its following target and
    /// is currently viewing the parent folder of the plan" (a tab that moved to another folder or
    /// has another following target is left alone).
    fn retarget_rename_cursor(
        state: &mut WindowState,
        job_id: crate::application::job_manager::JobId,
        transfer_undo: Option<&crate::application::job_manager::TransferUndoInfo>,
    ) {
        use crate::presentation::windows::window_state::undo_controller::{
            JobHistoryContext, OperationRecord,
        };
        let Some(JobHistoryContext::Forward(OperationRecord::Rename {
            new_name: planned,
            new_path: planned_path,
            ..
        })) = state.ui.undo.pending.get(&job_id)
        else {
            return;
        };
        let Some(actual) = transfer_undo
            .and_then(|i| i.items.first())
            .and_then(|(_, new)| new.file_name())
            .map(|n| n.to_string_lossy().into_owned())
        else {
            return;
        };
        if actual == *planned {
            return;
        }
        let planned = planned.clone();
        let Some(parent) = planned_path.parent().map(|p| p.to_path_buf()) else {
            return;
        };
        for pane in &mut state.ui.pane_manager.panes {
            let tab = pane.active_tab_mut();
            // The current location is the plan's parent itself or an ancestor of it (the flattened
            // view lists the items beneath from an ancestor; self-review low). An empty current
            // location (a pseudo root) is not regarded as an ancestor of anything.
            let here = tab.navigator.get_current_path().to_fs_path();
            if tab.select_after_op.as_deref() == Some(planned.as_str())
                && !here.as_os_str().is_empty()
                && parent.starts_with(&here)
            {
                tab.select_after_op = Some(actual.clone());
            }
        }
    }

    pub fn handle_file_op_complete(
        state: &mut WindowState,
        window: HWND,
        payload: CompletePayload,
    ) {
        let CompletePayload {
            job_id,
            op_type,
            result,
            transfer_undo,
            transfer_report,
            subjects,
        } = payload;

        // A job that carries its result data in a dedicated `AppMessage` variant
        // (`CompletionRoute::Dedicated`) is not put on the generic progress dialog, the
        // processing count, or `refresh_ui_after_op` (= refresh_all_panes + sync_tree). Because
        // `run_job` always calls `notify_complete` for every job, this is the ignore guard.
        //
        // Falling through here would run an all-pane re-listing on every job completion, and that
        // re-listing would submit further read-type jobs, ending in an infinite loop (in #477 a
        // missed `ROLE_RESOLVE` caused flicker; the preview could also become a loop of
        // refresh -> selection reset -> resubmit -> complete -> refresh, so it was added in #795).
        // Even without a loop, the background sort (#540) would invite an all-pane re-listing on
        // every completion, and that re-listing offset the intent of taking the heavy sort off the
        // UI thread (#1098).
        //
        // Which operation kind is treated which way is declared by `define_file_ops!` (application
        // layer) from the same input as the constants. No enumeration is kept here, so a new job
        // cannot be forgotten to be listed.
        //
        // Only when **the job body panicked**, no dedicated message comes out, so nobody releases
        // the wait (`in_flight_listing` and the like remain, #2646). Even then it is not put on
        // the generic route. How to release each kind is owned by `release_dedicated_wait`, and a
        // test asserts that every Dedicated kind has an arm. A kind that can be rebuilt posts the
        // failure version of its dedicated message, and a kind that cannot be rebuilt releases the
        // wait directly there. An `Err` other than a panic (cancellation, etc.) and an `Ok` do
        // nothing, as before.
        if file_op::completion_route(op_type) == CompletionRoute::Dedicated {
            if let Err(err) = &result
                && crate::application::job_manager::is_job_panic(err)
            {
                match Self::release_dedicated_wait(state, job_id, op_type, err) {
                    Some(release) => {
                        if let Some(message) = release.post {
                            crate::presentation::windows::main_window::app_message::post_app_message(
                                window, message,
                            );
                        }
                        if release.notify {
                            Self::handle_error(window, op_type, err);
                        }
                    }
                    None => log::warn!(
                        "job {} (op_type={op_type}) panicked but no panic release is defined; \
                         its UI wait is not released",
                        job_id.to_raw()
                    ),
                }
            }
            return;
        }

        // Hand the outcome to the built-in command sequence (#1536). Whether to proceed to the next
        // step is not decided here — after the rest of the completion handling (submitting the
        // re-listing) is done, the exit of the delivery posts a re-check.
        super::CommandSequenceController::on_job_complete(state, job_id, &result);

        // Take out the note of the tree-originated operation source (#1306) for **this job only**.
        // It is always removed here, so no entry remains even on a completion route that does not
        // re-list (`GenericNoRefresh`).
        let operated_parent = state
            .ui
            .tree_view_state
            .pending_parent_reloads
            .remove(&job_id);

        // Batch application to a subtree (#485): apply and save the snapshot, on this UI thread, to
        // the group of descendant URLs the scan job collected (keeping config writes on the UI
        // thread alone). It is applied only on success, avoiding a partial application on
        // cancellation or error. Closing the dialog, decrementing the processing count and the
        // refresh are left to the generic completion route that follows (no early return).
        //
        // A save failure is a failure separate from `result`, so **this is passed as the
        // effective result** to the history (#2020). The scan job itself returned `Ok`, so looking
        // only at `result` would record an operation for which not one item was saved and a
        // failure dialog appeared as a "success" in the history (PR#2065 review P2).
        let mut save_failure: Option<AppError> = None;
        if op_type == file_op::APPLY_VIEW_PROPS
            && let Some((collected, snapshot)) = state.ui.pending_apply_view_props.remove(&job_id)
            && result.is_ok()
            && let Err(save_err) = Self::apply_collected_view_props(state, &collected, &snapshot)
        {
            // Surface the save failure (insufficient permission, disk fault, serialization
            // failure) instead of swallowing it. Swallowing it would close the progress dialog as
            // a success although not one item was persisted, and the user would wrongly believe
            // it was applied (#485 review P2).
            Self::handle_error(window, op_type, &save_err);
            save_failure = Some(save_err);
        }

        // Scan completion of the folder sync (#940). The preview is shown at the end of this
        // function (after the progress dialog is closed), so only the wait information is taken
        // out here. It is taken out on every outcome (success, failure, cancellation) and no entry
        // is left behind.
        let scanned = state.ui.pending_folder_sync.remove(&job_id);

        // Completion of the computation of the file verification (#643). For the same reason as
        // the sync preview, the result dialog is also shown after the progress dialog is closed
        // (the end of this function). It is taken out on every outcome.
        let hashed = state.ui.pending_file_verify.remove(&job_id);

        // Creation and verification of the checksum file (#1391). The toast and the result dialog
        // come after the progress dialog is closed (the end of this function). It is taken out on
        // every outcome and no entry is left behind.
        let checksum_created = state.ui.pending_create_checksum.remove(&job_id);
        let checksum_verified = state.ui.pending_verify_checksum.remove(&job_id);

        // Detection and conversion of the text character encoding (#1369). The dialog and the
        // toast come after the progress dialog is closed (the end of this function). It is taken
        // out on every outcome and no entry is left behind.
        let text_analyzed = state.ui.pending_analyze_text.remove(&job_id);
        let text_converted = state.ui.pending_convert_text.remove(&job_id);

        // Image rotation (#2016). The toast and the confirmation of re-encoding come after the
        // progress dialog is closed (the end of this function). It is taken out on every outcome
        // and no entry is left behind.
        let images_rotated = state.ui.pending_rotate_images.remove(&job_id);

        // The list of items a transfer did not carry (#1904). **It is taken out on every outcome
        // and no entry is left behind** — a transfer that ended in failure or cancellation also
        // needs the list (indeed it is needed most there). Whether to show the list is decided by
        // whether the completion notification carried a `transfer_report`.
        let transfer_pending = state.ui.pending_transfer_report.remove(&job_id);

        // Scan completion of the duplicate file search (#879). Same as above.
        let duplicates = state.ui.pending_duplicate_scan.remove(&job_id);

        // Completion of the pre-confirmation scan of the conditional delete (#2240). It is taken
        // out on every outcome and no entry is left behind. `FilteredDeleteScanJob` returns `Err`
        // only for cancellation (an origin or branch that could not be read is counted into
        // `unfinished_count` and returns `Ok`), and that is not a situation in which to show the
        // confirmation.
        let filtered_delete = state.ui.pending_filtered_delete.remove(&job_id);

        // The count actually removed by the unblocking (#1373). It is taken out on every outcome
        // and no entry is left behind. The toast comes after the progress dialog is closed (the
        // end of this function).
        let unblocked = state.ui.pending_unblock.remove(&job_id);

        // Completion of the write-out of the list export (#1366). It is taken out on every outcome
        // and no entry is left behind. The toast comes after the progress dialog is closed (the
        // end of this function).
        let exported = state.ui.pending_export_list.remove(&job_id);

        // Result of the batch folder creation (#1365). It is taken out on every outcome and no
        // entry is left behind. The toast comes after the progress dialog is closed (the end of
        // this function).
        let create_dirs = state.ui.pending_create_dirs.remove(&job_id).map(|outcome| {
            outcome
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        });

        // Result of the batch file creation (#2678). It is taken out on every outcome and no entry
        // is left behind. The toast comes after the progress dialog is closed (the end of this
        // function).
        let create_files = state
            .ui
            .pending_create_files
            .remove(&job_id)
            .map(|outcome| {
                outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
            });

        // Result of the folder structure copy (#1365). It is taken out on every outcome and no
        // entry is left behind. Setting the clipboard and the toast come after the progress dialog
        // is closed (the end of this function).
        let dir_tree = state
            .ui
            .pending_copy_dir_tree
            .remove(&job_id)
            .map(|outcome| {
                outcome
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone()
            });

        // Completion of the content comparison of the folder comparison (#1349). It is taken out on
        // every outcome and no entry is left behind. The marks come after the progress dialog is
        // closed (the end of this function).
        let compared = state.ui.pending_compare_mark.remove(&job_id);

        // Completion of the fetch for the diff tool (#1382). It is taken out on every outcome and
        // no entry is left behind. The launch (or the cleanup of the temporary directory) comes
        // after the progress dialog is closed (the end of this function).
        let diff_fetched = state.ui.pending_diff_fetch.remove(&job_id);

        // Completion of the fetch and the write-back of the remote edit (#1458). It is taken out
        // on every outcome and no entry is left behind. Launching the editor and handing over to
        // the judgment come after the progress dialog is closed (the end of this function).
        let edit_fetched = state.ui.remote_edits.take_fetch(job_id);
        let edit_uploaded = state.ui.remote_edits.take_upload(job_id);

        // Completion of the fetch for opening (#2880). It is taken out on every outcome and no
        // entry is left behind. Launching through the association (or the cleanup of the temporary
        // directory) comes after the progress dialog is closed (the end of this function).
        let open_fetched = state.ui.remote_opens.take_fetch(job_id);

        // The move that follows a new-folder creation (#1412). The **location actually created**
        // is needed, so the path of the created item carried by the completion notification is
        // taken out here (`transfer_undo` is consumed when it is handed to
        // `UndoController::handle_completion` below, so it is read before that). It is taken out
        // on every outcome and no entry is left behind. The submission comes after the progress
        // dialog is closed (the end of this function) — submitting here would make the closing
        // handling grab the dialog of the new job.
        //
        // The destination is **the sequence of the real paths of each level** (closest to the
        // parent first, the created folder last). The hierarchical input of one item (#1365) is
        // created by the batch creation job, and the sequence is carried by its result. The
        // `transfer_undo` side is the root of the Undo (the topmost new level) and is a different
        // thing — if the `a` of `a\b` already exists the root is `a\b`, but if `a\b` itself
        // already exists there is no root. A single creation has one level, so the one entry of
        // the results becomes the sequence as it is.
        let created_dir: Option<Vec<std::path::PathBuf>> = match &create_dirs {
            Some(outcome) => outcome.chain.clone(),
            None => transfer_undo
                .as_ref()
                .and_then(|i| i.items.first())
                .map(|(_, created)| vec![created.clone()]),
        };
        let move_into_new_dir = state
            .ui
            .pending_move_into_new_dir
            .remove(&job_id)
            .map(|p| (p, created_dir.clone()));

        // The entry that follows a new-folder creation (#1483). The reason the path of the created
        // item is needed, the reason `transfer_undo` is read before it is consumed, and the reason
        // the navigation is delayed to the end are the same as for the one above. Unlike the move,
        // **either one alone or both works** — with both, the move is submitted and then the
        // folder is entered (so the completion of the move is seen from inside).
        let enter_created_dir = state
            .ui
            .pending_enter_created_dir
            .remove(&job_id)
            .map(|p| (p, created_dir));

        // Move completion of a clipboard paste (#873). `CFSTR_PERFORMEDDROPEFFECT` is declared to
        // the cut-source app only when it can be confirmed from the results (`transfer_undo`)
        // that **every top-level item was actually moved**. It is of course not declared on
        // failure or cancellation, and even when the job result is `Ok`, it is not declared if an
        // item remains because of a conflict skip or a partial copy (the cut state of the source
        // app is left so the user can paste again). The entry is removed on every outcome.
        if let Some(pending) = state.ui.pending_paste_move.remove(&job_id)
            && result.is_ok()
            && operations::paste_move_completed(pending.top_level, transfer_undo.as_ref())
        {
            Self::finish_paste_move(state, &pending.data, &pending.paths);
        }

        // Clean up the temporary directory used by the paste of another app's virtual files
        // (#874). It is deleted whether or not the transfer succeeded (the leftovers of a failed
        // transfer are not piled up in temp).
        if let Some(temp_dir) = state.ui.pending_paste_temp.remove(&job_id)
            && let Err(e) = std::fs::remove_dir_all(&temp_dir)
        {
            log::warn!(
                "failed to remove paste temp dir {}: {e}",
                temp_dir.display()
            );
        }

        // Replace the cursor's following target with the actual destination of a single rename
        // (#2353). The re-listing comes after this, so it is in time. It reads the Undo context
        // (pending), so it is placed before the history resolution that consumes it.
        Self::retarget_rename_cursor(state, job_id, transfer_undo.as_ref());

        // The source (normal / Undo / Redo) for the persistent operation log (#1449). The Undo
        // context is removed by the next `handle_completion`, so it is read before that.
        let log_origin = crate::presentation::components::operation_log::origin_of(
            state.ui.undo.pending.get(&job_id),
        );

        // Resolution of the Undo history (#541, #560). Besides the stack moves of forward / Undo /
        // Redo, for copy / move it records a Copy / Move record from `transfer_undo` (the
        // destination actually created) if reversible, or an Opaque if irreversible, and keeps the
        // strict reverse order of all operations.
        UndoController::handle_completion(
            state,
            job_id,
            op_type,
            super::undo_controller::JobEnd::of(&result),
            transfer_undo,
        );

        state.ui.processing_tasks_count = state.ui.processing_tasks_count.saturating_sub(1);
        // To the ledger of the completion action (#1460). Once all windows settle, a re-check is
        // **posted** — it is not judged ahead of the submissions that follow (the move into the
        // new folder, running the sync) or of the next step of the sequence.
        crate::presentation::windows::finish_action::sync_window(state);
        let label = state.ui.pending_op_labels.remove(&job_id);
        // Put the completed job into the in-session history (#2020). The registry is gone before
        // `notify_complete`, so the material received here (label, result, report) is all the
        // history gets. A failure fixed on the UI side (the save failure of the view properties)
        // takes priority over the job's result.
        let effective: Result<(), &AppError> = match &save_failure {
            Some(e) => Err(e),
            None => result.as_ref().map(|_| ()),
        };
        let completed =
            Self::completed_job_record(job_id, op_type, label, effective, transfer_report.as_ref());
        // To the persistent operation log (#1449). To the same material as the in-session history,
        // add the subjects the job declared and the source. A job that declares no subjects (a
        // read-only one) is not recorded. **The recording point of jobs is this one place** (the
        // other point is the shell-run Recycle Bin operations', `run_recycle_bin_shell_op`;
        // `tests/operation_log_record_point_test.rs`). The write is on a dedicated thread, and
        // this only posts.
        if let Some(subjects) = subjects {
            use crate::presentation::components::operation_log::{
                entry_from, record_completed_job,
            };
            record_completed_job(entry_from(&completed, log_origin, subjects));
        }
        state.ui.job_history.push(completed);
        StatusUiController::update_status_bar(state);

        // If the list of items that were not transferred (#1904) is going to be shown afterwards,
        // **do not stack a modal that says the same thing first**. `ItemsNotTransferred` is one
        // line with the names folded, but the list shows the same items with reasons and even lets
        // you retry from there — it is strictly higher-level information, so showing two would
        // mean "pressing a confirmation twice despite unattended operation", weakening the point
        // of having added `FOF_NOERRORUI`.
        //
        // Suppression is **only when the list is actually shown**. If there is nowhere to report
        // to, the modal is shown as before (it is not silently swallowed).
        let report_will_explain = transfer_pending.is_some()
            && transfer_report
                .as_ref()
                .is_some_and(|r| !r.unfinished.is_empty());
        // The batch folder creation (#1365) conveys per-item failures with reasons in the
        // completion toast (`toast-create-dirs-partial`), so the same failure is not stacked with
        // an error modal. When it is `Err` without any item failure (an FS that does not support
        // writing, etc.), the modal is shown as before.
        let create_dirs_will_explain = create_dirs.as_ref().is_some_and(|o| !o.failed.is_empty());
        // The batch file creation (#2678) likewise conveys per-item failures with reasons in the
        // completion toast.
        let create_files_will_explain = create_files.as_ref().is_some_and(|o| !o.failed.is_empty());
        if let Err(error) = &result
            && !matches!(error, AppError::OperationCancelled)
            && !report_will_explain
            && !create_dirs_will_explain
            && !create_files_will_explain
        {
            Self::handle_error(window, op_type, error);
        }

        // Close only the dialog this job held. For the other open dialogs, the remaining count of
        // the Exclusive lane may have decreased, so update each of their labels.
        Self::close_progress_dialog(state, job_id);
        Self::refresh_progress_dialog_labels(state);
        // A job that changes nothing (`GenericNoRefresh`) does neither the re-listing nor the tree
        // reload (#643 review finding P2). Running them would gain no new information at all, yet
        // the selection state of both panes would waver and a cloud FS would hit an unnecessary
        // listing API. Only the focus is restored — it is the cleanup for closing the progress
        // dialog, a job that the tail of `refresh_ui_after_op` used to do.
        match file_op::completion_route(op_type) {
            CompletionRoute::GenericNoRefresh => LayoutController::restore_focus(state),
            // `Dedicated` has already returned early at the top. It never comes here.
            CompletionRoute::Generic | CompletionRoute::Dedicated => {
                Self::refresh_ui_after_op(state, window, operated_parent.map(|p| (p, op_type)))
            }
        }

        // When the unblocking (#1373) ends in success, report the number removed with a toast.
        // Unless the column is shown there is no change on the screen, and the result of recursing
        // into folders cannot be told from the selection count. A failure or cancellation is an
        // error notification / the user's intent, so no number is shown.
        if let Some(removed) = unblocked
            && result.is_ok()
        {
            use crate::presentation::components::toast_notification::ToastOptions;
            let count = removed.load(std::sync::atomic::Ordering::Relaxed);
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::info(crate::fl!(
                    "toast-unblock-done",
                    count = count
                )));
            }
        }

        // Report the count written out by the list export (#1366). Only on success (the judgment
        // is in the doc of `on_complete`).
        if let Some(pending) = exported {
            super::ListExportController::on_complete(state, pending, &result);
        }

        // The folder structure copy (#1365). Put on the clipboard **only on success** — a failure
        // is represented by the error notification (generic route), and a cancellation by the
        // user's intent.
        if let Some(outcome) = dir_tree
            && result.is_ok()
        {
            Self::finish_copy_dir_tree(state, window, &outcome);
        }

        // Report the result of the batch folder creation (#1365). A cancellation is the user's
        // intent, so nothing is stacked on it.
        if let Some(outcome) = create_dirs
            && !matches!(result, Err(AppError::OperationCancelled))
        {
            Self::show_create_dirs_toast(state, &outcome);
        }

        // Report the result of the batch file creation (#2678). A cancellation is the user's
        // intent, so nothing is stacked on it — but **if an item failed before the cancellation,
        // report it**. On cancellation `handle_error` is also silent, so unless it is shown here
        // that failure appears nowhere.
        if let Some(outcome) = create_files
            && (!matches!(result, Err(AppError::OperationCancelled)) || !outcome.failed.is_empty())
        {
            super::BulkCreateController::show_outcome(state, &outcome);
        }

        // If the content comparison (#1349) has finished, mark. How an abort or a change of the
        // listing is handled is decided by `on_content_compare_complete` (in both cases it does not
        // mark and reports with a toast).
        if let Some(pending) = compared {
            super::FolderCompareController::on_content_compare_complete(state, pending, &result);
        }

        // If the fetch for the diff tool (#1382) has finished, launch it. On failure or
        // cancellation, delete the temporary directory (the judgment is in `on_fetch_complete`).
        if let Some(pending) = diff_fetched {
            super::DiffController::on_fetch_complete(window, pending, &result);
        }

        // Remote edit (#1458): once the fetch is done, launch the editor, and once the
        // write-back is done, return to the judgment (what to ask next and whether to close the
        // session are decided by the judgment).
        if let Some(pending) = edit_fetched {
            super::RemoteEditController::on_fetch_complete(state, window, pending, &result);
        }
        if let Some(id) = edit_uploaded {
            super::RemoteEditController::on_upload_complete(state, window, id, &result);
        }

        // If the fetch for opening (#2880) has finished, open the fetched copy through the
        // association. On failure or cancellation, delete the temporary directory (the judgment is
        // in `on_fetch_complete`).
        if let Some(pending) = open_fetched {
            super::RemoteOpenController::on_fetch_complete(state, window, pending, &result);
        }

        // If the sync scan has finished, show the preview, and submit the execution once approved
        // (#940). It is shown **after** the progress dialog is closed (shown earlier, it would
        // overlap the progress dialog of the scan). If the scan ended in failure or cancellation,
        // the differences are incomplete, so it is not shown.
        if let Some(pending) = scanned
            && result.is_ok()
        {
            super::FolderSyncController::on_scan_complete(window, pending);
        }

        // If the computation of the file verification (#643) has finished, show the result. As with
        // the sync preview, **after** the progress dialog is closed. `FileHashJob` returns `Err`
        // only on cancellation (files that could not be read are folded into the result), so
        // `is_ok()` means "was not stopped midway" — a result dialog appearing right after the
        // user stopped it goes against the intent.
        if let Some(pending) = hashed
            && result.is_ok()
        {
            super::FileVerifyController::on_hash_complete(window, pending);
        }

        // Checksum file (#1391). Creation reports the count only on success (the judgment is in
        // `on_create_complete`). For verification, `VerifyChecksumJob` returns `Err` only on
        // cancellation (lines and files that could not be read are folded into the result), so as
        // with the file verification the result is shown only when `is_ok()`, i.e. "was not
        // stopped".
        if let Some(pending) = checksum_created {
            super::ChecksumController::on_create_complete(state, pending, &result);
        }
        if let Some(pending) = checksum_verified
            && result.is_ok()
        {
            super::ChecksumController::on_verify_complete(window, pending);
        }

        // Text conversion (#1369). For the detection, `AnalyzeTextJob` returns `Err` only on
        // cancellation (files that could not be read are folded into the result rows), so it
        // proceeds to the dialog only when `is_ok()`. The count of conversions and the notice of
        // a `.bak` left by a failure midway through writing are decided by `on_convert_complete`
        // regardless of the outcome.
        if let Some(pending) = text_analyzed
            && result.is_ok()
        {
            super::TextConvertController::on_analyze_complete(window, pending);
        }
        if let Some(pending) = text_converted {
            super::TextConvertController::on_convert_complete(state, pending, &result);
        }

        // Image rotation (#2016). The notice of the count and the confirmation of re-encoding the
        // JPEGs that could not be rotated losslessly (on an outcome other than cancellation, if
        // any remain) are decided by `on_rotate_complete`.
        if let Some(pending) = images_rotated {
            super::ImageRotateController::on_rotate_complete(state, window, pending, &result);
        }

        // If there are items a transfer did not carry, show the list (#1904). **After** the
        // progress dialog is closed, for the same reason as the sync preview and the file
        // verification.
        //
        // **Do not narrow by `is_ok()`.** The only condition for showing the list is "is there
        // something to report", and that is already represented by whether `transfer_report` is
        // `Some` (`run_job` drops empty reports). Narrowing by `is_ok()` would make the list not
        // appear for **a transfer that became `Err` precisely because of misses** — the very
        // route that returns `ItemsNotTransferred`.
        //
        // **Only cancellation is an exception.** Showing a modal right after the user stopped it
        // themselves would make them confirm the operation they stopped once more. The items
        // skipped up to the point of stopping are information the audience did not ask for, and
        // they remain in the log.
        //
        // If there are no misses and the inclusion mask merely expanded to 0 items
        // (`nothing_matched`, #2577), report with a toast instead of the list. Do not silently let
        // a transfer approved at the confirmation end up doing nothing — a metadata condition
        // cannot be read at the entrance, and the confirmation shows the count remaining by name
        // and the like.
        if let (Some(pending), Some(report)) = (transfer_pending, transfer_report)
            && !matches!(result, Err(AppError::OperationCancelled))
        {
            if report.unfinished.is_empty() && report.nothing_matched {
                if let Some(toast) = &mut state.ui.toast_manager {
                    use crate::presentation::components::toast_notification::ToastOptions;
                    // A toast has limited width and wraps (at most 8 lines), so it states it
                    // briefly, at a length that can be read through, without a verb.
                    toast.show(ToastOptions::info(crate::fl!(
                        "toast-transfer-nothing-matched"
                    )));
                }
            } else {
                super::TransferReportController::on_transfer_complete(window, pending, report);
            }
        }

        // If the scan of the duplicate file search (#879) has finished, show the result. `is_ok()`
        // means the same as for `FileHashJob` — `DuplicateScanJob` returns `Err` only on
        // cancellation and when the origin itself could not be read. Neither is a situation in
        // which to show a list (the former would show a result right after the user stopped it,
        // and the latter would lie with "No duplicate files were found").
        if let Some(pending) = duplicates
            && result.is_ok()
        {
            super::DuplicateFinderController::on_scan_complete(window, pending);
        }

        // If the scan of the conditional delete (#2240) has finished, check the targets and
        // proceed to the confirmation dialog. `is_ok()` means the same as for the duplicate file
        // search.
        if let Some(pending) = filtered_delete
            && result.is_ok()
        {
            Self::on_filtered_delete_scan_complete(state, window, pending);
        }

        // Only when the creation succeeded, move the noted selected items into it (#1412). On
        // failure or cancellation there is no destination, so nothing is done (the material was
        // removed above).
        if let Some((pending, created)) = move_into_new_dir
            && result.is_ok()
        {
            Self::move_into_created_dir(state, window, pending, created);
        }

        // Only when the creation succeeded, open that folder (#1483). Done **after** the move —
        // when both were chosen, the selection and progress label that `submit_transfer` reads
        // must still be those of the creation-source folder, and navigating first would move the
        // ground under them.
        if let Some((pending, created)) = enter_created_dir
            && result.is_ok()
        {
            Self::enter_created_dir(state, window, pending, created);
        }

        // The continuation of the steps chosen in the Undo history (#1463). The submission comes
        // after the progress dialog is closed (the same reason as the move and the entry above).
        // The history resolution (`handle_completion`) is done by now, so here we can see whether
        // the step that just finished moved to the Redo.
        UndoController::continue_selective_undo(state, window);
    }

    /// Completion handling of the folder structure copy (#1365). If there are no lines, report
    /// without touching the clipboard; otherwise put it as text joined with CRLF. If there were
    /// branches that could not be read, make it a warning with their number attached (the
    /// structure put on the clipboard is **incomplete**, and it must not silently say success).
    fn finish_copy_dir_tree(
        state: &mut WindowState,
        window: HWND,
        outcome: &crate::application::job_manager::CopyDirTreeOutcome,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        let options = if outcome.lines.is_empty() {
            ToastOptions::info(crate::fl!("toast-dir-tree-empty"))
        } else if !crate::presentation::itemviews::clipboard::set_clipboard_text(
            window,
            &copy_dir_tree::join_lines(&outcome.lines),
        ) {
            ToastOptions::warning(crate::fl!("toast-clipboard-failed"))
        } else if outcome.unreadable > 0 {
            ToastOptions::warning(crate::fl!(
                "toast-dir-tree-copied-partial",
                count = outcome.lines.len(),
                unreadable = outcome.unreadable
            ))
        } else {
            ToastOptions::info(crate::fl!(
                "toast-dir-tree-copied",
                count = outcome.lines.len()
            ))
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }

    /// The completion toast of the batch folder creation (#1365). With no failures, it reports
    /// the created count (and the skipped count, if any) as information; with failures, it
    /// reports the first failure and its reason with an error-leaning toast.
    fn show_create_dirs_toast(
        state: &mut WindowState,
        outcome: &crate::application::job_manager::CreateDirsOutcome,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        let options = match outcome.failed.first() {
            None if outcome.skipped > 0 => ToastOptions::info(crate::fl!(
                "toast-create-dirs-done-skipped",
                created = outcome.created,
                skipped = outcome.skipped
            )),
            None => ToastOptions::info(crate::fl!(
                "toast-create-dirs-done",
                created = outcome.created
            )),
            Some((first, reason)) => ToastOptions::error(crate::fl!(
                "toast-create-dirs-partial",
                created = outcome.created,
                skipped = outcome.skipped,
                failed = outcome.failed.len(),
                first = first.as_str(),
                reason = crate::presentation::error_notification::ErrorPresenter::localize_detail(
                    reason
                )
            )),
        };
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }

    /// Rebuilds the operation labels of all open progress dialogs to match the current remaining
    /// count.
    ///
    /// Called at submission (whatever the lane) and when another job completes, to bring the
    /// remaining-count display of every open dialog up to date. The count itself is fetched from
    /// the registry of `JobManager` ([`Self::queued_exclusive_count`]).
    pub(super) fn refresh_progress_dialog_labels(state: &WindowState) {
        let job_ids: Vec<_> = state.ui.progress_dialogs.keys().copied().collect();
        for job_id in job_ids {
            let label = Self::build_operation_label(state, job_id);
            if let Some(entry) = state.ui.progress_dialogs.get(&job_id) {
                entry.dialog.set_operation_label(&label);
            }
        }
    }

    fn handle_error(window: HWND, op_type: usize, error: &AppError) {
        let op_name = FileOperationLogic::get_operation_name(op_type);
        let title = crate::fl!("error-title-with-op", opname = op_name);

        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, error);
    }

    /// Assembles a completed job into one entry of the in-session history (#2020).
    ///
    /// - `operation`: **the noun of the operation looked up from `op_type`** ("Copy",
    ///   "Duplicate", "Delete"). The verb of the label (`progress-operation-copy` = "Copying...")
    ///   is the **progressive form** for the progress dialog and the list of running jobs, and
    ///   attached to a finished row it reads "Copying... | Succeeded" (it actually looked that way
    ///   in the real-machine verification of 2026-09-12). Only the summary of the target is taken
    ///   from the label.
    /// - `detail`: unless canceled, the error body (locale-resolved) on the first line, followed
    ///   by the list of items that were not carried if there is a report.
    fn completed_job_record(
        job_id: crate::application::job_manager::JobId,
        op_type: usize,
        label: Option<super::op_label::OpLabel>,
        result: Result<(), &AppError>,
        report: Option<&crate::application::job_manager::TransferReport>,
    ) -> crate::presentation::components::job_history::CompletedJob {
        use crate::presentation::components::job_history::{detail_text, outcome_of};
        use crate::presentation::windows::window_state::transfer_report_controller::{
            ReportLabels, has_verify_rows, report_rows,
        };

        let operation = FileOperationLogic::get_operation_name(op_type);
        let target = label.and_then(|l| l.target).unwrap_or_default();

        let error = match result {
            Err(e) if !matches!(e, AppError::OperationCancelled) => {
                Some(crate::presentation::error_notification::ErrorPresenter::localize(e))
            }
            _ => None,
        };

        let is_move = op_type == file_op::MOVE_ITEMS;
        let (mismatch, unreadable, not_verified) =
            super::transfer_report_controller::verify_reason_labels(is_move);
        let rows = report
            .map(|report| {
                report_rows(
                    &report.unfinished,
                    &ReportLabels {
                        skipped: &crate::fl!("transfer-report-reason-skipped"),
                        failed: &crate::fl!("transfer-report-reason-failed"),
                        unknown: &crate::fl!("transfer-report-reason-unknown"),
                        not_attempted: &crate::fl!("transfer-report-reason-not-attempted"),
                        mismatch: &mismatch,
                        unreadable: &unreadable,
                        not_verified: &not_verified,
                    },
                    &|detail| match detail {
                        crate::domain::file_system::FailureDetail::Raw(text) => text.clone(),
                        crate::domain::file_system::FailureDetail::Localized { key, args } => {
                            crate::presentation::error_notification::ErrorPresenter::localize_parts(
                                key, args,
                            )
                        }
                    },
                )
            })
            .unwrap_or_default();

        let detail = detail_text(
            error.as_deref(),
            &rows,
            &if report.is_some_and(|r| has_verify_rows(&r.unfinished)) {
                // "Items not transferred" does not fit a row that was carried but does not match
                // (#1387).
                if is_move {
                    crate::fl!("job-list-detail-unfinished-verify-move", count = rows.len())
                } else {
                    crate::fl!("job-list-detail-unfinished-verify", count = rows.len())
                }
            } else {
                crate::fl!("job-list-detail-unfinished", count = rows.len())
            },
            &|n| crate::fl!("job-list-detail-more", count = n),
        );

        crate::presentation::components::job_history::CompletedJob {
            id: job_id,
            operation,
            target,
            // A report of 0 items (`nothing_matched`, #2577) is not a miss, so it is not made
            // "Incomplete".
            outcome: outcome_of(result, report.is_some_and(|r| !r.unfinished.is_empty())),
            detail,
            at: chrono::Local::now(),
        }
    }

    fn close_progress_dialog(
        state: &mut WindowState,
        job_id: crate::application::job_manager::JobId,
    ) {
        if let Some(mut entry) = state.ui.progress_dialogs.remove(&job_id) {
            entry.dialog.close();
        }
    }

    pub(self) fn refresh_ui_after_op(
        state: &mut WindowState,
        hwnd: HWND,
        operated: Option<(crate::domain::virtual_path::VirtualPath, usize)>,
    ) {
        let _ = NavigationController::refresh_all_panes(state);
        // After a file operation the tree contents can change even if the path is unchanged, so
        // force a re-sync.
        crate::presentation::panels::PanelHost::reload(state, hwnd);
        // The re-sync does not re-fetch the children of the current node itself (the convention
        // of #659). An FS with directory watching (#537) gets the difference by events, but cloud
        // and connection file systems have no watching, so creations, deletions and moves are
        // left unreflected in the tree (#1306). Only for an FS without watching, re-fetch the
        // children of the current folder asynchronously.
        super::TreeController::reload_unwatched_current_folders(state, hwnd, operated);
        LayoutController::restore_focus(state);
    }

    /// Recursively applies the view settings of the current folder to all the subfolders beneath
    /// it (#485, equivalent to Dolphin's `ApplyViewPropsJob`). After the confirmation dialog, it
    /// snapshots the effective view settings of the starting folder and submits a subtree scan
    /// job (Concurrent lane). The actual config write is done on the UI thread
    /// ([`apply_collected_view_props`]) upon receiving the completion notification.
    pub fn apply_view_props_to_subtree(state: &mut WindowState, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[active_idx];
        let current = pane.get_current_path().clone();
        let fs = pane.get_current_fs();

        // Anything other than a real directory tree (search results, the section pseudo roots
        // pinned/drives/cloud, the Recycle Bin, a Shell that is not a file system such as This PC;
        // `is_non_folder_listing`, #2298) is out of scope. For these the starting pseudo FS cannot
        // enumerate children and the scan breaks down right below, causing an inconsistency that
        // replaces all the descendants but never applies to the subtree, so they are always
        // rejected at this entrance (#485 review P1).
        if !crate::presentation::utils::supports_apply_view_props(&current) {
            LayoutController::restore_focus(state);
            return;
        }

        // The confirmation dialog (a warning only; the count is not pre-counted) is **posted and
        // opened** (#1957). This is reached from an arm of `dispatch_commands!` while still
        // holding `&mut WindowState`, so it would overlap the borrow made by the `wnd_proc`
        // re-entered inside `MessageBoxW`. **The target is fixed at the moment of the press and
        // carried along** — navigation is also dispatched during the modal, so re-fetching the
        // current location after it closes would apply to a different folder.
        Self::post_modal(
            window,
            ModalDialogKind::ApplyViewPropsConfirm { current, fs },
        );
    }

    /// Confirms the subtree application of the view settings and, if approved, submits the scan
    /// job (the delivery destination of [`ModalDialogKind::ApplyViewPropsConfirm`], #1957).
    ///
    /// The borrow has 3 stages (the same shape as `popup_host`). The gatekeeper (whether the
    /// target is a real directory tree) is already done in [`Self::apply_view_props_to_subtree`].
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn confirm_apply_view_props(
        window: HWND,
        current: crate::domain::virtual_path::VirtualPath,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. Before opening ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. During the modal: zero borrows ---
        let title = crate::fl!("confirm-apply-viewprops-title");
        let message = crate::fl!("confirm-apply-viewprops-message");
        let confirmed = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if !confirmed {
            LayoutController::restore_focus(state);
            return;
        }
        Self::start_apply_view_props(state, current, fs);
    }

    /// Submits an approved subtree application (#485; the split of the post is #1957).
    fn start_apply_view_props(
        state: &mut WindowState,
        current: crate::domain::virtual_path::VirtualPath,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    ) {
        // Snapshot the effective view settings of the starting folder (folder -> defaults
        // resolution).
        let Some(repo) = state.services.config_repository.clone() else {
            return;
        };
        let snapshot = repo
            .load()
            .resolved_view_properties(&current.to_canonical_url());

        // Share the collection destination with the scan worker, and tie it together with the
        // snapshot to the JobId numbered at submission (the completion notification looks up this
        // entry and applies it to the config in one batch).
        let collected = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let label = Some(super::OpLabel::new(crate::fl!(
            "progress-operation-apply-viewprops"
        )));
        let collected_for_job = collected.clone();
        let job_id = state
            .services
            .job_manager
            .as_ref()
            .and_then(|jm| jm.request_apply_view_props(fs, current, collected_for_job));
        if let Some(id) = job_id {
            state
                .ui
                .pending_apply_view_props
                .insert(id, (collected, snapshot));
            Self::record_job_submission(state, id, label);
        }
    }

    /// Applies and saves the snapshot's view settings, in one batch on the UI thread (a single
    /// load -> save), to the group of descendant folder URLs the subtree scan job (#485)
    /// collected. The config has no lock and writing from the UI thread alone is the invariant,
    /// so it is written here rather than in the scan worker.
    fn apply_collected_view_props(
        state: &mut WindowState,
        collected: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        snapshot: &crate::domain::config::ViewProperties,
    ) -> Result<(), AppError> {
        let Some(repo) = state.services.config_repository.clone() else {
            return Ok(());
        };
        let urls = collected.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if urls.is_empty() {
            return Ok(());
        }
        let mut config = repo.load();
        config.apply_view_properties_to_many(urls, snapshot);
        // Return a save failure to the caller (the completion handler) so it is surfaced to the
        // user.
        repo.save(&config)
            .map_err(|e| AppError::ConfigError(e.to_string().into()))
    }

    pub fn handle_file_op_progress(
        state: &mut WindowState,
        window: HWND,
        payload: ProgressPayload,
    ) {
        let job_id = payload.job_id;
        let info = payload.info;

        // This used to hold an early return that "discards progress whose JobId differs from the
        // displayed dialog" (a safety measure on the premise that the Exclusive lane runs
        // serially). But jobs on the Concurrent lane (verification, duplicate search, the sync
        // scan, the subtree application of view settings) can run at the same time as an
        // Exclusive copy, so that premise did not hold already (#2021). Now each job has its own
        // dialog, so routing is done by the `job_id` itself.

        // total_items == 0 is the initialization notification of IFileOperation (before the
        // scan), so it is ignored.
        //
        // However, when the collection of targets drags on (`ByteProgressScope::Collecting`,
        // #2577), the dialog is created even at 0 items — a collection that stays at 0 matches for
        // a long time is exactly the situation where nothing is visible and it cannot be aborted.
        // The `total_items` at this point is "the count found so far", not the final count, so the
        // multi-item variant is chosen so as not to pin it to the single-file window (the case of
        // 1 item).
        //
        // The question about tagged files (`CheckingTags`, #3484) is treated in the same way: its
        // `total_items` is the number of those files, not of the items.
        let collecting = matches!(
            info.byte_scope,
            crate::domain::file_system::ByteProgressScope::Collecting
                | crate::domain::file_system::ByteProgressScope::CheckingTags
        );
        if !state.ui.progress_dialogs.contains_key(&job_id) && (info.total_items > 0 || collecting)
        {
            let op = Self::build_operation_label(state, job_id);
            let slot = Self::next_free_slot(state.ui.progress_dialogs.values().map(|e| e.slot));
            let mut dialog = state.services.dialog_service.create_progress_dialog(
                window,
                if collecting {
                    info.total_items.max(2)
                } else {
                    info.total_items
                },
                job_id,
                slot,
            );
            let title = crate::fl!("progress-dialog-title-default");
            let _ = dialog.show(&title, &op, state.ui.theme_state.h_font.unwrap_or_default());
            state.ui.progress_dialogs.insert(
                job_id,
                super::state::ProgressDialogEntry {
                    dialog,
                    shown: false,
                    rate: Default::default(),
                    slot,
                    verifying: false,
                },
            );
            // The window opened = this job started running = it is no longer waiting in line. The
            // "(N queued)" of the other windows is stuck still counting this job as waiting, so
            // re-fetch it (#1475. Under parallel execution some jobs start running right after
            // submission, and "(1 queued)" remained in the neighboring window until the next
            // submission or completion). It does no harm in serial execution either — a job can
            // start running only after the previous job completed, and by then the completion side
            // has already re-fetched it.
            Self::refresh_progress_dialog_labels(state);
        }

        // On the first progress after the copy is done and the verification stage (#1387) begins,
        // attach "(verifying)" to the operation name and redo the speed estimate. Carrying over
        // the observations of the total and the speed from the copy stage would be read as
        // progress whose total suddenly changed, and the first estimate would go wrong.
        if info.byte_scope == crate::domain::file_system::ByteProgressScope::Verify
            && let Some(entry) = state.ui.progress_dialogs.get_mut(&job_id)
            && !entry.verifying
        {
            entry.verifying = true;
            entry.rate = Default::default();
            let label = Self::build_operation_label(state, job_id);
            if let Some(entry) = state.ui.progress_dialogs.get(&job_id) {
                entry.dialog.set_operation_label(&label);
            }
        }

        // Returned from verification to another stage (#2621). A move repeats "copy -> check ->
        // delete" per group, so progress goes back and forth as Job -> Verify -> Job ... If
        // "(verifying)" were left in place, even the copy and the deletion of the next group
        // would read as verifying. Symmetrically to the above, put the mark back and redo the
        // estimate.
        if info.byte_scope != crate::domain::file_system::ByteProgressScope::Verify
            && let Some(entry) = state.ui.progress_dialogs.get_mut(&job_id)
            && entry.verifying
        {
            entry.verifying = false;
            entry.rate = Default::default();
            let label = Self::build_operation_label(state, job_id);
            if let Some(entry) = state.ui.progress_dialogs.get(&job_id) {
                entry.dialog.set_operation_label(&label);
            }
        }

        let Some(entry) = state.ui.progress_dialogs.get_mut(&job_id) else {
            return;
        };

        // Show the dialog for the first time when actual processing has begun (processed > 0 or
        // the file size is known). This lets the progress dialog stay hidden while the overwrite
        // confirmation dialog is shown first. total_bytes > 0 becomes true at the start of the
        // file transfer, so it can be shown immediately even for a buffered FS.
        //
        // It is also shown when the collection of targets drags on
        // (`ByteProgressScope::Collecting`, #2577). Otherwise nothing is visible at 0 processed
        // items, and the user is made to wait with no means to cancel (an expansion that reads
        // metadata one item at a time can take minutes). **Trade-off**: a dialog shown once stays
        // visible during the overwrite confirmation that comes after the expansion (the same
        // appearance as a conflict midway through a transfer). It is sent only when the
        // collection exceeds 0.5 seconds, so an expansion that finishes instantly does not appear
        // ahead of the confirmation, as before. The same holds for the question about tagged files
        // (`CheckingTags`, #3484).
        if (info.processed_items > 0 || info.total_bytes > 0 || collecting) && !entry.shown {
            entry.dialog.reveal();
            entry.shown = true;
        }

        // The speed and the remaining time are estimated from the time progress arrived (#904).
        let rate_line = Self::rate_line(&mut entry.rate, std::time::Instant::now(), &info);
        entry.dialog.set_progress(&info);
        entry.dialog.set_rate(&rate_line);
    }

    /// Builds the display line of "speed / remaining time" from one progress report (#904).
    ///
    /// While it cannot yet be estimated (not enough observation time), and for a transfer with no
    /// byte progress, it returns an **empty string**. The caller passes it on as it is and keeps
    /// the line empty (leaving the previous value would keep showing an old speed for a stalled
    /// transfer).
    ///
    /// Only while the total is being calculated (a local transfer that includes folders, #1234) it
    /// shows "Calculating size..." instead of leaving it empty. If neither the byte bar nor the
    /// speed moves and it stays silent, it cannot be told apart from a transfer that yields no
    /// values.
    fn rate_line(
        estimator: &mut crate::application::transfer_rate::TransferRateEstimator,
        now: std::time::Instant,
        info: &ProgressInfo,
    ) -> String {
        if info.byte_scope == crate::domain::file_system::ByteProgressScope::Calculating {
            return crate::fl!("progress-calculating-size");
        }
        if info.byte_scope == crate::domain::file_system::ByteProgressScope::Collecting {
            return crate::fl!("progress-collecting-items", found = info.total_items);
        }
        if info.byte_scope == crate::domain::file_system::ByteProgressScope::CheckingTags {
            return crate::fl!(
                "progress-checking-tags",
                done = info.processed_items,
                total = info.total_items
            );
        }
        estimator
            .observe(now, info)
            .map(|rate| crate::presentation::utils::format_transfer_rate(&rate))
            .unwrap_or_default()
    }

    /// Assembles the operation label to display in the dialog.
    ///
    /// To the operation label saved at submission, it appends the number of jobs waiting in line
    /// on the Exclusive lane (the minimal implementation of "progress aggregation"). The count is
    /// fetched from `JobManager::list_jobs()` (#2018) through [`Self::queued_exclusive_count`].
    ///
    /// **It does not use `processing_tasks_count`** (#2022). That is the material for the status
    /// bar's "Processing... (N)" and counts without distinguishing lane or state — taking
    /// `processing_tasks_count - 1` as the "remaining" made even a verification started during a
    /// copy (`HASH_FILES`, already running on the Concurrent lane) appear as "(1 queued)".
    fn build_operation_label(
        state: &WindowState,
        job_id: crate::application::job_manager::JobId,
    ) -> String {
        let base = state
            .ui
            .pending_op_labels
            .get(&job_id)
            .map(|label| label.operation.clone())
            .unwrap_or_default();
        let remaining = state
            .services
            .job_manager
            .as_ref()
            .map(|jm| Self::remaining_for(&jm.list_jobs(), job_id))
            .unwrap_or(0);
        let verifying = state
            .ui
            .progress_dialogs
            .get(&job_id)
            .is_some_and(|entry| entry.verifying);
        Self::compose_operation_label(&base, remaining, verifying)
    }

    /// The only place that assembles the operation label. To the operation name from submission,
    /// it attaches "(verifying)" (#1387) in the verification stage and "(N queued)" if jobs are
    /// waiting in line. It is re-fetched every time the waiting count changes, so unless the
    /// verifying mark is attached here too, it disappears at the next re-fetch.
    pub(super) fn compose_operation_label(base: &str, remaining: usize, verifying: bool) -> String {
        let operation = if verifying {
            crate::fl!("progress-operation-verifying", operation = base)
        } else {
            base.to_string()
        };
        if remaining > 0 {
            format!(
                "{}{}",
                operation,
                crate::fl!("progress-remaining-jobs", count = remaining)
            )
        } else {
            operation
        }
    }

    /// The jobs counted in the progress dialog's "N queued" = those **waiting in line on the
    /// Exclusive lane** (#2022).
    ///
    /// It must not be narrowed by `status == Queued` alone. `submit()` also puts a Concurrent job
    /// into the registry as `Queued`, and it becomes `Running` only after the spawned thread
    /// enters `run_job`. Meanwhile `record_job_submission` -> `refresh_progress_dialog_labels`
    /// right after submission runs synchronously with `submit()`, so at that moment a Concurrent
    /// job first looks `Queued` — and the label is not updated until the next submission or
    /// completion. Without looking at the lane, "(1 queued)" keeps showing until the verification
    /// ends, and the reproduction steps of the Issue recur as they were.
    ///
    /// The same trap exists for **the head of the Exclusive lane**. `submit()` also puts an
    /// Exclusive job into the registry as `Queued` and returns right after sending it to the
    /// channel, and the worker takes it out and writes `Running` after that. When submitted while
    /// the lane is free, the head job at the moment the label is assembled looks `Queued`, but it
    /// is not waiting in line, merely "about to run". Counted as it is, "(1 queued)" would be
    /// attached to the verification (Concurrent) dialog and remain until the next event.
    /// **If the Exclusive lane has not a single `Running` job, subtract the head one** — if
    /// nothing is running, the dispatcher always wakes the head, so the head is not waiting (the
    /// gap right after a completion, "removed A -> making B `Running`", has the same shape, and B
    /// is just about to start running). A non-conflicting job submitted while a job is running
    /// under parallel execution (#1475) is likewise "about to run", but that cannot be told apart
    /// here (the key is known only to the dispatcher). That one disappears because the labels of
    /// all windows are re-fetched the moment a window opens (`handle_file_op_progress`).
    ///
    /// A waiting job that was asked to stop (`cancel_requested`) is counted. It stays in the queue
    /// until the worker takes it out, so in the sense of "piled up" it is the same as the other
    /// waiting jobs.
    pub(super) fn queued_exclusive_count(
        jobs: &[crate::application::job_manager::JobDescriptor],
    ) -> usize {
        use crate::application::job_manager::{JobLane, JobStatus};
        let exclusive = || jobs.iter().filter(|job| job.lane == JobLane::Exclusive);
        let queued = exclusive()
            .filter(|job| job.status == JobStatus::Queued)
            .count();
        let lane_is_busy = exclusive().any(|job| job.status == JobStatus::Running);
        if lane_is_busy {
            queued
        } else {
            queued.saturating_sub(1)
        }
    }

    /// Attaches "(N queued)" **only to the dialogs of Exclusive-lane jobs** (#2021).
    ///
    /// The remaining count is the Exclusive waiting line ([`Self::queued_exclusive_count`]), so
    /// attaching it to the dialog of a Concurrent verification would read as "N items are lined
    /// up behind the verification" — the return of the misreading #2022 removed. It is also 0
    /// when the descriptor of `job_id` is not found (not in the registry).
    pub(super) fn remaining_for(
        jobs: &[crate::application::job_manager::JobDescriptor],
        job_id: crate::application::job_manager::JobId,
    ) -> usize {
        use crate::application::job_manager::JobLane;
        match jobs.iter().find(|j| j.id == job_id) {
            Some(job) if job.lane == JobLane::Exclusive => Self::queued_exclusive_count(jobs),
            _ => 0,
        }
    }

    /// The smallest cascade step not used by the open progress dialogs (#2021).
    /// A window opened after an earlier-opened window closed goes back to the free step (the
    /// center of the parent).
    pub(super) fn next_free_slot(used: impl Iterator<Item = usize>) -> usize {
        let used: std::collections::HashSet<usize> = used.collect();
        (0..).find(|slot| !used.contains(slot)).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::history_manager::HistoryManager;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::windows::window_state::FocusedPane;
    use crate::presentation::windows::window_state::layout_state::LayoutState;
    use crate::presentation::windows::window_state::pane_manager::PaneManager;
    use crate::presentation::windows::window_state::search_state::SearchState;
    use crate::presentation::windows::window_state::state::{UIState, WindowServices, WindowState};
    use crate::presentation::windows::window_state::theme_state::ThemeState;
    use crate::presentation::windows::window_state::tree_view_state::TreeViewState;
    use crate::presentation::windows::window_state::ui_components::UIComponents;
    use crate::tests::mocks::file_system_mock::MockFileSystem;
    use crate::tests::mocks::service_mock::{MockDialogService, ProgressEvent};
    use crate::tests::mocks::ui_mock::MockViewFactory;
    use crate::tests::modal_pump::with_modal_pump;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    fn progress_info(
        total_items: usize,
        total_bytes: u64,
        processed_bytes: u64,
        byte_scope: crate::domain::file_system::ByteProgressScope,
    ) -> ProgressInfo {
        ProgressInfo {
            total_items,
            processed_items: 0,
            total_bytes,
            processed_bytes,
            current_item_name: "big.bin".to_string(),
            byte_scope,
        }
    }

    /// The minimal payload for the per-job progress dialog (#2021).
    fn progress_payload(
        job_id: crate::application::job_manager::JobId,
        total_items: usize,
        processed_items: usize,
    ) -> ProgressPayload {
        ProgressPayload {
            job_id,
            info: ProgressInfo {
                total_items,
                processed_items,
                total_bytes: 0,
                processed_bytes: 0,
                current_item_name: String::new(),
                byte_scope: crate::domain::file_system::ByteProgressScope::Item,
            },
        }
    }

    /// A report where the inclusion mask merely expanded to 0 items (`nothing_matched`, #2577) is
    /// not made "Incomplete" in the history. If there are misses, it is "Incomplete" as before.
    ///
    /// Fails when: the outcome is decided by the presence of a report alone, and a 0-item
    /// transfer that missed nothing is recorded as "Incomplete".
    #[test]
    fn a_nothing_matched_report_is_not_recorded_as_incomplete() {
        use crate::presentation::components::job_history::JobOutcome;
        let report = |unfinished| crate::application::job_manager::TransferReport {
            unfinished,
            unfinished_src_fs: vec![],
            sources: vec![],
            nothing_matched: true,
        };
        let record = |r: &crate::application::job_manager::TransferReport| {
            FileOperationController::completed_job_record(
                crate::application::job_manager::JobId::from_raw(1),
                file_op::COPY_ITEMS,
                None,
                Ok(()),
                Some(r),
            )
            .outcome
        };

        assert_eq!(record(&report(vec![])), JobOutcome::Succeeded);
        assert_eq!(
            record(&report(vec![
                crate::domain::file_system::UnfinishedItem::from_path(
                    std::path::PathBuf::from("C:\\a.txt"),
                    crate::domain::file_system::UnfinishedKind::Skipped,
                )
            ])),
            JobOutcome::Incomplete
        );
    }

    /// When the collection of targets drags on (`ByteProgressScope::Collecting`, #2577), the
    /// progress dialog is shown even at 0 processed items, and the speed line shows "Collecting
    /// items...". For a 0-item progress that is not a collection, it is not shown, as before (it
    /// does not cut in ahead of the overwrite confirmation).
    ///
    /// Fails when: it stays hidden even while collecting (nothing is visible and it cannot be
    /// canceled), or it is shown for 0-item progress in general.
    /// Even for a "collecting" (#2577) with 0 or 1 matches so far, the dialog is created and shown
    /// if there is none. What is created is the multi-file window (the count while collecting is
    /// not the final count, so it is not pinned to the single-file one at 1 item).
    ///
    /// Fails when: a collecting with `total_items == 0` is discarded as an initialization
    /// notification (a collection that stays at 0 matches for a long time shows nothing and
    /// cannot be aborted), or the single-file window is chosen for a collecting with 1 item.
    #[test]
    fn collecting_progress_creates_a_multi_file_dialog_even_with_few_matches() {
        let window = HWND(std::ptr::null_mut());
        for found in [0usize, 1] {
            let (mut state, dialog, _fs) = setup_test_state();
            let job = crate::application::job_manager::JobId::from_raw(1);
            let mut collecting = progress_payload(job, found, 0);
            collecting.info.byte_scope = crate::domain::file_system::ByteProgressScope::Collecting;

            FileOperationController::handle_file_op_progress(&mut state, window, collecting);

            let entry = state
                .ui
                .progress_dialogs
                .get(&job)
                .unwrap_or_else(|| panic!("found={found}: the dialog should be created"));
            assert!(entry.shown, "found={found}");
            let totals = dialog.progress_created_totals.lock().unwrap().clone();
            assert_eq!(totals.len(), 1);
            assert!(
                totals[0] >= 2,
                "found={found}: the multi-file one is chosen ({totals:?})"
            );
        }
    }

    /// The question about tagged files (#3484) shows the dialog like a collection, also before the
    /// first answer, and the report that ends it clears the text and leaves the dialog open.
    ///
    /// Fails when: the dialog is not created or not shown, the single-file window is chosen, or the
    /// text or its numbers are missing or stay.
    #[test]
    fn checking_tags_progress_shows_the_dialog() {
        use crate::domain::file_system::ByteProgressScope;
        crate::tests::i18n::init_i18n();
        let window = HWND(std::ptr::null_mut());
        let (mut state, dialog, _fs) = setup_test_state();
        let job = crate::application::job_manager::JobId::from_raw(1);
        let mut checking = progress_payload(job, 1, 0);
        checking.info.byte_scope = ByteProgressScope::CheckingTags;
        FileOperationController::handle_file_op_progress(&mut state, window, checking);
        assert!(state.ui.progress_dialogs[&job].shown);
        assert_eq!(*dialog.progress_created_totals.lock().unwrap(), [2]);
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job, 1, 0),
        );
        assert!(state.ui.progress_dialogs[&job].shown);

        let mut estimator = crate::application::transfer_rate::TransferRateEstimator::default();
        let mut line = |scope| {
            let mut info = progress_info(120, 0, 0, scope);
            info.processed_items = 3;
            FileOperationController::rate_line(&mut estimator, std::time::Instant::now(), &info)
        };
        let text = line(ByteProgressScope::CheckingTags);
        assert_eq!(
            text,
            crate::fl!("progress-checking-tags", done = 3, total = 120)
        );
        assert!(text.contains('3') && text.contains("120"), "{text}");
        assert_eq!(line(ByteProgressScope::Item), "");
    }

    #[test]
    fn collecting_progress_reveals_the_dialog() {
        crate::tests::i18n::init_i18n();
        let (mut state, _dialog, _fs) = setup_test_state();
        let job = crate::application::job_manager::JobId::from_raw(1);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job, 3, 0),
        );
        assert!(
            !state.ui.progress_dialogs[&job].shown,
            "not shown for 0-item progress"
        );

        let mut collecting = progress_payload(job, 3, 0);
        collecting.info.byte_scope = crate::domain::file_system::ByteProgressScope::Collecting;
        FileOperationController::handle_file_op_progress(&mut state, window, collecting);
        assert!(
            state.ui.progress_dialogs[&job].shown,
            "shown while collecting"
        );

        let mut estimator = crate::application::transfer_rate::TransferRateEstimator::default();
        let mut info = progress_info(
            3,
            0,
            0,
            crate::domain::file_system::ByteProgressScope::Collecting,
        );
        info.processed_items = 0;
        assert_eq!(
            FileOperationController::rate_line(&mut estimator, std::time::Instant::now(), &info),
            crate::fl!("progress-collecting-items", found = 3)
        );
    }

    /// The operation label of the verification stage gets "(verifying)" attached, and otherwise
    /// it does not. The verifying mark remains even when written together with the waiting count.
    ///
    /// Fails when: the mark is not attached even while verifying, it is attached while not
    /// verifying, or the mark drops from a label with a count.
    #[test]
    fn operation_label_marks_the_verify_phase() {
        crate::tests::i18n::init_i18n();
        let verifying = crate::fl!("progress-operation-verifying", operation = "BASE");
        assert!(verifying.contains("BASE"));
        assert_ne!(
            verifying, "BASE",
            "this is comparing IDs with each other (i18n is not initialized)"
        );

        assert_eq!(
            FileOperationController::compose_operation_label("BASE", 0, false),
            "BASE"
        );
        assert_eq!(
            FileOperationController::compose_operation_label("BASE", 0, true),
            verifying
        );
        let queued = FileOperationController::compose_operation_label("BASE", 2, true);
        assert!(queued.starts_with(&verifying), "{queued}");
        assert!(queued.len() > verifying.len(), "{queued}");
        let plain_queued = FileOperationController::compose_operation_label("BASE", 2, false);
        assert!(!plain_queued.starts_with(&verifying), "{plain_queued}");
    }

    /// On the first progress of the verification stage the entry becomes `verifying`, and the
    /// speed estimate discards the observations of the copy stage. On the second and later
    /// verification progress the estimate is not discarded.
    ///
    /// Fails when: the mark is not set, the estimator is not restarted, or it is restarted at
    /// every verification progress.
    #[test]
    fn first_verify_progress_marks_the_entry_and_resets_the_rate() {
        use crate::domain::file_system::ByteProgressScope;
        let (mut state, _dialog, _fs) = setup_test_state();
        let job = crate::application::job_manager::JobId::from_raw(1);
        let window = HWND(std::ptr::null_mut());

        let mut copying = progress_payload(job, 1, 0);
        copying.info.byte_scope = ByteProgressScope::Job;
        copying.info.total_bytes = 100 << 20;
        FileOperationController::handle_file_op_progress(&mut state, window, copying);
        assert!(!state.ui.progress_dialogs[&job].verifying);
        let copy_rate = format!("{:?}", state.ui.progress_dialogs[&job].rate);

        let verify = |processed: u64| {
            let mut p = progress_payload(job, 1, 0);
            p.info.byte_scope = ByteProgressScope::Verify;
            p.info.total_bytes = 200 << 20;
            p.info.processed_bytes = processed;
            p
        };
        FileOperationController::handle_file_op_progress(&mut state, window, verify(0));
        let entry = &state.ui.progress_dialogs[&job];
        assert!(entry.verifying);
        // The state holding only the first single observation of the verification = a different
        // thing from the observations of the copy stage.
        let after_first = format!("{:?}", entry.rate);
        assert_ne!(after_first, copy_rate, "the estimator was not restarted");

        FileOperationController::handle_file_op_progress(&mut state, window, verify(1 << 20));
        let after_second = format!("{:?}", state.ui.progress_dialogs[&job].rate);
        assert_ne!(
            after_second, after_first,
            "the second observation was not accumulated (it restarts every time)"
        );
    }

    /// The details of the job list are assembled with the move version of the heading and reasons
    /// for a move (#2621).
    ///
    /// Fails when: the copy heading / reasons appear on a verification row of a move, or the move
    /// version of the translation cannot be looked up.
    #[test]
    fn move_job_detail_uses_the_move_wording_for_verify_rows() {
        crate::tests::i18n::init_i18n();
        let report = crate::application::job_manager::TransferReport {
            unfinished: vec![crate::domain::file_system::UnfinishedItem::from_path(
                std::path::PathBuf::from("C:\\a.txt"),
                crate::domain::file_system::UnfinishedKind::VerifyMismatch,
            )],
            unfinished_src_fs: vec![],
            sources: vec![],
            nothing_matched: false,
        };
        let detail = |op| {
            FileOperationController::completed_job_record(
                crate::application::job_manager::JobId::from_raw(1),
                op,
                None,
                Ok(()),
                Some(&report),
            )
            .detail
        };
        let moved = detail(file_op::MOVE_ITEMS);
        let copied = detail(file_op::COPY_ITEMS);
        assert!(!moved.is_empty());
        assert_ne!(
            moved, copied,
            "the move has the same heading / reasons as the copy"
        );
        assert!(!moved.contains("job-list-detail"), "{moved}");
        assert!(!moved.contains("transfer-report-reason"), "{moved}");
    }

    /// When returning from verification to another stage, put the mark back and restart the
    /// estimator (#2621).
    ///
    /// Fails when: it is not put back ("(verifying)" remains until the next copy), or the
    /// estimator is not restarted when putting it back.
    #[test]
    fn verifying_flag_clears_when_copy_progress_resumes() {
        use crate::domain::file_system::ByteProgressScope;
        let (mut state, _dialog, _fs) = setup_test_state();
        let job = crate::application::job_manager::JobId::from_raw(1);
        let window = HWND(std::ptr::null_mut());

        let payload = |scope: ByteProgressScope, total: u64, processed: u64| {
            let mut p = progress_payload(job, 1, 0);
            p.info.byte_scope = scope;
            p.info.total_bytes = total;
            p.info.processed_bytes = processed;
            p
        };
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            payload(ByteProgressScope::Job, 100 << 20, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            payload(ByteProgressScope::Verify, 200 << 20, 0),
        );
        assert!(state.ui.progress_dialogs[&job].verifying);
        let verify_rate = format!("{:?}", state.ui.progress_dialogs[&job].rate);

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            payload(ByteProgressScope::Job, 100 << 20, 1 << 20),
        );
        let entry = &state.ui.progress_dialogs[&job];
        assert!(
            !entry.verifying,
            "still verifying even after returning to the copy stage"
        );
        assert_ne!(
            format!("{:?}", entry.rate),
            verify_rate,
            "the estimator was not restarted"
        );

        // Do not restart on the second Job progress after returning (do not discard every time).
        let after_first = format!("{:?}", entry.rate);
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            payload(ByteProgressScope::Job, 100 << 20, 2 << 20),
        );
        assert_ne!(
            format!("{:?}", state.ui.progress_dialogs[&job].rate),
            after_first,
            "the second observation was not accumulated (it restarts every time)"
        );
    }

    #[test]
    fn rate_line_is_empty_until_the_estimate_is_available() {
        use crate::application::transfer_rate::TransferRateEstimator;
        use crate::domain::file_system::ByteProgressScope;
        use std::time::{Duration, Instant};

        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        // The first point has zero observation time = it cannot be estimated yet. Keep the line
        // empty.
        assert_eq!(
            FileOperationController::rate_line(
                &mut est,
                base,
                &progress_info(1, 100 << 20, 0, ByteProgressScope::Job)
            ),
            ""
        );
        // Once one second has been observed, the line is filled in.
        let line = FileOperationController::rate_line(
            &mut est,
            base + Duration::from_secs(1),
            &progress_info(1, 100 << 20, 10 << 20, ByteProgressScope::Job),
        );
        assert!(
            !line.is_empty(),
            "the line stays empty although it could be estimated"
        );
    }

    #[test]
    fn rate_line_stays_empty_for_transfers_without_byte_progress() {
        use crate::application::transfer_rate::TransferRateEstimator;
        use crate::domain::file_system::ByteProgressScope;
        use std::time::{Duration, Instant};

        // An FS that notifies only item counts (WebDAV / the three simple REST ones / connection
        // file systems) has no byte amount. No matter how much time passes, it shows no speed.
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        for secs in 0..5 {
            let line = FileOperationController::rate_line(
                &mut est,
                base + Duration::from_secs(secs),
                &progress_info(5, 0, 0, ByteProgressScope::Item),
            );
            assert_eq!(line, "", "at second {secs}");
        }
    }

    #[test]
    fn rate_line_says_calculating_while_the_total_is_being_scanned() {
        use crate::application::transfer_rate::TransferRateEstimator;
        use crate::domain::file_system::ByteProgressScope;
        use std::time::{Duration, Instant};

        // A local transfer that includes folders keeps the byte values at 0 even while the
        // denominator is being scanned (#1234). Leaving this blank would stay silent, without
        // being distinguishable from a transfer that yields no values.
        let base = Instant::now();
        let mut est = TransferRateEstimator::new();
        let calculating = FileOperationController::rate_line(
            &mut est,
            base,
            &progress_info(1, 0, 0, ByteProgressScope::Calculating),
        );
        assert!(
            !calculating.is_empty(),
            "the display during the scan stays empty"
        );
        assert_ne!(
            calculating,
            FileOperationController::rate_line(
                &mut est,
                base,
                &progress_info(5, 0, 0, ByteProgressScope::Item)
            ),
            "the scan and no-byte-progress show the same display"
        );

        // When the scan ends, it switches to the speed as usual.
        est.observe(
            base,
            &progress_info(1, 100 << 20, 0, ByteProgressScope::Job),
        );
        let line = FileOperationController::rate_line(
            &mut est,
            base + Duration::from_secs(1),
            &progress_info(1, 100 << 20, 10 << 20, ByteProgressScope::Job),
        );
        assert!(!line.is_empty());
        assert_ne!(
            line, calculating,
            "still calculating even after the scan ended"
        );
    }

    /// Single-sourcing (#625): builds a MockListView with one item in the selected state. The
    /// items are supplied through the model (`set_model` resets the selection, so the check is
    /// set after that).
    fn single_selected_lv(
        name: &str,
        path: &str,
    ) -> Box<crate::tests::mocks::ui_mock::MockListView> {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;
        let items = vec![crate::domain::file_system::FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        mock_lv.checked_indices.lock().unwrap().push(0);
        mock_lv
    }

    /// Builds a MockListView with multiple items in the selected state (for the route test of the
    /// batch rename of #935).
    fn multi_selected_lv(
        entries: &[(&str, &str)],
    ) -> Box<crate::tests::mocks::ui_mock::MockListView> {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;
        let items = entries
            .iter()
            .map(|(name, path)| {
                crate::domain::file_system::FileItem::new(
                    name.to_string(),
                    PathBuf::from(path),
                    crate::domain::file_system::FileType::File,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        {
            let mut checked = mock_lv.checked_indices.lock().unwrap();
            for i in 0..entries.len() {
                checked.push(i as i32);
            }
        }
        mock_lv
    }

    /// Builds a simple plan where every item is a target of execution (`Ok`).
    fn ok_plan(entries: &[(&str, &str)]) -> crate::application::batch_rename::RenamePlan {
        use crate::application::batch_rename::{EntryStatus, RenamePlan, RenamePlanEntry};
        RenamePlan {
            entries: entries
                .iter()
                .map(|(old, new)| RenamePlanEntry {
                    old_path: PathBuf::from(format!("C:\\{old}")),
                    old_name: (*old).to_string(),
                    new_name: (*new).to_string(),
                    new_path: PathBuf::from(format!("C:\\{new}")),
                    status: EntryStatus::Ok,
                })
                .collect(),
        }
    }

    pub(super) fn setup_test_state() -> (WindowState, Arc<MockDialogService>, Arc<MockFileSystem>) {
        let dialog_service = Arc::new(MockDialogService::new());
        let file_system = Arc::new(MockFileSystem::new(vec![]));
        let history_manager = Arc::new(HistoryManager::new());
        let view_factory = Arc::new(MockViewFactory);

        let cloud_fs = Arc::new(crate::application::navigator::CloudFileSystems::new());
        let sftp_connections = crate::infrastructure::sftp_filesystem::SftpConnections::for_test();
        let ftp_connections = crate::infrastructure::ftp_filesystem::FtpConnections::for_test();
        let webdav_connections =
            crate::infrastructure::webdav_filesystem::WebDavConnections::for_test();
        let s3_connections = crate::infrastructure::s3_filesystem::S3Connections::for_test();
        let seafile_connections =
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test();
        let mega_connections = crate::infrastructure::mega_filesystem::MegaConnections::for_test();
        let wpd_devices = crate::infrastructure::wpd_filesystem::WpdDevices::for_test();
        let services = WindowServices {
            shared: None,
            job_manager: None,
            auth_services: Arc::new(crate::application::auth_services::AuthServices::new()),
            history_manager: history_manager.clone(),
            registered_folder_manager: Arc::new(
                crate::application::registered_folder_manager::RegisteredFolderManager::new(),
            ),
            tab_decoration_manager: Arc::new(
                crate::application::tab_decoration_manager::TabDecorationManager::new(),
            ),
            config_repository: None,
            tag_repository: None,
            tab_set_repository: None,
            folder_size_cache: None,
            folder_size_cache_repository: None,
            file_system: file_system.clone(),
            shell_fs: file_system.clone(),
            cloud_fs: cloud_fs.clone(),
            sftp_connections: sftp_connections.clone(),
            ftp_connections: ftp_connections.clone(),
            webdav_connections: webdav_connections.clone(),
            s3_connections: s3_connections.clone(),
            seafile_connections: seafile_connections.clone(),
            mega_connections: mega_connections.clone(),
            wpd_devices: wpd_devices.clone(),
            file_operation_notifier: Arc::new(
                crate::tests::mocks::service_mock::CapturingFileOperationNotifier::new(),
            ),
            list_directory_notifier: Arc::new(
                crate::application::job_manager::NoopListDirectoryNotifier,
            ),
            tree_expansion_notifier: Arc::new(
                crate::application::job_manager::NoopTreeExpansionNotifier,
            ),
            role_resolved_notifier: Arc::new(
                crate::application::job_manager::NoopRoleResolvedNotifier,
            ),
            sort_done_notifier: Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            preview_ready_notifier: Arc::new(
                crate::application::job_manager::NoopPreviewReadyNotifier,
            ),
            shortcut_resolved_notifier: Arc::new(
                crate::application::job_manager::NoopShortcutResolvedNotifier,
            ),
            duplicate_name_resolved_notifier: Arc::new(
                crate::application::job_manager::NoopDuplicateNameResolvedNotifier,
            ),
            folder_size_notifier: Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
            metadata_scan_notifier: Arc::new(
                crate::application::job_manager::NoopMetadataScanNotifier,
            ),
            info_metadata_notifier: Arc::new(
                crate::application::job_manager::NoopInfoMetadataNotifier,
            ),
            info_links_notifier: Arc::new(crate::application::job_manager::NoopInfoLinksNotifier),
            link_info_reader: Arc::new(crate::infrastructure::link_info::NativeLinkInfoReader),
            preview_resolver: Arc::new(
                crate::infrastructure::preview_resolver::NativePreviewResolver::new(),
            ),
            shortcut_resolver: Arc::new(crate::infrastructure::shortcut::NativeShortcutResolver),
            role_resolver: Arc::new(
                crate::infrastructure::system_icon::DefaultRoleResolver::default(),
            ),
            thumbnail_resolver: Arc::new(crate::infrastructure::thumbnail::ThumbnailResolver::new()),
            sync_status_resolver: Arc::new(crate::infrastructure::sync_status::SyncStatusResolver),
            zone_id_resolver: Arc::new(crate::infrastructure::zone_identifier::ZoneIdResolver),
            metadata_resolver: Arc::new(crate::infrastructure::item_metadata::MetadataResolver),
            overlay_providers: Arc::new(
                crate::application::overlay_provider::OverlayProviderRegistry::new(),
            ),
            archive_factory: Box::new(
                crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl::for_tests(
                ),
            ),
            archive_providers: vec![],
            archive_encoding: Arc::new(
                crate::application::archive_encoding::ArchiveEncoding::default(),
            ),
            archive_password: Arc::new(crate::application::archive_password::ArchivePassword::new()),
            dialog_service: dialog_service.clone(),
            view_factory,
            jump_list_publisher: Arc::new(crate::domain::jump_list::NoopJumpListPublisher),
            published_jump_list: None,
            jump_list_recent_enabled: true,
        };

        let initial_pane = crate::presentation::components::pane::Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            file_system.clone(),
            file_system.clone(),
            cloud_fs.clone(),
            Arc::new(crate::application::auth_services::AuthServices::new()),
            sftp_connections.clone(),
            ftp_connections.clone(),
            webdav_connections.clone(),
            s3_connections.clone(),
            seafile_connections.clone(),
            mega_connections.clone(),
            wpd_devices.clone(),
            Box::new(
                crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl::for_tests(
                ),
            ),
            vec![],
            services.tab_decoration_manager.clone(),
        );

        let ui = UIState {
            pane_manager: PaneManager::new(initial_pane),
            tree_view_state: TreeViewState::default(),
            layout_state: LayoutState::default(),
            ui_components: UIComponents::default(),
            theme_state: ThemeState::new(crate::presentation::theme::Theme::new(&None)),
            search_state: SearchState::default(),
            pending_prefix: Default::default(),
            migemo: Default::default(),
            disk_space: Default::default(),
            drive_cycle_seq: 0,
            drive_cycle_pending: None,
            home_load: Default::default(),
            folder_existence: Default::default(),
            fs_event_stat: Default::default(),
            wpd_device_watch: Default::default(),
            main_window: None,
            processing_tasks_count: 0,
            progress_dialogs: Default::default(),
            current_op_label: None,
            pending_op_labels: Default::default(),
            job_history: Default::default(),
            pending_apply_view_props: Default::default(),
            pending_unblock: Default::default(),
            pending_folder_sync: Default::default(),
            pending_file_verify: Default::default(),
            pending_create_checksum: Default::default(),
            pending_verify_checksum: Default::default(),
            pending_analyze_text: Default::default(),
            pending_convert_text: Default::default(),
            pending_rotate_images: Default::default(),
            pending_transfer_report: Default::default(),
            archive_prompt: Default::default(),
            folder_size: None,
            pending_duplicate_scan: Default::default(),
            pending_export_list: Default::default(),
            pending_create_dirs: Default::default(),
            pending_create_files: Default::default(),
            pending_copy_dir_tree: Default::default(),
            pending_compare_mark: Default::default(),
            pending_diff_fetch: Default::default(),
            remote_edits: Default::default(),
            queued_properties: Default::default(),
            remote_opens: Default::default(),
            pending_filtered_delete: Default::default(),
            pending_paste_move: Default::default(),
            pending_paste_temp: Default::default(),
            pending_move_into_new_dir: Default::default(),
            pending_enter_created_dir: Default::default(),
            command_sequence: None,
            last_focused_hwnd: None,
            toast_manager: None,
            roles_updater: crate::application::roles_updater::ViewportRolesUpdater::new(),
            tip_thumb_job: None,
            panels: Vec::new(),
            dir_watchers: Vec::new(),
            search_watchers: Vec::new(),
            watch: Default::default(),
            nav_sync: None,
            global_hide: Default::default(),
            applied_view: Default::default(),
            icons: Default::default(),
            tree_watch: Default::default(),
            undo: Default::default(),
            active_shell_menu: None,
            clipboard: Default::default(),
            file_colors: Default::default(),
            overlay_badges: Default::default(),
            overlay_scan: Default::default(),
            tags: Default::default(),
            in_flight_shortcut: None,
            in_flight_duplicate_name: None,
            frozen_drag_source: None,
            pinned_drag_source: None,
            mark_memory: None,
        };

        (WindowState { ui, services }, dialog_service, file_system)
    }

    #[test]
    fn test_handle_delete_cancel() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        // Set up selection
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Mock selection empty -> should return early
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        // No dialog should be shown if no paths selected
        assert!(
            dialog_service
                .delete_confirm_results
                .lock()
                .unwrap()
                .is_empty()
        );
    }

    /// Rename (`F2` / `R`) with no selection returns without opening the dialog and doing
    /// anything.
    ///
    /// The old test looked only at "does not crash" (#894), so it stayed green even if the guard
    /// came off, the dialog opened, and even a rename job was submitted. "Not opened" is
    /// observed by **queuing the dialog result and checking that it is not consumed**.
    #[test]
    fn test_handle_rename_no_selection() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        // The initial pane has no list_view set = zero selection.
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        // If the guard is broken, this result is consumed and a rename job runs.
        dialog_service.push_rename_result(Some("new.txt".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        // The single rename dialog is not opened = the result queue remains untouched.
        assert_eq!(
            dialog_service.rename_results.lock().unwrap().len(),
            1,
            "the rename dialog must not be opened with zero selection"
        );
        // It does not branch to the batch rename (#935) either.
        assert!(dialog_service.batch_rename_items.lock().unwrap().is_empty());
        // Neither a job nor an Undo context is born.
        assert_eq!(state.ui.processing_tasks_count, 0);
        assert!(state.ui.undo.pending.is_empty());
    }

    #[test]
    fn test_handle_delete_cancel_with_selection() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        // Set up selection
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("test.txt", "C:\\test.txt"));

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Inject dialog result: false (Cancel)
        dialog_service.push_delete_confirm_result(false);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        // Verify no tasks started
        assert_eq!(state.ui.processing_tasks_count, 0);
        assert!(
            dialog_service
                .delete_confirm_results
                .lock()
                .unwrap()
                .is_empty()
        );
    }

    /// #463: the delete confirmation dialog is given `FileItem.name` (the real name), not the
    /// path-derived `file_name()`. This guarantees that even on an FS such as Google Drive, where
    /// the path is `gdrive://{id}` and does not match the display name, the real file name is
    /// shown rather than the opaque file_id.
    #[test]
    fn test_handle_delete_uses_display_name_not_path() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        // Set up selection: an item whose display name and path do not match (equivalent to GD)
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view =
            Some(single_selected_lv("real_name.txt", "gdrive://opaqueid123"));

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Even if canceled, the names at the time of the dialog call are recorded
        dialog_service.push_delete_confirm_result(false);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        let names = dialog_service.delete_confirm_names.lock().unwrap().clone();
        assert_eq!(names, vec!["real_name.txt".to_string()]);
    }

    /// Swaps the current location of the active pane for a read-only FS (equivalent to an
    /// archive).
    fn make_pane_read_only(state: &mut WindowState) {
        use crate::tests::mocks::MockReadOnlyFs;
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));
    }

    /// Prepares a list with one item selected in a read-only pane (for verifying the guard of
    /// #1328).
    fn read_only_pane_with_selection() -> (WindowState, Arc<MockDialogService>) {
        let (mut state, dialog_service, _fs) = setup_test_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(single_selected_lv("test.txt", "C:\\test.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        make_pane_read_only(&mut state);
        (state, dialog_service)
    }

    /// Deletion in a read-only location (an archive, etc.) must be rejected **before the
    /// confirmation dialog is shown** (#1328).
    ///
    /// Without the guard, it went on to the job layer after the delete confirmation was answered
    /// and failed with an `Unsupported` I/O error. After queuing a "Yes", the test checks that the
    /// dialog is never opened once — that the return value remains unconsumed is the proof that
    /// it was not opened.
    #[test]
    fn read_only_fs_blocks_delete_before_the_confirm_dialog() {
        let (mut state, dialog_service) = read_only_pane_with_selection();
        dialog_service.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            dialog_service
                .delete_confirm_names
                .lock()
                .unwrap()
                .is_empty(),
            "the confirmation dialog must not be opened"
        );
        assert!(
            !dialog_service
                .delete_confirm_results
                .lock()
                .unwrap()
                .is_empty(),
            "the queued return value is not consumed = the dialog was not opened"
        );
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    /// Permanent deletion (#862) must likewise be rejected before the confirmation dialog
    /// (#1328). This prevents the guard from being missing at only the entrance on the
    /// irreversible side.
    #[test]
    fn read_only_fs_blocks_permanent_delete_before_the_confirm_dialog() {
        let (mut state, dialog_service) = read_only_pane_with_selection();
        dialog_service.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths_permanently(s, w)
        });

        assert!(
            dialog_service
                .delete_confirm_names
                .lock()
                .unwrap()
                .is_empty(),
            "the confirmation dialog must not be opened"
        );
    }

    /// Renaming in a read-only location must also be rejected **before the dialog is shown**
    /// (#1328).
    #[test]
    fn read_only_fs_blocks_rename_before_the_dialog() {
        let (mut state, dialog_service) = read_only_pane_with_selection();
        dialog_service.push_rename_result(Some("renamed.txt".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        assert!(
            dialog_service.rename_calls.lock().unwrap().is_empty(),
            "the rename dialog must not be opened"
        );
    }

    /// Builds the state where a folder of the real hierarchy (`C:\dir\sub`) is selected in the
    /// tree.
    ///
    /// **Giving it a parent node is the point.** A root node is treated as a pseudo node such as a
    /// section heading and `is_renamable_tree_node` returns false (#1050), so the rename becomes
    /// a no-op before the guard.
    fn with_selected_tree_node(state: &mut WindowState) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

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
        let tv = MockTreeView::new(vec![dir_item("C:\\dir", "dir")]);
        tv.expand_node(0);
        let children =
            TreeViewOperation::set_children(&tv, 0, vec![dir_item("C:\\dir\\sub", "sub")]);
        let sub = children[0];
        TreeViewOperation::select_node(&tv, sub);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from("C:\\dir")));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(sub, VirtualPath::Physical(PathBuf::from("C:\\dir\\sub")));
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
    }

    /// When the **tree** has focus, the execution-side guard must let it through even if the
    /// active pane is read-only (#1328, review finding of PR #1543 / #1545).
    ///
    /// The target in the tree can point to a place different from the active pane (deleting a
    /// local folder in the tree while an archive stays open, etc.). The FS used for the judgment
    /// is looked up from the **path of the target node** (#1545), so here it is a local writable
    /// FS, and the read-only state of the pane is irrelevant. Previously the same result was
    /// obtained by "skipping the judgment because the target FS is not fixed", but that also let
    /// read-only nodes of the tree straight through.
    #[test]
    fn read_only_pane_does_not_block_delete_when_the_tree_has_focus() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        with_selected_tree_node(&mut state);
        make_pane_read_only(&mut state);

        // Queue a cancel (only checking that it proceeds as far as the dialog, without actually
        // deleting).
        dialog_service.push_delete_confirm_result(false);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert_eq!(
            dialog_service.delete_confirm_names.lock().unwrap().clone(),
            vec!["sub".to_string()],
            "deleting a tree target proceeds as far as the confirmation dialog even with a read-only pane open"
        );
    }

    /// Conversely, if **the tree node itself is read-only**, deletion must stop before the
    /// confirmation dialog even if the active pane is writable (#1545).
    ///
    /// This is exactly the hole #1545 filled. Previously the whole judgment was skipped on the
    /// grounds that "the target FS is not fixed when the tree has focus", so even a read-only node
    /// proceeded to the confirmation dialog and the job failed after it was answered (the symptom
    /// that #1328 was supposed to have removed). Now that the FS of the target node is looked up,
    /// it can be rejected up front regardless of where the focus is.
    #[test]
    fn read_only_tree_node_blocks_delete_even_when_the_pane_is_writable() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let (mut state, dialog_service, _fs) = setup_test_state();

        // The "Drives" section heading is a synthetic view with no real FS and does not support
        // writing. Leave the pane side (`C:\`) writable.
        let section = "drives://";
        let tv = MockTreeView::new(vec![FileItem::new(
            "ドライブ".to_string(),
            PathBuf::from(section),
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
            .insert(0, VirtualPath::Physical(PathBuf::from(section)));
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;

        dialog_service.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths(s, w)
        });

        assert!(
            dialog_service
                .delete_confirm_names
                .lock()
                .unwrap()
                .is_empty(),
            "the confirmation dialog must not be opened for a read-only tree node"
        );
    }

    /// A deletion called with the target FS **specified explicitly** (the result dialog route of
    /// the duplicate file search #879) must apply the read-only guard wherever the focus is
    /// (#1328, review finding of PR #1543).
    ///
    /// The FS passed in is the FS of the very target captured at scan time, so there is no reason
    /// to skip by focus. Treating it like the selection-derived entrance would let the judgment
    /// slip through merely because the user moved the focus to the tree during the scan, and the
    /// symptom of #1328, "the job fails after the confirmation dialog", would return.
    #[test]
    fn explicit_target_fs_is_guarded_even_when_the_tree_has_focus() {
        use crate::tests::mocks::MockReadOnlyFs;

        let (mut state, dialog_service, _fs) = setup_test_state();
        with_selected_tree_node(&mut state); // The focus is on the tree
        // The active pane stays writable — this shows the skip is not "focus-derived".
        let scanned_fs = Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![])));

        dialog_service.push_delete_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_delete_paths_with_fs(
                s,
                vec![(PathBuf::from("C:\\dup\\a.txt"), "a.txt".to_string())],
                scanned_fs,
                w,
                false,
            )
        });

        assert!(
            dialog_service
                .delete_confirm_names
                .lock()
                .unwrap()
                .is_empty(),
            "if the explicitly specified target FS is read-only, the confirmation dialog is not shown regardless of focus"
        );
    }

    /// Renaming likewise must not be rejected by whether the active pane allows it when the tree
    /// has focus (#1328).
    #[test]
    fn read_only_pane_does_not_block_rename_when_the_tree_has_focus() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        with_selected_tree_node(&mut state);
        make_pane_read_only(&mut state);

        dialog_service.push_rename_result(None); // Cancel
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        assert_eq!(
            dialog_service.rename_calls.lock().unwrap().clone(),
            vec!["sub".to_string()],
            "renaming a tree target proceeds as far as the dialog even with a read-only pane open"
        );
    }

    /// A new folder must also be rejected **before the dialog that asks for the name is shown**
    /// (#1328).
    ///
    /// The menu and the command bar are grayed out by `needs_writable_real_dest`, but a key
    /// assigned through `[keybindings]` sends `WM_COMMAND` directly and arrives here.
    #[test]
    fn read_only_fs_blocks_new_folder_before_the_input_dialog() {
        let (mut state, dialog_service) = read_only_pane_with_selection();
        dialog_service.push_create_dir_result(Some(("newdir", false)));

        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });

        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "the input dialog must not be opened"
        );
    }

    // ─── New folder creation + moving the selected items (#1412) ───────────

    /// Places one node in the tree and selects it (the caller switches the focus).
    fn select_tree_node(state: &mut WindowState, path: &str, name: &str) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let item = FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        );
        let tv = MockTreeView::new(vec![item]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from(path)));
    }

    /// Prepares a list with one item selected for the new folder creation (with a job manager).
    fn pane_with_selection_for_create_dir() -> (WindowState, Arc<MockDialogService>) {
        let (mut state, dialog_service, _fs) = setup_test_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(single_selected_lv("test.txt", "C:\\test.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        (state, dialog_service)
    }

    /// From the call record of the new folder creation dialog, extracts **only the part about the
    /// move row**: `(whether the move was offered, the initial check state of the move)`.
    ///
    /// The entry row (#1483) always appears regardless of the selection, so if a test that looks
    /// at the presentation rule of the move took on its value as well, the subject would blur.
    /// The initial value of the entry is checked separately by
    /// [`create_dir_remembers_whether_to_enter_the_new_folder`].
    fn move_checkbox_calls(
        dialog_service: &crate::tests::mocks::service_mock::MockDialogService,
    ) -> Vec<(bool, bool)> {
        dialog_service
            .create_dir_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(offer_move, move_checked, _enter_checked)| (*offer_move, *move_checked))
            .collect()
    }

    /// "Move the selected items into it" is offered only **when the list has focus and
    /// there is a selection** (#1412). When opened from the dedicated command, the check is on
    /// from the start.
    ///
    /// The reason the tree is excluded is as in the implementation comment — the selection in the
    /// tree is "that place itself", and it could end up putting itself or an ancestor into a
    /// folder created directly under the current location. It also pins down that the offering
    /// side and `needs_writable_and_list_target` (whether the menu is enabled) follow the same
    /// rule.
    #[test]
    fn the_move_checkbox_is_offered_only_for_a_list_selection() {
        // The list has a selection -> offered (no initial check).
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(None);
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        assert_eq!(move_checkbox_calls(&dialog_service), [(true, false)]);

        // The dedicated command (proposed in #1340) -> the check is on from the start.
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(None);
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir_with_selection(w)
        });
        assert_eq!(move_checkbox_calls(&dialog_service), [(true, true)]);

        // The tree has focus -> not offered (the check is not on even when opened from the
        // dedicated command). **Also make a node actually selected on the tree side** — leaving
        // this empty would pass as "not offered because there is no target", and even an
        // implementation that ignores the focus would go green.
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        select_tree_node(&mut state, "C:\\dir", "dir");
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        assert!(
            crate::presentation::windows::window_state::TreeController::get_tree_selected_boundary_item(&state)
                .is_some(),
            "an empty tree target makes this no check (`selection_operation_entries` reads this)"
        );
        dialog_service.push_create_dir_result(None);
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir_with_selection(w)
        });
        assert_eq!(move_checkbox_calls(&dialog_service), [(false, false)]);

        // The selection is empty -> not offered.
        let (mut state, dialog_service, _fs) = setup_test_state();
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        dialog_service.push_create_dir_result(None);
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        assert_eq!(move_checkbox_calls(&dialog_service), [(false, false)]);
    }

    /// The rule for showing the checkbox **must not disagree** with whether the menu is enabled
    /// (`needs_writable_and_list_target`) (#1412).
    ///
    /// The same kind of rule is held in 2 places, so fixing one leaves the other behind (the
    /// pattern of #1753). Here "if it is offered, the menu can always be pressed" is pinned — the
    /// reverse (it can be pressed but is not offered) is allowed. Both sides leave out a focus on
    /// `..` (the parent directory) since #3049, but the menu side is a hot path that runs every
    /// time the selection moves and only asks whether a target exists, so the execution side,
    /// which builds the actual item list, stays the more precise one.
    #[test]
    fn offering_the_checkbox_implies_the_menu_command_is_enabled() {
        use crate::presentation::command_registry::enabled;
        use crate::presentation::components::menu;

        let cases: Vec<(&str, WindowState)> = vec![
            ("list selection", pane_with_selection_for_create_dir().0),
            ("選択が無い", setup_test_state().0),
            ("the tree has focus", {
                let (mut s, _) = pane_with_selection_for_create_dir();
                select_tree_node(&mut s, "C:\\dir", "dir");
                s.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
                s
            }),
        ];
        let mut offered_at_least_once = false;
        for (why, mut state) in cases {
            if why == "選択が無い" {
                state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
            }
            let offered = FileOperationController::can_offer_move_into_new_dir(&state);
            let menu_enabled = enabled(
                menu::IDM_DIR_NEW_WITH_SELECTION,
                &super::StatusUiController::command_context(&state),
            );
            offered_at_least_once |= offered;
            assert!(
                !offered || menu_enabled,
                "{why}: the checkbox is offered but the menu cannot be pressed"
            );
        }
        assert!(
            offered_at_least_once,
            "if nothing is ever offered, this is no check of the implication"
        );
    }

    /// Checking the box and confirming notes a follow-up move tied to the creation job (#1412).
    ///
    /// What is noted is **the item sequence resolved at submission**. An implementation that
    /// re-reads the selection at completion could have the selection moved by the re-listing that
    /// runs in between, and it would also no longer be "the items that were selected when the
    /// command was launched".
    #[test]
    fn checking_the_move_registers_the_follow_up_transfer() {
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some(("newdir", true)));

        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });

        let pending = state
            .ui
            .pending_move_into_new_dir
            .values()
            .next()
            .expect("the follow-up move was not noted");
        assert_eq!(pending.name, "newdir");
        assert_eq!(
            pending
                .sources
                .iter()
                .map(|s| s.path.clone())
                .collect::<Vec<_>>(),
            vec![PathBuf::from("C:\\test.txt")]
        );

        // Without the check, nothing is noted.
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some(("newdir", false)));
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        assert!(state.ui.pending_move_into_new_dir.is_empty());
    }

    // ─── Dispatch of the batch folder creation (#1365) ──────────────────────

    /// Returns the counts of notes after closing the new folder creation dialog with
    /// `(input, whether to move)`: `(the receiver for the batch creation result, the follow-up
    /// move)`.
    fn create_dir_routing(typed: &str, move_selection: bool) -> (usize, Vec<String>) {
        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some((typed, move_selection)));
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        (
            state.ui.pending_create_dirs.len(),
            state
                .ui
                .pending_move_into_new_dir
                .values()
                .map(|p| p.name.clone())
                .collect(),
        )
    }

    /// Input containing multiple items or hierarchy is dispatched to one batch creation job, and a
    /// name with no separator to the conventional single creation (#1365). Passing even a name
    /// with no separator through the interpreter would be a regression that rejects names that
    /// could be created on the cloud (containing `?`, etc.), so it also pins down that they stay
    /// on the single-creation side.
    #[test]
    fn bulk_input_is_routed_to_one_create_dirs_job() {
        assert_eq!(create_dir_routing("a|b\\c", false).0, 1, "multiple items");
        assert_eq!(
            create_dir_routing("a\\b", false).0,
            1,
            "hierarchy of one item"
        );
        assert_eq!(
            create_dir_routing("x\r\ny", false).0,
            1,
            "newline-separated"
        );
        assert_eq!(create_dir_routing("newdir", false).0, 0, "no separator");
        assert_eq!(
            create_dir_routing(" a |", false).0,
            0,
            "folds into one name"
        );
    }

    /// Hierarchical input of one item is created by the batch creation job even when accompanied by
    /// a move (it creates level by level, so even on a cloud that allows `\` in names it does not
    /// become one name), and the note of the move is attached to the same job under the
    /// per-hierarchy name (#1365). If a move is chosen with multiple items, the move destination
    /// cannot be decided, so **nothing is created**.
    #[test]
    fn moving_the_selection_needs_a_single_bulk_entry() {
        assert_eq!(
            create_dir_routing("sub/leaf", true),
            (1, vec!["sub\\leaf".to_string()])
        );
        assert_eq!(create_dir_routing("a|b", true), (0, Vec::new()));
    }

    /// The destination of "open" and "move" for hierarchical input of one item (#1365) is built one
    /// level at a time from the real path of that level. An implementation that passes `a\b` whole
    /// to `join` would, on a connection file system, make a child of one name containing `\`.
    #[test]
    fn the_created_location_is_built_one_segment_at_a_time() {
        use crate::domain::virtual_path::VirtualPath;

        let parent = VirtualPath::from_string("sftp://user@host:22/home/u");
        let got = operations::created_dir_location(
            &parent,
            &[PathBuf::from("/home/u/a"), PathBuf::from("/home/u/a/b")],
            "a\\b",
        );
        let expected = parent
            .join("a")
            .and_then(|a| a.join("b"))
            .expect("sftp can build a child by name");
        assert_eq!(got.to_canonical_url(), expected.to_canonical_url());
    }

    /// On an id-based cloud, the intermediate levels are also stacked into the chain with their
    /// **real id** (#1365). Stacking a name into the id field would make the place reached by
    /// going back with `..` or the breadcrumbs list an id that does not exist (the completion of
    /// each provider covers only the single-level case).
    #[test]
    fn the_created_location_keeps_the_real_id_of_intermediate_segments() {
        use crate::domain::virtual_path::VirtualPath;

        let parent = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let got = operations::created_dir_location(
            &parent,
            &[PathBuf::from("id-a"), PathBuf::from("id-b")],
            "a\\b",
        );
        let VirtualPath::GoogleDrive { segments } = got else {
            panic!("it must be a Google Drive location: {got:?}");
        };
        assert_eq!(
            segments,
            vec![
                ("root".to_string(), "Google Drive".to_string()),
                ("id-a".to_string(), "a".to_string()),
                ("id-b".to_string(), "b".to_string()),
            ]
        );
    }

    /// Input that cannot be interpreted (`..`, an absolute path) submits nothing (#1365). It is
    /// checked with the move chosen because an implementation that passed straight through to
    /// the single creation would leave the note of the move and be told apart.
    #[test]
    fn invalid_bulk_input_submits_nothing() {
        assert_eq!(create_dir_routing("a\\..", true), (0, Vec::new()));
        assert_eq!(create_dir_routing("\\abs", true), (0, Vec::new()));
    }

    /// The destination is the **location actually created** that the completion notification
    /// carries (#1412).
    ///
    /// Using a synthesized `{parent}/{name}` would make the destination the pre-normalization path
    /// locally, and an ID that does not exist on an ID-based cloud (the convention of
    /// `WritableFileSystem::create_dir`). Here, on the premise that the FS returned a path
    /// **different** from the input, the test checks that it becomes the destination.
    #[test]
    fn the_follow_up_move_targets_the_path_the_filesystem_reported() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some(("newdir", true)));
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        let job_id = *state
            .ui
            .pending_move_into_new_dir
            .keys()
            .next()
            .expect("the follow-up move was not noted");

        FileOperationController::handle_file_op_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            CompletePayload {
                subjects: None,
                job_id,
                op_type: crate::application::job_manager::file_op::CREATE_DIR,
                result: Ok(()),
                transfer_undo: Some(crate::application::job_manager::TransferUndoInfo {
                    virtual_trash_fs: None,
                    trash_gone: Vec::new(),
                    removed_sources: Default::default(),
                    ensured_dirs: Default::default(),
                    virtual_trashed: Vec::new(),
                    links: Default::default(),
                    items: vec![(PathBuf::from("C:\\"), PathBuf::from("C:\\actually-created"))],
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
                    unarrived: Vec::new(),
                    exact_sent_dirs: Default::default(),
                    arrived_names: Default::default(),
                    partly_arrived: Vec::new(),
                    merged_arrivals: Vec::new(),
                    renamed_below: Default::default(),
                    gone_sources: Vec::new(),
                }),
                transfer_report: None,
            },
        );

        assert!(
            state.ui.pending_move_into_new_dir.is_empty(),
            "the note is removed regardless of the outcome"
        );
        let transfer = state
            .ui
            .undo
            .pending
            .values()
            .find_map(|ctx| match ctx {
                JobHistoryContext::ForwardTransfer(pt) => Some(pt),
                _ => None,
            })
            .expect("the move was not submitted");
        assert_eq!(transfer.dest_dir, PathBuf::from("C:\\actually-created"));
        assert!(transfer.is_move);
    }

    /// If the creation fails, no move is done (#1412). That is natural since there is no
    /// destination, but the note is removed.
    #[test]
    fn a_failed_create_drops_the_follow_up_move() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some(("newdir", true)));
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        let job_id = *state.ui.pending_move_into_new_dir.keys().next().unwrap();

        FileOperationController::handle_file_op_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            CompletePayload {
                subjects: None,
                job_id,
                op_type: crate::application::job_manager::file_op::CREATE_DIR,
                result: Err(AppError::Unknown("already exists".to_string().into())),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        assert!(state.ui.pending_move_into_new_dir.is_empty());
        assert!(
            !state
                .ui
                .undo
                .pending
                .values()
                .any(|ctx| matches!(ctx, JobHistoryContext::ForwardTransfer(_))),
            "a move was submitted although the creation failed"
        );
    }

    /// If it succeeded but the path of the created item is not carried, **no** move is done
    /// (#1412).
    ///
    /// Substituting a synthesized path would throw it at a nonexistent location on an ID-based
    /// cloud.
    #[test]
    fn a_created_dir_without_a_reported_path_does_not_move_anything() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let (mut state, dialog_service) = pane_with_selection_for_create_dir();
        dialog_service.push_create_dir_result(Some(("newdir", true)));
        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });
        let job_id = *state.ui.pending_move_into_new_dir.keys().next().unwrap();

        FileOperationController::handle_file_op_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            CompletePayload {
                subjects: None,
                job_id,
                op_type: crate::application::job_manager::file_op::CREATE_DIR,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        assert!(
            !state
                .ui
                .undo
                .pending
                .values()
                .any(|ctx| matches!(ctx, JobHistoryContext::ForwardTransfer(_))),
            "a move was submitted although there is no path of the created item"
        );
    }

    /// Even for a selection where the move cannot hold, **the folder is still created** (#1412).
    ///
    /// Typing the same name as the selected folder makes the destination the selected item itself
    /// (`IntoSelfOrChild`). The judgment goes through the same `evaluate_drop` as drag and drop.
    /// Calling off the creation together with it here would throw away the name the user typed
    /// (the existing policy of not automatically rolling back a partial failure).
    #[test]
    fn a_move_that_cannot_run_still_creates_the_folder() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(single_selected_lv("sub", "C:\\sub"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        // The same name as the selected `C:\sub` -> the destination becomes the selected item
        // itself.
        dialog_service.push_create_dir_result(Some(("sub", true)));

        with_modal_pump(&mut state, |_, w| {
            FileOperationController::handle_create_dir(w)
        });

        assert!(
            state.ui.pending_move_into_new_dir.is_empty(),
            "a move whose destination is itself must not be noted"
        );
        assert_eq!(
            state.ui.processing_tasks_count, 1,
            "the creation itself should be submitted"
        );
    }

    /// Tests around "open this folder after creation" (#1483).
    ///
    /// The entry rides on the same completion notification as the move (#1412), so this also pins
    /// down that **both work independently**.
    mod entering_the_created_folder {
        use super::*;
        use crate::application::job_manager::{JobId, JobManager};
        use crate::domain::config::ConfigStore;
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::CapturingListNotifier;
        use std::sync::mpsc;

        /// The "location actually created" that the completion notification carries. The point is
        /// that it is a **spelling that cannot be synthesized from the typed name** — an
        /// implementation that assembles `{parent}/{name}` fails here.
        const REPORTED: &str = "C:\\actually-created";
        const TYPED_NAME: &str = "newdir";

        /// Installs a `JobManager` that can observe the paths of listing requests.
        ///
        /// "Whether it navigated" can be seen only here — `prepare_set_path` does not rewrite the
        /// current path and is fixed only after waiting for the listing to complete, so peeking at
        /// the state does not show the navigation.
        fn attach_capturing_job_manager(state: &mut WindowState) -> mpsc::Receiver<VirtualPath> {
            let (tx, rx) = mpsc::channel();
            state.services.job_manager = Some(JobManager::new_with_ui_delegate(
                state.services.file_operation_notifier.clone(),
                Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
                Arc::new(CapturingListNotifier::new(tx)),
                Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
                Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
                Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
                Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
                Arc::new(crate::application::job_manager::NoopShortcutResolvedNotifier),
                Arc::new(crate::application::job_manager::NoopDuplicateNameResolvedNotifier),
                Arc::new(crate::application::job_manager::NoopFolderSizeNotifier),
                state.services.archive_password.clone(),
            ));
            rx
        }

        /// The `JobId` of the submitted creation job. It is taken from the history side so it can
        /// be looked up whether or not a note exists (so the control case where neither the entry
        /// nor the move was chosen can be written in the same form).
        fn submitted_job(state: &WindowState) -> JobId {
            *state
                .ui
                .undo
                .pending
                .keys()
                .next()
                .expect("the creation job was not submitted")
        }

        /// Collects all the listing requests that arrived.
        ///
        /// The point is to **drop the sender and then read to the end**. Discarding the
        /// `JobManager` closes the channel as soon as the running listings finish, so "no more
        /// will come" can be settled without relying on a fixed wait (#1689 — a deadline cut by
        /// seconds becomes a load test regardless of what the writer intended).
        fn drain(state: &mut WindowState, rx: &mpsc::Receiver<VirtualPath>) -> Vec<VirtualPath> {
            state.services.job_manager = None;
            rx.iter().collect()
        }

        fn complete_create(
            state: &mut WindowState,
            job_id: JobId,
            reported: Option<&str>,
            succeeded: bool,
        ) {
            FileOperationController::handle_file_op_complete(
                state,
                HWND(std::ptr::null_mut()),
                CompletePayload {
                    subjects: None,
                    job_id,
                    op_type: crate::application::job_manager::file_op::CREATE_DIR,
                    result: if succeeded {
                        Ok(())
                    } else {
                        Err(AppError::Unknown("already exists".to_string().into()))
                    },
                    transfer_undo: reported.map(|created| {
                        crate::application::job_manager::TransferUndoInfo {
                            virtual_trash_fs: None,
                            trash_gone: Vec::new(),
                            removed_sources: Default::default(),
                            ensured_dirs: Default::default(),
                            virtual_trashed: Vec::new(),
                            links: Default::default(),
                            items: vec![(PathBuf::from("C:\\"), PathBuf::from(created))],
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
                            unarrived: Vec::new(),
                            exact_sent_dirs: Default::default(),
                            arrived_names: Default::default(),
                            partly_arrived: Vec::new(),
                            merged_arrivals: Vec::new(),
                            renamed_below: Default::default(),
                            gone_sources: Vec::new(),
                        }
                    }),
                    transfer_report: None,
                },
            );
        }

        /// Runs from confirming in the dialog to the creation completing, and collects the paths of
        /// the submitted listing requests.
        fn run_create(
            move_selection: bool,
            enter_created: bool,
            reported: Option<&str>,
            succeeded: bool,
        ) -> (WindowState, Vec<VirtualPath>) {
            let (mut state, dialog_service) = pane_with_selection_for_create_dir();
            let listings = attach_capturing_job_manager(&mut state);
            dialog_service.push_create_dir_result_entering(Some((
                TYPED_NAME,
                move_selection,
                enter_created,
            )));

            with_modal_pump(&mut state, |_, w| {
                FileOperationController::handle_create_dir(w)
            });
            let job_id = submitted_job(&state);
            complete_create(&mut state, job_id, reported, succeeded);

            let seen = drain(&mut state, &listings);
            (state, seen)
        }

        /// The creation completing also triggers an all-pane re-listing, so look at **"whether it
        /// is among them"** (not at the count).
        fn entered(listings: &[VirtualPath]) -> bool {
            listings
                .iter()
                .any(|p| p.to_path_buf() == Path::new(REPORTED))
        }

        /// That it did not go to the synthesized `{parent}/{name}`.
        fn used_synthesized_path(listings: &[VirtualPath]) -> bool {
            listings
                .iter()
                .any(|p| p.to_path_buf() == PathBuf::from("C:\\").join(TYPED_NAME))
        }

        /// Checking the box and confirming navigates to the **real path the completion
        /// notification carries** (#1483).
        ///
        /// Using a synthesized `{parent}/{name}` would go to open the pre-normalization path
        /// locally, and an ID that does not exist on an ID-based cloud (the convention of
        /// `WritableFileSystem::create_dir`). Here, on the premise that the FS returned a path
        /// **different** from the input, the test checks that it becomes the navigation target.
        #[test]
        fn entering_navigates_to_the_path_the_filesystem_reported() {
            let (state, listings) = run_create(false, true, Some(REPORTED), true);
            assert!(
                entered(&listings),
                "did not navigate to the reported real path: {listings:?}"
            );
            assert!(
                !used_synthesized_path(&listings),
                "must not navigate to the synthesized {{parent}}/{{name}}"
            );
            assert!(
                state.ui.pending_enter_created_dir.is_empty(),
                "the note is removed regardless of the outcome"
            );
        }

        /// Without the check, it does not navigate (control).
        #[test]
        fn leaving_the_box_unchecked_stays_put() {
            let (state, listings) = run_create(false, false, Some(REPORTED), true);
            assert!(
                state.ui.pending_enter_created_dir.is_empty(),
                "a note was queued although the box was not checked"
            );
            assert!(
                !entered(&listings),
                "navigated although the box was not checked: {listings:?}"
            );
        }

        /// If the creation fails, it does not navigate. The note is removed.
        #[test]
        fn a_failed_create_does_not_enter() {
            let (state, listings) = run_create(false, true, None, false);
            assert!(state.ui.pending_enter_created_dir.is_empty());
            assert!(
                !entered(&listings),
                "navigated although the creation failed"
            );
        }

        /// If it succeeded but the path of the created item is not carried, it does not navigate
        /// (the same judgment as the move of #1412). Substituting a synthesized path would go to
        /// open a nonexistent location on an ID-based cloud.
        #[test]
        fn a_created_dir_without_a_reported_path_does_not_enter() {
            let (_state, listings) = run_create(false, true, None, true);
            assert!(!entered(&listings));
            assert!(
                !used_synthesized_path(&listings),
                "must not substitute a synthesized path when there is no real path"
            );
        }

        /// If the tab moved to another location after the creation was submitted, that pane is not
        /// dragged along (#1483).
        ///
        /// The creation is a job, so on a cloud it takes from a few hundred ms to a few seconds to
        /// complete. For a user who switched tabs in the meantime, a tab in which they do not
        /// remember pressing `K` jumping a few seconds later is an accident.
        #[test]
        fn a_pane_that_moved_away_is_not_dragged_into_the_new_folder() {
            let (mut state, dialog_service) = pane_with_selection_for_create_dir();
            let listings = attach_capturing_job_manager(&mut state);
            dialog_service.push_create_dir_result_entering(Some((TYPED_NAME, false, true)));
            with_modal_pump(&mut state, |_, w| {
                FileOperationController::handle_create_dir(w)
            });
            let job_id = submitted_job(&state);
            assert!(
                !state.ui.pending_enter_created_dir.is_empty(),
                "without the note this is no check of \"does not go because it moved\""
            );

            // Moved to another folder before the completion arrived.
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(
                    "C:\\elsewhere",
                )));

            complete_create(&mut state, job_id, Some(REPORTED), true);

            assert!(state.ui.pending_enter_created_dir.is_empty());
            let listings = drain(&mut state, &listings);
            assert!(
                !entered(&listings),
                "was pulled back although it had left the created location: {listings:?}"
            );
        }

        /// The move (#1412) and the entry (#1483) work independently, and if both are chosen both
        /// happen.
        #[test]
        fn moving_and_entering_can_both_happen() {
            use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

            let (state, listings) = run_create(true, true, Some(REPORTED), true);

            let transfer = state
                .ui
                .undo
                .pending
                .values()
                .find_map(|ctx| match ctx {
                    JobHistoryContext::ForwardTransfer(pt) => Some(pt),
                    _ => None,
                })
                .expect("the move was not submitted");
            assert_eq!(transfer.dest_dir, PathBuf::from(REPORTED));
            assert!(
                entered(&listings),
                "the entry should also happen together with the move"
            );
        }

        /// The initial value of the check is built from the previous choice, and the confirmed
        /// value is saved for next time (#1483).
        ///
        /// The point is to **run both directions**. With one direction only, an implementation
        /// written as "do not pull the initial value from the settings" or "always false/true"
        /// would pass in that direction (a mutation actually survived in the same kind of test of
        /// #1364).
        #[test]
        fn create_dir_remembers_whether_to_enter_the_new_folder() {
            for remembered in [false, true] {
                // The previous choice and the value confirmed in the dialog this time are always
                // made opposite.
                let chosen = !remembered;

                let (mut state, dialog_service) = pane_with_selection_for_create_dir();
                let config_store = Arc::new(RecordingConfigStore::new());
                {
                    let mut config = config_store.load();
                    config.last_create_dir_enter_created = Some(remembered);
                    config_store.save(&config).unwrap();
                }
                state.services.config_repository = Some(config_store.clone());

                dialog_service.push_create_dir_result_entering(Some((TYPED_NAME, false, chosen)));
                with_modal_pump(&mut state, |_, w| {
                    FileOperationController::handle_create_dir(w)
                });

                assert_eq!(
                    dialog_service
                        .create_dir_calls
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(_, _, enter_checked)| *enter_checked)
                        .collect::<Vec<_>>(),
                    vec![remembered],
                    "the initial value of the check should be built from the previous choice ({remembered})"
                );
                assert_eq!(
                    config_store.load().last_create_dir_enter_created(),
                    chosen,
                    "the confirmed choice ({chosen}) should be saved for next time"
                );
            }
        }

        /// Canceling remembers nothing (#1483). A check made halfway does not rewrite the
        /// settings.
        #[test]
        fn cancelling_the_dialog_remembers_nothing() {
            let (mut state, dialog_service) = pane_with_selection_for_create_dir();
            let config_store = Arc::new(RecordingConfigStore::new());
            {
                let mut config = config_store.load();
                config.last_create_dir_enter_created = Some(true);
                config_store.save(&config).unwrap();
            }
            state.services.config_repository = Some(config_store.clone());
            dialog_service.push_create_dir_result(None);

            with_modal_pump(&mut state, |_, w| {
                FileOperationController::handle_create_dir(w)
            });

            assert!(
                config_store.load().last_create_dir_enter_created(),
                "the settings were rewritten although it was canceled"
            );
            assert!(state.ui.pending_enter_created_dir.is_empty());
        }
    }

    #[test]
    fn test_handle_rename_success() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        // Set up selection (Exactly 1)
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("test.txt", "C:\\test.txt"));

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Mock JobManager to check if request is sent
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        // Inject rename result: Some("new.txt")
        dialog_service.push_rename_result(Some("new.txt".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        // Verify task started
        assert_eq!(state.ui.processing_tasks_count, 1);
        assert!(dialog_service.rename_results.lock().unwrap().is_empty());
    }

    /// The commit of the tree's edit-in-place rename (#1050) resolves the path and the current
    /// name from the **node handle** and merges into the same rename job and Undo registration as
    /// the dialog route. It also pins down that it is not dragged by the focus row remaining in
    /// the list (an unrelated path).
    #[test]
    fn tree_inline_rename_commit_uses_the_node_not_the_list_row() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::VirtualPath;
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::MockTreeView;

        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // An unrelated focus row remains in the list (if they were mixed up, this name would
        // appear).
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(single_selected_lv("list.txt", "C:\\list.txt"));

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
        let tv = MockTreeView::new(vec![dir_item("C:\\dir", "dir")]);
        tv.expand_node(0);
        let children =
            TreeViewOperation::set_children(&tv, 0, vec![dir_item("C:\\dir\\sub", "sub")]);
        let sub = children[0];
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(0, VirtualPath::Physical(PathBuf::from("C:\\dir")));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(sub, VirtualPath::Physical(PathBuf::from("C:\\dir\\sub")));

        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        FileOperationController::commit_inline_rename_tree(
            &mut state,
            window,
            sub,
            "renamed".to_string(),
        );

        assert_eq!(state.ui.processing_tasks_count, 1);
        match state
            .ui
            .undo
            .pending
            .values()
            .next()
            .expect("an Undo context is required")
        {
            JobHistoryContext::Forward(crate::presentation::windows::window_state::undo_controller::OperationRecord::Rename {
                old_path,
                old_name,
                new_path,
                new_name,
                ..
            }) => {
                assert_eq!(old_path, &PathBuf::from("C:\\dir\\sub"));
                assert_eq!(
                    old_name, "sub",
                    "the current name is taken from the display text of the node"
                );
                assert_eq!(new_path, &PathBuf::from("C:\\dir\\renamed"));
                assert_eq!(new_name, "renamed");
            }
            _ => panic!("the Forward context of a single rename should be registered"),
        }
    }

    // ─── #935 route of the batch rename ─────────────────────────────────────

    /// Selecting 2 or more items and running rename (`F2` / `R` = `IDM_EDIT_RENAME`) branches to
    /// the batch rename dialog instead of the single rename dialog.
    #[test]
    fn test_rename_with_multi_selection_opens_batch_dialog() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("a.txt", "C:\\a.txt"),
            ("b.txt", "C:\\b.txt"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // The batch dialog is canceled (None). The result of a single rename is not queued.
        dialog_service.push_batch_rename_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_rename_path(s, w)
        });

        // The 2 selected items are passed to the batch dialog as they are.
        let items = dialog_service.batch_rename_items.lock().unwrap().clone();
        assert_eq!(
            items,
            vec![
                (PathBuf::from("C:\\a.txt"), "a.txt".to_string()),
                (PathBuf::from("C:\\b.txt"), "b.txt".to_string()),
            ]
        );
        // The single rename dialog is not called (the result queue is not consumed).
        assert!(dialog_service.rename_results.lock().unwrap().is_empty());
        // It is a cancel, so no job occurs.
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    /// Choosing to execute in the batch dialog submits a job, and an Undo record of 1 batch = 1
    /// operation is registered as the forward context.
    #[test]
    fn test_batch_rename_submits_job_and_registers_undo() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("a.txt", "C:\\a.txt"),
            ("b.txt", "C:\\b.txt"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        dialog_service
            .push_batch_rename_result(Some(ok_plan(&[("a.txt", "x.txt"), ("b.txt", "y.txt")])));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });

        assert_eq!(state.ui.processing_tasks_count, 1);
        // Exactly one ForwardBatchRename context holding the inverse operations for 2 items is
        // registered as pending (the record actually pushed is fixed at completion by matching
        // against the results).
        assert_eq!(state.ui.undo.pending.len(), 1);
        let ctx = state.ui.undo.pending.values().next().unwrap();
        match ctx {
            crate::presentation::windows::window_state::undo_controller::JobHistoryContext::ForwardBatchRename(pb) => {
                assert_eq!(pb.undo.len(), 2)
            }
            _ => panic!("a ForwardBatchRename context should be registered"),
        }
    }

    /// Canceling the batch dialog causes neither a job nor an Undo record.
    #[test]
    fn test_batch_rename_cancel_does_nothing() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[("a.txt", "C:\\a.txt")]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        dialog_service.push_batch_rename_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });

        assert_eq!(state.ui.processing_tasks_count, 0);
        assert!(state.ui.undo.pending.is_empty());
    }

    /// Hand-over of the named presets (#1452).
    mod batch_rename_presets {
        use super::*;
        use crate::domain::config::{AppConfig, BatchRenamePresetConfig, ConfigStore};

        /// A settings store that counts the number of saves.
        ///
        /// Measuring "not saving" by **equality of contents** would let an implementation that
        /// writes back the same value slip through (it would write the config every time even
        /// though the user touched nothing. The 1-generation backup of #1446 is one per startup,
        /// so a needless save eats into the room to protect the original). Counting tells them
        /// apart.
        struct CountingConfigStore {
            config: std::sync::Mutex<AppConfig>,
            saves: std::sync::atomic::AtomicUsize,
        }

        impl CountingConfigStore {
            fn with_presets(presets: Option<Vec<BatchRenamePresetConfig>>) -> Self {
                Self {
                    config: std::sync::Mutex::new(AppConfig {
                        batch_rename_presets: presets,
                        ..Default::default()
                    }),
                    saves: std::sync::atomic::AtomicUsize::new(0),
                }
            }
            fn saves(&self) -> usize {
                self.saves.load(std::sync::atomic::Ordering::SeqCst)
            }
        }

        impl ConfigStore for CountingConfigStore {
            fn load(&self) -> AppConfig {
                self.config.lock().unwrap().clone()
            }
            fn save(&self, config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
                self.saves.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                *self.config.lock().unwrap() = config.clone();
                Ok(())
            }
        }

        fn preset(name: &str) -> BatchRenamePresetConfig {
            BatchRenamePresetConfig {
                name: Some(name.to_string()),
                ..BatchRenamePresetConfig::default()
            }
        }

        /// Builds a state where the batch rename can be opened with one target selected.
        fn state_with_selection(
            store: Arc<CountingConfigStore>,
        ) -> (WindowState, Arc<MockDialogService>) {
            let (mut state, dialog_service, _fs) = setup_test_state();
            let pane = &mut state.ui.pane_manager.panes[0];
            pane.active_tab_mut().list_view = Some(multi_selected_lv(&[("a.txt", "C:\\a.txt")]));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));
            state.services.config_repository = Some(store);
            (state, dialog_service)
        }

        /// The presets in the settings are passed to the dialog.
        #[test]
        fn saved_presets_reach_the_dialog() {
            let store = Arc::new(CountingConfigStore::with_presets(Some(vec![
                preset("連番"),
                preset("空白を詰める"),
            ])));
            let (mut state, dialog_service) = state_with_selection(store.clone());
            dialog_service.push_batch_rename_result(None);

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_batch_rename(s, w)
            });

            let names: Vec<String> = dialog_service
                .batch_rename_presets_in
                .lock()
                .unwrap()
                .iter()
                .filter_map(|p| p.name.clone())
                .collect();
            assert_eq!(names, vec!["連番", "空白を詰める"]);
        }

        /// **The presets are saved even if the rename is canceled.**
        ///
        /// Saving and then abandoning the rename itself is a normal flow, and if the registration
        /// vanished there, saving would be pointless. An implementation that writes back after
        /// looking at `plan` fails here.
        #[test]
        fn presets_are_saved_even_when_the_rename_is_cancelled() {
            let store = Arc::new(CountingConfigStore::with_presets(None));
            let (mut state, dialog_service) = state_with_selection(store.clone());
            dialog_service.push_batch_rename_result(None); // = cancel
            dialog_service.set_batch_rename_presets_out(vec![preset("新しい登録")]);

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_batch_rename(s, w)
            });

            let saved = store
                .load()
                .batch_rename_presets
                .expect("the presets were not saved");
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].name.as_deref(), Some("新しい登録"));
            // The rename itself is canceled, so neither a job nor an Undo occurs.
            assert_eq!(state.ui.processing_tasks_count, 0);
            assert!(state.ui.undo.pending.is_empty());
        }

        /// If the user did not touch the presets, the settings are touched **not even once**.
        #[test]
        fn untouched_presets_do_not_write_the_config() {
            let store = Arc::new(CountingConfigStore::with_presets(Some(vec![preset("元")])));
            let (mut state, dialog_service) = state_with_selection(store.clone());
            dialog_service.push_batch_rename_result(None);
            // Do not call `set_batch_rename_presets_out` = the dialog answers that it was not
            // touched.

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_batch_rename(s, w)
            });

            assert_eq!(
                store.saves(),
                0,
                "the settings were saved although nothing was touched"
            );
            let kept = store.load().batch_rename_presets.expect("it has vanished");
            assert_eq!(kept[0].name.as_deref(), Some("元"));
        }
    }

    /// The parent directory (`..`) is not a target of the batch rename (a blocking review
    /// finding).
    ///
    /// The `FileItem` of `..` has the parent directory itself as its path, so if it got mixed
    /// into the targets, the parent folder could be renamed. It cannot be chosen by the check, but
    /// `get_selected_items` can return it through the focus-row fallback when there are 0 checked
    /// items, so it must be dropped at the entrance.
    #[test]
    fn test_batch_rename_excludes_parent_dir_entry() {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;

        let (mut state, dialog_service, _fs) = setup_test_state();

        // Only `..` (path = the parent directory) has focus, and there are 0 checked items.
        let items = vec![crate::domain::file_system::FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\parent"),
            crate::domain::file_system::FileType::ParentDir,
            0,
            None,
            0,
        )];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        // Only the focus row (0 checked items). `get_focused_item_index` returns this value.
        mock_lv.selected_index.lock().unwrap().replace(0);
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(mock_lv);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });

        // `..` is excluded and the targets become empty, so neither a dialog nor a job occurs.
        assert!(
            dialog_service.batch_rename_items.lock().unwrap().is_empty(),
            "the batch rename dialog must not be opened for a selection of only `..`"
        );
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    /// If there is no selection, the dialog itself is not opened.
    #[test]
    fn test_batch_rename_without_selection_does_not_open_dialog() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_batch_rename(s, w)
        });

        assert!(dialog_service.batch_rename_items.lock().unwrap().is_empty());
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_handle_transfer_same_path_early_exit() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Set up 2 panes with same path
        let pane2 = crate::presentation::components::pane::Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            state.services.file_system.clone(),
            state.services.file_system.clone(),
            state.services.cloud_fs.clone(),
            state.services.auth_services.clone(),
            state.services.sftp_connections.clone(),
            state.services.ftp_connections.clone(),
            state.services.webdav_connections.clone(),
            state.services.s3_connections.clone(),
            state.services.seafile_connections.clone(),
            state.services.mega_connections.clone(),
            state.services.wpd_devices.clone(),
            Box::new(
                crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl::for_tests(
                ),
            ),
            vec![],
            state.services.tab_decoration_manager.clone(),
        );
        state.ui.pane_manager.panes.push(pane2);

        // Set up selection in active pane (0)
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("test.txt", "C:\\test.txt"));

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.ui.pane_manager.set_active_pane_index(0);

        // Mock JobManager
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        // Attempt Move (transfer) to pane 1 (which also has "C:\")
        FileOperationController::handle_transfer_paths(
            &mut state,
            window,
            true,
            crate::domain::file_system::TransferPlacement::Flat,
        );

        // Verify NO tasks started (early exit)
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_no_selection() {
        let (mut state, _dialog_service, _fs) = setup_test_state();

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });

        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_no_folders() {
        let (mut state, _dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("file.txt", "C:\\src\\file.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Call it with the bookmarks left empty
        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });

        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_cancel() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        state
            .services
            .registered_folder_manager
            .add("D:\\dest".to_string());

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("file.txt", "C:\\src\\file.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Cancel in the dialog (returns None)
        dialog_service.push_registered_folder_result((None, false));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });

        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_copy_success() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        state
            .services
            .registered_folder_manager
            .add("D:\\dest".to_string());

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("file.txt", "C:\\src\\file.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        dialog_service.push_registered_folder_result((
            Some(
                crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                    "D:\\dest".to_string(),
                ),
            ),
            false,
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, false)
        });

        assert_eq!(state.ui.processing_tasks_count, 1);
    }

    #[test]
    fn test_transfer_to_registered_folder_move_success() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        state
            .services
            .registered_folder_manager
            .add("D:\\dest".to_string());

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("file.txt", "C:\\src\\file.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        dialog_service.push_registered_folder_result((
            Some(
                crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick::Path(
                    "D:\\dest".to_string(),
                ),
            ),
            false,
        ));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_transfer_to_registered_folder(s, w, true)
        });

        assert_eq!(state.ui.processing_tasks_count, 1);
    }

    #[test]
    fn test_handle_toggle_registered_folder_add() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Initial state: nothing registered
        assert!(state.services.registered_folder_manager.get().is_empty());

        // Register the current folder (C:\) with the Q key
        FileOperationController::handle_toggle_registered_folder(&mut state, window);

        let folders = state.services.registered_folder_manager.get();
        assert_eq!(folders.len(), 1);
        // A bookmark is saved in canonical URL form
        assert_eq!(folders[0].path, "file:///C:/");
    }

    // ─── Duplicate (#1087) ───────────────────────────────────────────────
    // The resolution of the unique name is not done on the UI thread; it is sent out to the
    // Concurrent lane's `DuplicateNameResolveJob`, and the dialog is opened by the completion
    // notification. Here we check "that the submitting side does not touch the FS" and "the
    // staleness judgment and path assembly of the receiving side".

    /// The FS boundary path (URL) equivalent to SharePoint. Used for verifying `join_child`.
    const CLOUD_DIR: &str = "https://example.sharepoint.com/Shared%20Documents/Folder1";

    fn duplicate_payload(
        state: &WindowState,
        job_id: crate::application::job_manager::JobId,
        fs: Arc<dyn crate::domain::FileSystem>,
    ) -> crate::application::job_manager::DuplicateNameResolvedPayload {
        duplicate_payload_for(state, job_id, fs, &["foo.txt"])
    }

    /// Builds a payload holding resolved names. For each element `foo.txt` of `names`, the
    /// duplicate source is `{CLOUD_DIR}/foo.txt` and the resolved name is `foo~1.txt` (#1427).
    fn duplicate_payload_for(
        state: &WindowState,
        job_id: crate::application::job_manager::JobId,
        fs: Arc<dyn crate::domain::FileSystem>,
        names: &[&str],
    ) -> crate::application::job_manager::DuplicateNameResolvedPayload {
        crate::application::job_manager::DuplicateNameResolvedPayload {
            job_id,
            pane_index: 0,
            view_id: state.ui.pane_manager.panes[0].active_tab().view_id,
            items: names
                .iter()
                .map(|name| crate::application::job_manager::DuplicateItem {
                    source: PathBuf::from(format!("{CLOUD_DIR}/{name}")),
                    display_name: name.to_string(),
                    new_name: format!(
                        "{}~1.{}",
                        name.rsplit_once('.').unwrap().0,
                        name.rsplit_once('.').unwrap().1
                    ),
                    dest_dir: crate::domain::virtual_path::VirtualPath::from_physical(
                        PathBuf::from(CLOUD_DIR),
                    ),
                })
                .collect(),
            fs,
            approved_listing: None,
        }
    }

    /// Extracts the items of the submitted duplicate (`ForwardDuplicate`).
    fn pending_duplicate_items(
        state: &WindowState,
    ) -> Vec<crate::application::job_manager::DuplicateItem> {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        state
            .ui
            .undo
            .pending
            .values()
            .find_map(|ctx| match ctx {
                JobHistoryContext::ForwardDuplicate(pd) => Some(pd.items.clone()),
                _ => None,
            })
            .expect("there should be a pending duplicate (ForwardDuplicate)")
    }

    /// #1087: the submitting side of a duplicate does not resolve the unique name (= does not
    /// touch the FS on the UI thread).
    ///
    /// The resolution is calls to `exists` / `resolve_existing`, which become synchronous HTTP on
    /// a cloud FS. If this hit the FS, the window would freeze until the input dialog appears.
    #[test]
    fn duplicate_submits_resolution_without_touching_fs() {
        let (mut state, dialog_service, fs) = setup_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        let lv = single_selected_lv("foo.txt", "C:\\foo.txt");
        lv.selected_index.lock().unwrap().replace(0);
        pane.active_tab_mut().list_view = Some(lv);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let calls_before = fs.get_calls().len();

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_some(),
            "it should submit a resolution job and enter the wait"
        );
        assert_eq!(
            fs.get_calls().len(),
            calls_before,
            "the submitting side must not do an existence check (it would become synchronous HTTP on the UI thread): {:?}",
            fs.get_calls()
        );
        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "the input dialog must not be opened before the name is decided"
        );
    }

    /// A notification destination that accumulates the payloads the resolution job returns to
    /// the UI (#1427).
    #[derive(Default)]
    struct CapturingDuplicateNameNotifier(
        std::sync::Mutex<Vec<crate::application::job_manager::DuplicateNameResolvedPayload>>,
    );

    impl crate::application::job_manager::DuplicateNameResolvedNotifier
        for CapturingDuplicateNameNotifier
    {
        fn notify_duplicate_name_resolved(
            &self,
            payload: crate::application::job_manager::DuplicateNameResolvedPayload,
        ) {
            self.0.lock().unwrap().push(payload);
        }
    }

    /// Installs into the state a `JobManager` that can capture the result of the resolution job.
    fn install_duplicate_name_capture(
        state: &mut WindowState,
    ) -> Arc<CapturingDuplicateNameNotifier> {
        use crate::application::job_manager::*;
        let notifier = Arc::new(CapturingDuplicateNameNotifier::default());
        state.services.job_manager = Some(JobManager::new_with_ui_delegate(
            state.services.file_operation_notifier.clone(),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(NoopListDirectoryNotifier),
            Arc::new(NoopTreeExpansionNotifier),
            Arc::new(NoopRoleResolvedNotifier),
            Arc::new(NoopSortDoneNotifier),
            Arc::new(NoopPreviewReadyNotifier),
            Arc::new(NoopShortcutResolvedNotifier),
            notifier.clone(),
            Arc::new(NoopFolderSizeNotifier),
            state.services.archive_password.clone(),
        ));
        notifier
    }

    /// Waits until the resolution job notifies once, and returns the `(display name, resolved
    /// name)` of its items.
    fn wait_for_resolved_items(notifier: &CapturingDuplicateNameNotifier) -> Vec<(String, String)> {
        crate::tests::wait::until(
            || !notifier.0.lock().unwrap().is_empty(),
            "completion notification of the duplicate unique-name resolution",
        );
        notifier.0.lock().unwrap()[0]
            .items
            .iter()
            .map(|i| (i.display_name.clone(), i.new_name.clone()))
            .collect()
    }

    /// #1427: the targets of a duplicate are **all the checked items**.
    ///
    /// Previously it ignored the checks and always took the one cursor row, so only one item was
    /// duplicated even with several checked (this Issue). If the way of taking targets is
    /// reverted to the fixed cursor, the items reaching the resolution job become one and this
    /// turns red.
    #[test]
    fn duplicate_targets_every_checked_item() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        let lv = multi_selected_lv(&[("a.txt", "C:\\a.txt"), ("b.txt", "C:\\b.txt")]);
        // The cursor is on the first item. Both items are checked.
        lv.selected_index.lock().unwrap().replace(0);
        pane.active_tab_mut().list_view = Some(lv);
        let notifier = install_duplicate_name_capture(&mut state);

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert_eq!(
            wait_for_resolved_items(&notifier),
            vec![
                ("a.txt".to_string(), "a~1.txt".to_string()),
                ("b.txt".to_string(), "b~1.txt".to_string()),
            ],
            "all the checked items should be the targets"
        );
    }

    /// #1427: when nothing is checked, it is the one cursor row as before (no behavior change).
    #[test]
    fn duplicate_falls_back_to_the_cursor_row_when_nothing_is_checked() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        let lv = multi_selected_lv(&[("a.txt", "C:\\a.txt"), ("b.txt", "C:\\b.txt")]);
        lv.checked_indices.lock().unwrap().clear();
        lv.selected_index.lock().unwrap().replace(1);
        pane.active_tab_mut().list_view = Some(lv);
        let notifier = install_duplicate_name_capture(&mut state);

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert_eq!(
            wait_for_resolved_items(&notifier),
            vec![("b.txt".to_string(), "b~1.txt".to_string())],
            "one cursor row if nothing is checked"
        );
    }

    /// #1103: the parent directory (`..`) is not a target of a duplicate.
    ///
    /// The `FileItem` of `..` has the parent folder itself as its path, so letting it through
    /// would make an operation that duplicates the parent folder. Moreover, the local FS's
    /// `duplicate_item` derives the duplicate destination from `src.parent()` rather than from
    /// `dest_dir`, so the duplicate lands not in the current location but in the **grandparent
    /// folder** (confirmed on a real machine: it is not self-containing, so it ran to completion
    /// without an error and does not appear in the current listing either). It must be dropped
    /// before the resolution job is submitted = before the dialog opens.
    #[test]
    fn duplicate_ignores_parent_dir_entry() {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;

        let (mut state, dialog_service, fs) = setup_test_state();

        // The state where `..` (path = the parent directory) has focus. There are 0 checked items.
        let items = vec![crate::domain::file_system::FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\parent"),
            crate::domain::file_system::FileType::ParentDir,
            0,
            None,
            0,
        )];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
        // Have a JobManager ready (we check it is dropped by the guard, not that it cannot be
        // submitted).
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let calls_before = fs.get_calls().len();

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "a unique-name resolution job must not be submitted for `..`"
        );
        assert_eq!(
            fs.get_calls().len(),
            calls_before,
            "the FS must not be touched when duplicating `..`: {:?}",
            fs.get_calls()
        );
        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "the duplicate input dialog must not be opened for `..`"
        );
    }

    /// #1103 (review finding): even when it is a no-op on `..`, the wait for the previous name
    /// resolution is discarded.
    ///
    /// If left, an old result slips through the 2-stage staleness judgment of
    /// `handle_duplicate_name_resolved` (`JobId` match, `view_id` match). With a slow cloud FS,
    /// moving the cursor to `..` while a normal item is being resolved and pressing duplicate
    /// breaks the contract "no dialog opens for `..`" and the duplicate dialog **of the previous
    /// item** opens later. If the wait is cleared, judgment 1 discards it because
    /// `None != Some(job_id)`.
    #[test]
    fn duplicate_on_parent_dir_drops_pending_resolution() {
        use crate::application::item_model::FileItemModel;
        use crate::presentation::components::specs::ListViewOperation;

        let (mut state, _dialog_service, _fs) = setup_test_state();

        let items = vec![crate::domain::file_system::FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\parent"),
            crate::domain::file_system::FileType::ParentDir,
            0,
            None,
            0,
        )];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        // The state where the resolution of the previous normal item is still running.
        let pending = crate::application::job_manager::JobId::from_raw(42);
        state.ui.in_flight_duplicate_name = Some((0, pending));

        FileOperationController::handle_duplicate_file(&mut state, 0);

        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "even when it is a no-op on `..`, the wait for the previous resolution should be cleared (an old result would open the dialog)"
        );
    }

    /// #1087: after receiving the resolution result, open the dialog and put the unique name as
    /// the initial value. The confirmed name is submitted as it is (the path assembly of the
    /// created item, `join_child`, is the job side's responsibility, so
    /// `job_manager_test::basic_ops_tests` checks it).
    #[test]
    fn duplicate_opens_dialog_with_resolved_name_and_submits_confirmed_name() {
        let (mut state, dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        dialog_service.push_input_result(Some("renamed.txt".to_string()));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload(&state, job_id, fs.clone());

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        let calls = dialog_service.input_calls.lock().unwrap().clone();
        assert_eq!(
            calls.len(),
            1,
            "the dialog should be opened on receiving the resolution result"
        );
        assert_eq!(
            calls[0].1, "foo~1.txt",
            "the initial value should be the resolved unique name"
        );
        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "an accepted resolution should be removed from the wait"
        );

        let items = pending_duplicate_items(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].new_name, "renamed.txt",
            "it should be submitted with the name confirmed in the dialog"
        );
        assert_eq!(
            items[0].source,
            PathBuf::from(format!("{CLOUD_DIR}/foo.txt"))
        );
    }

    /// #1427: when there are multiple targets, the name is not asked; all items are submitted as
    /// they are with the resolved unique names.
    ///
    /// Stacking as many questions as there are items does not work as an operation, and asking
    /// for one name cannot be distributed to multiple created items (the same shape as rename
    /// switching to the batch rename on a multiple selection).
    #[test]
    fn duplicate_of_multiple_items_skips_the_dialog_and_submits_all() {
        let (mut state, dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload_for(&state, job_id, fs.clone(), &["foo.txt", "bar.txt"]);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "the name is not asked on a multiple selection"
        );
        // #1924: **by default (`before_copy` unset), no confirmation is shown either**. Unless
        // this is pinned, it would stay green even if the new gatekeeper fell to the side of
        // "stopping the duplicates of users who have not touched the settings".
        assert!(
            dialog_service.confirm_calls.lock().unwrap().is_empty(),
            "by default no duplicate confirmation is shown either (current behavior)"
        );
        let items = pending_duplicate_items(&state);
        let names: Vec<&str> = items.iter().map(|i| i.new_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["foo~1.txt", "bar~1.txt"],
            "all the items should be submitted"
        );
    }

    /// Builds the state with `before_copy = true` set (#1924).
    fn enable_before_copy(state: &mut WindowState) {
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.0.lock().unwrap();
            config.confirmations = Some(crate::domain::config::ConfirmationsConfig {
                before_copy: Some(true),
                ..Default::default()
            });
        }
        state.services.config_repository = Some(config_store);
    }

    /// #1924: with `before_copy = true`, **even a duplicate of multiple items** asks before
    /// starting.
    ///
    /// A duplicate does not go through the merge point of transfers, so the gatekeeper of #1484
    /// had not reached here. Moreover, the side that did not ask was **the side with more items**
    /// — with one item the name input dialog doubles as the approval, so a user who explicitly
    /// set `before_copy = true` had it started without confirmation only on a multiple selection.
    ///
    /// The judgment is made not by "the dialog returned `false`" but by the **record of its being
    /// called**. The mock's default return value is `false`, so from the mere fact that nothing
    /// was submitted, "it was shown and declined" cannot be told apart from "it was never
    /// submitted in the first place" (the same practice as
    /// `a_retry_from_the_report_still_asks_for_confirmation`).
    #[test]
    fn duplicate_of_multiple_items_asks_before_copy_when_enabled() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;

        let (mut state, dialog_service, fs) = setup_test_state();
        enable_before_copy(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload_for(&state, job_id, fs.clone(), &["foo.txt", "bar.txt"]);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert_eq!(
            dialog_service.confirm_calls.lock().unwrap().len(),
            1,
            "the `before_copy` confirmation should be shown even for a duplicate of multiple items"
        );
        assert!(
            !state
                .ui
                .undo
                .pending
                .values()
                .any(|ctx| matches!(ctx, JobHistoryContext::ForwardDuplicate(_))),
            "nothing is submitted if declined"
        );
    }

    /// #1924: once the confirmation is accepted, **all** items are submitted with the resolved
    /// names (it does not stop at merely asking).
    #[test]
    fn duplicate_of_multiple_items_submits_all_after_the_confirmation() {
        let (mut state, dialog_service, fs) = setup_test_state();
        enable_before_copy(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        dialog_service.push_confirm_result(true);
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload_for(&state, job_id, fs.clone(), &["foo.txt", "bar.txt"]);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        let items = pending_duplicate_items(&state);
        let names: Vec<&str> = items.iter().map(|i| i.new_name.as_str()).collect();
        assert_eq!(
            names,
            vec!["foo~1.txt", "bar~1.txt"],
            "all items are submitted once accepted"
        );
    }

    /// #1924: **with one item, the confirmation is not stacked.** The name input dialog doubles
    /// as the approval, so the same question would be asked twice, for the same reason that no
    /// dedicated toggle is placed on extraction / compression.
    ///
    /// What decides it is not the count but "whether a dialog that doubles as the approval is
    /// shown", so if this breaks, the rule's claim (the doc of `confirm_duplicate`) and the
    /// implementation diverge.
    #[test]
    fn duplicate_of_a_single_item_does_not_stack_the_confirmation() {
        let (mut state, dialog_service, fs) = setup_test_state();
        enable_before_copy(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        dialog_service.push_input_result(Some("renamed.txt".to_string()));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload(&state, job_id, fs.clone());

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert_eq!(
            dialog_service.input_calls.lock().unwrap().len(),
            1,
            "with one item the name input dialog is shown"
        );
        assert!(
            dialog_service.confirm_calls.lock().unwrap().is_empty(),
            "the name input doubles as the approval, so the confirmation is not stacked"
        );
        let items = pending_duplicate_items(&state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].new_name, "renamed.txt");
    }

    /// #1427: if the dialog is confirmed with the original name unchanged, emptied, or closed,
    /// nothing is submitted (the existing contract "if the duplicate destination's file name is
    /// the same as the duplicate source, do nothing").
    #[test]
    fn duplicate_submits_nothing_when_the_name_is_unchanged() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        let (mut state, dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        dialog_service.push_input_result(Some("foo.txt".to_string()));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload(&state, job_id, fs.clone());

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            !state
                .ui
                .undo
                .pending
                .values()
                .any(|ctx| matches!(ctx, JobHistoryContext::ForwardDuplicate(_))),
            "nothing is submitted with the same name as the duplicate source"
        );
    }

    /// #2677: if the number of copies is 2 or more, it is not submitted on the spot; a job that
    /// resolves the names of the 2nd and later copies is issued in **sequential mode** (the
    /// vacancy check is synchronous HTTP on a cloud, so it is not decided on the UI thread). In
    /// the result, the 1st keeps the name confirmed in the dialog, continues with `~N`, and
    /// carries the approved mark.
    #[test]
    fn duplicate_with_a_count_requests_a_series_resolution() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        let (mut state, dialog_service, fs) = setup_test_state();
        let notifier = install_duplicate_name_capture(&mut state);
        dialog_service.push_input_result(Some("foo~1.txt".to_string()));
        dialog_service
            .duplicate_count_results
            .lock()
            .unwrap()
            .push_back("3".to_string());
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let payload = duplicate_payload(&state, job_id, fs.clone());

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            !state
                .ui
                .undo
                .pending
                .values()
                .any(|ctx| matches!(ctx, JobHistoryContext::ForwardDuplicate(_))),
            "the duplicate must not be submitted before the names are ready"
        );
        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "the sequential resolution is not put on the \"wait before the dialog opens\" (so it is not discarded by a later operation)"
        );
        let resolved = wait_for_resolved_items(&notifier);
        let names: Vec<&str> = resolved.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(names, vec!["foo~1.txt", "foo~2.txt", "foo~3.txt"]);
        assert_eq!(
            notifier.0.lock().unwrap()[0].approved_listing.as_ref(),
            Some(state.ui.pane_manager.panes[0].get_current_path()),
            "the sequential result is approved and carries the listing at the time of approval"
        );
    }

    /// #2677: the sequential resolution result (approved) is submitted in full without going
    /// through the confirmation. It does not ask even with `before_copy = true` — for a
    /// one-source duplicate, the dialog that asked the name and the number of copies doubles as
    /// the approval (the convention of #1924). Passing it to `confirm_duplicate` without looking
    /// at the approved mark would stack the confirmation, since the count is multiple.
    #[test]
    fn a_pre_approved_series_is_submitted_without_the_confirmation() {
        let (mut state, dialog_service, fs) = setup_test_state();
        enable_before_copy(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let mut payload = duplicate_payload(&state, job_id, fs.clone());
        let first = payload.items[0].clone();
        payload.items = ["foo~1.txt", "foo~2.txt", "foo~3.txt"]
            .iter()
            .map(|name| crate::application::job_manager::DuplicateItem {
                new_name: name.to_string(),
                ..first.clone()
            })
            .collect();
        payload.approved_listing = Some(state.ui.pane_manager.panes[0].get_current_path().clone());

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            dialog_service.confirm_calls.lock().unwrap().is_empty(),
            "the confirmation is not stacked on an approved sequence"
        );
        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "the name is not asked again either"
        );
        let items = pending_duplicate_items(&state);
        let names: Vec<&str> = items.iter().map(|i| i.new_name.as_str()).collect();
        assert_eq!(names, vec!["foo~1.txt", "foo~2.txt", "foo~3.txt"]);
    }

    /// #2677: an approved sequence is submitted even after the tab was switched or another
    /// duplicate was started while waiting for the resolution. Subjecting it to the same staleness
    /// judgment (`job_id` / `view_id`) as the resolution before the dialog opens would make the
    /// approved duplicate vanish without any notice (the resolution job does not appear in the
    /// progress). It does not break the wait of another duplicate either.
    #[test]
    fn an_approved_series_is_submitted_after_a_tab_switch_and_a_new_request() {
        let (mut state, _dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let series_job = crate::application::job_manager::JobId::from_raw(1);
        let newer = crate::application::job_manager::JobId::from_raw(2);
        let mut payload = duplicate_payload(&state, series_job, fs.clone());
        let first = payload.items[0].clone();
        payload.items = ["foo~1.txt", "foo~2.txt"]
            .iter()
            .map(|name| crate::application::job_manager::DuplicateItem {
                new_name: name.to_string(),
                ..first.clone()
            })
            .collect();
        payload.approved_listing = Some(state.ui.pane_manager.panes[0].get_current_path().clone());
        // The state where it moved to another tab and started a duplicate of another item
        // (waiting for that resolution).
        payload.view_id = crate::application::roles_updater::ViewId(9999);
        state.ui.in_flight_duplicate_name = Some((0, newer));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        let items = pending_duplicate_items(&state);
        assert_eq!(items.len(), 2, "an approved sequence is submitted");
        assert_eq!(
            state.ui.in_flight_duplicate_name,
            Some((0, newer)),
            "the wait of another duplicate is not broken"
        );
    }

    /// #2677: no job is started for an unreadable number of copies (0, over the limit), treated
    /// the same as the split size.
    #[test]
    fn duplicate_with_an_invalid_count_submits_nothing() {
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        for bad in ["0", "1000"] {
            let (mut state, dialog_service, fs) = setup_test_state();
            let notifier = install_duplicate_name_capture(&mut state);
            dialog_service.push_input_result(Some("foo~1.txt".to_string()));
            dialog_service
                .duplicate_count_results
                .lock()
                .unwrap()
                .push_back(bad.to_string());
            let job_id = crate::application::job_manager::JobId::from_raw(1);
            state.ui.in_flight_duplicate_name = Some((0, job_id));
            let payload = duplicate_payload(&state, job_id, fs.clone());

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_duplicate_name_resolved(s, w, payload)
            });

            assert!(
                state.ui.in_flight_duplicate_name.is_none(),
                "{bad}: the sequential resolution must not be issued"
            );
            assert!(
                !state
                    .ui
                    .undo
                    .pending
                    .values()
                    .any(|ctx| matches!(ctx, JobHistoryContext::ForwardDuplicate(_))),
                "{bad}: the duplicate must not be submitted"
            );
            assert!(notifier.0.lock().unwrap().is_empty());
        }
    }

    /// #1087: an old resolution result (a newer request is running) is discarded. Opening the
    /// dialog would show a second dialog on top of the result of the newer resolution being
    /// waited for.
    #[test]
    fn stale_duplicate_resolution_is_ignored() {
        let (mut state, dialog_service, fs) = setup_test_state();
        let newer = crate::application::job_manager::JobId::from_raw(2);
        state.ui.in_flight_duplicate_name = Some((0, newer));
        let payload = duplicate_payload(
            &state,
            crate::application::job_manager::JobId::from_raw(1),
            fs,
        );

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "the dialog must not be opened by an old resolution"
        );
        assert_eq!(
            state.ui.in_flight_duplicate_name,
            Some((0, newer)),
            "the wait of the newer request must not be broken"
        );
    }

    /// #1087: the wait is discarded **only by a move of the submitting pane**. The wait is one for
    /// the whole UI, so discarding it without looking at the pane would make the input dialog of
    /// pane 0 silently fail to open merely because pane 1 was moved while pane 0 was waiting for
    /// the duplicate's resolution (since #1087, when the UI began to respond during the
    /// resolution, that operation is realistically possible).
    #[test]
    fn other_panes_navigation_keeps_pending_duplicate_resolution() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        crate::presentation::windows::window_state::pane_test_support::push_second_pane(&mut state);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));

        // Pane 1 moves to another folder (the tab of pane 0 has not moved).
        NavigationController::navigate_to_path(
            &mut state,
            HWND(std::ptr::null_mut()),
            1,
            VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );
        assert_eq!(
            state.ui.in_flight_duplicate_name,
            Some((0, job_id)),
            "a move of another pane must not discard the resolution wait of the submitting pane"
        );

        // When the submitting pane moved, discard it.
        NavigationController::navigate_to_path(
            &mut state,
            HWND(std::ptr::null_mut()),
            0,
            VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
            None,
        );
        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "the resolution wait should be discarded when the submitting pane moves"
        );
    }

    /// #1087: if the tab was switched before the resolution completed, the result is not applied.
    /// A tab switch is `refresh_pane()` = `NavKind::Replace`, so it is outside the navigation
    /// side's cancellation, and matching by `JobId` alone would open the dialog in front of a
    /// user who is looking at another tab.
    #[test]
    fn duplicate_resolution_from_another_tab_is_ignored() {
        let (mut state, dialog_service, fs) = setup_test_state();
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.in_flight_duplicate_name = Some((0, job_id));
        let mut payload = duplicate_payload(&state, job_id, fs);
        payload.view_id = crate::application::roles_updater::ViewId(u64::MAX);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_duplicate_name_resolved(s, w, payload)
        });

        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "the dialog must not be opened in a tab different from the submitting one"
        );
        assert!(
            state.ui.in_flight_duplicate_name.is_none(),
            "its own resolution has completed, so it should be removed from the wait"
        );
    }

    // ─── Choice of the compression format (#866) ───────────────────────────

    /// Checks in one test the round trip of the format from opening the compress dialog to
    /// reaching the FS.
    ///
    /// - The initial selection and the default name are built from the **previous value in the
    ///   config**
    /// - A manually typed extension **takes priority over the combo selection**
    ///   (`resolve_for_name`)
    /// - The format actually used is saved to the config and reaches the FS
    ///
    /// The manual input (`.tar.gz`) and the combo (7z, the previous value) are **deliberately
    /// made to differ**. If they were aligned, it would be green whichever was adopted, and the
    /// implementation of the arbitration could not be verified.
    #[test]
    fn compress_resolves_the_format_and_remembers_it() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        // Start from the state where 7z was chosen last time.
        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.load();
            config.last_compress_format = Some(ArchiveFormat::SevenZ.config_key().to_string());
            config_store.save(&config).unwrap();
        }
        state.services.config_repository = Some(config_store.clone());

        // So that completion can be awaited, swap the notification destination for our own
        // Capturing one before building the job infrastructure.
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("report.txt", "C:\\report.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // The situation where the combo stays at the previous value (7z) and `.tar.gz` was typed
        // by hand in the name field.
        dialog_service.push_compress_result(Some((
            "report.tar.gz".to_string(),
            ArchiveFormat::SevenZ,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        // The default name and the initial selection are built from the previous value.
        assert_eq!(
            *dialog_service.compress_calls.lock().unwrap(),
            vec![(
                "report.7z".to_string(),
                ArchiveFormat::SevenZ,
                CompressionLevel::default()
            )],
            "the extension of the default name and the initial selection should follow the format chosen last time"
        );

        // The manually typed extension wins, and that format is remembered.
        assert_eq!(
            config_store.load().last_compress_format(),
            ArchiveFormat::TarGz,
            "what is saved is the format actually used, not the combo selection"
        );

        // The same format reaches the FS (the destination path is also built from the typed
        // name).
        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
        let calls = fs.get_calls();
        match calls.as_slice() {
            [crate::tests::mocks::CallLog::CompressItems(srcs, dest, format, password, level)] => {
                assert_eq!(srcs, &[PathBuf::from("C:\\report.txt")]);
                assert_eq!(dest, &PathBuf::from("C:\\report.tar.gz"));
                assert_eq!(*format, ArchiveFormat::TarGz);
                assert_eq!(
                    password.as_deref(),
                    None,
                    "an empty field should arrive as no key"
                );
                assert_eq!(
                    *level,
                    CompressionLevel::default(),
                    "if the level is not touched, it should arrive as the default"
                );
            }
            other => panic!("compression should arrive exactly once: {other:?}"),
        }
    }

    // ─── Extraction (#1275 / #1364) ─────────────────────────────────────────

    /// The check of the extract dialog **goes out from the config and reaches the FS** (#1364).
    ///
    /// The initial value is built from the previous choice, the confirmed value is saved, and
    /// the same value reaches, through the job, as the specification of `extract_items` — if any
    /// one of these is missing, the check is visible yet changes nothing (or is off every time).
    ///
    /// **The initial value and the confirmed value are deliberately made to differ, and both
    /// directions are run.** If aligned, it would be green whichever was carried, and with one
    /// direction only, an implementation written as "always false" or "always true" would pass in
    /// that direction (when this test was first written with one direction, a mutation "do not
    /// pull the initial value from the config" actually survived).
    #[test]
    fn extract_remembers_the_single_root_choice_and_sends_it_to_the_filesystem() {
        for remembered in [false, true] {
            // The previous choice and the value confirmed in the dialog this time are always made
            // opposite.
            let chosen = !remembered;
            extract_carries_the_single_root_choice(remembered, chosen);
        }
    }

    /// One direction's worth of
    /// [`extract_remembers_the_single_root_choice_and_sends_it_to_the_filesystem`].
    fn extract_carries_the_single_root_choice(remembered: bool, chosen: bool) {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::ExtractOptions;
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        // Start from the previous choice (`remembered`).
        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.load();
            config.last_extract_skip_single_root = Some(remembered);
            config_store.save(&config).unwrap();
        }
        state.services.config_repository = Some(config_store.clone());

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("data.zip", "C:\\data.zip"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // This time it was confirmed with the opposite.
        dialog_service.push_extract_result(Some(("C:\\out", chosen)));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        assert_eq!(
            dialog_service
                .extract_calls
                .lock()
                .unwrap()
                .iter()
                .map(|(_, checked)| *checked)
                .collect::<Vec<_>>(),
            vec![remembered],
            "the initial value of the check should be built from the previous choice ({remembered})"
        );
        assert_eq!(
            config_store.load().last_extract_skip_single_root(),
            chosen,
            "the confirmed choice ({chosen}) should be saved for next time"
        );

        notifier.wait_for_completion(file_op::EXTRACT_ITEMS);
        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::ExtractItems(src, dest, options)] => {
                assert_eq!(src, &PathBuf::from("C:\\data.zip"));
                assert_eq!(dest, &PathBuf::from("C:\\out"));
                assert_eq!(
                    *options,
                    ExtractOptions {
                        skip_single_root: chosen
                    },
                    "the check decided in the dialog ({chosen}) should reach the FS"
                );
            }
            other => panic!("extraction should arrive exactly once: {other:?}"),
        }
    }

    /// **While inside an archive, extraction works even on a multiple selection** (#1364).
    ///
    /// When this route did not exist, it silently returned on `paths.len() != 1`, and even with
    /// just one item selected it ended in "not supported" because the archive FS has no
    /// compression capability. The observation point is placed at "whether the copy reached the
    /// FS" because that is the first point where **the extraction actually happened**.
    ///
    /// It also checks at the same time that the extraction destination is **asked** (the initial
    /// value is the folder where the archive is placed). With the current location (inside the
    /// archive) as the initial value, a user who just pressed Enter would go to write into the
    /// archive (read-only for non-ZIP and for nested archives).
    #[test]
    fn extract_inside_an_archive_takes_the_selected_entries_to_a_chosen_destination() {
        use crate::application::job_manager::file_op;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\work\\data.zip"))),
                internal_path: PathBuf::from("docs"),
            });
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("a.txt", "docs\\a.txt"),
            ("b.txt", "docs\\b.txt"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_input_result(Some("C:\\out".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        assert_eq!(
            dialog_service
                .input_calls
                .lock()
                .unwrap()
                .iter()
                .map(|(_, initial)| initial.clone())
                .collect::<Vec<_>>(),
            vec!["C:\\work".to_string()],
            "the initial extraction destination should be the folder where the archive is placed"
        );
        assert!(
            dialog_service.extract_calls.lock().unwrap().is_empty(),
            "the single-root check is not shown for a partial extraction (the user names the items)"
        );

        notifier.wait_for_completion(file_op::COPY_ITEMS);
        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::CopyItems(srcs, dest)] => {
                assert_eq!(
                    srcs,
                    &[PathBuf::from("docs\\a.txt"), PathBuf::from("docs\\b.txt")],
                    "the 2 chosen items should be extracted together"
                );
                assert_eq!(dest, &PathBuf::from("C:\\out"));
            }
            other => panic!("the copy should arrive exactly once: {other:?}"),
        }
    }

    /// **For extraction from an archive, the source must not change with the surrounding
    /// focus** (#1364).
    ///
    /// The targets are taken only from the list, yet if just the Undo's restore destination and
    /// the tag identity key (#1319) were looked up from "the side that currently has focus", then
    /// when called with `last_focused_pane` still at `TreeView`, **the carried items and the
    /// source point to different places**. The current UI has no such entrance — the command
    /// palette returns the focus to the list before executing (#2087, the doc of
    /// `selection_src_parent_for`) — so what is pinned here is the convention itself, "look up the
    /// targets and the source from the same side". The test sets `last_focused_pane` directly to
    /// `TreeView` and checks that convention regardless of the reachability of the entrance.
    ///
    /// As a control, it also looks at the value looked up with the surrounding focus — with a
    /// scaffold where they coincide, it would stay green even if the pinning were removed.
    #[test]
    fn extracting_from_an_archive_takes_its_source_from_the_list_even_when_the_tree_has_focus() {
        use crate::application::job_manager::file_op;
        use crate::presentation::windows::window_state::undo_controller::JobHistoryContext;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let archive = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\work\\data.zip"))),
            internal_path: PathBuf::from("docs"),
        };
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(archive.clone());
        // Put the tree in the state of having selected outside the archive (`C:\dir\sub`), and
        // move the focus there as well.
        with_selected_tree_node(&mut state);

        assert_eq!(
            FileOperationController::selection_listing_for(
                &state,
                state.ui.layout_state.last_focused_pane
            ),
            VirtualPath::Physical(PathBuf::from("C:\\dir")),
            "scaffold premise: looking up with the surrounding focus gives the tree's parent"
        );
        assert_eq!(
            FileOperationController::selection_listing_for(&state, FocusedPane::ListView),
            archive,
            "looked up pinned to the list, it should be the listing inside the archive itself"
        );
        assert_ne!(
            FileOperationController::selection_src_parent_for(&state, FocusedPane::ListView),
            FileOperationController::selection_src_parent(&state),
            "the Undo's restore destination should also be decided on the list side (a scaffold that must not coincide with the surrounding focus)"
        );

        // Up to here is the check of the seam. It also checks **whether the seam is actually
        // passed through at submission** — if it is not, the 3 above stay green even if a change
        // reverting to the surrounding focus is made.
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(multi_selected_lv(&[("a.txt", "docs\\a.txt")]));
        dialog_service.push_input_result(Some("C:\\out".to_string()));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_extract_paths(s, w)
        });

        notifier.wait_for_completion(file_op::COPY_ITEMS);
        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::CopyItems(srcs, dest)] => {
                assert_eq!(
                    srcs,
                    &[PathBuf::from("docs\\a.txt")],
                    "what is carried is the selection of the list"
                );
                assert_eq!(dest, &PathBuf::from("C:\\out"));
            }
            other => panic!("the copy should arrive exactly once: {other:?}"),
        }
        let pending: Vec<_> = state.ui.undo.pending.values().collect();
        match pending.as_slice() {
            [JobHistoryContext::ForwardTransfer(p)] => assert_ne!(
                p.src_dir,
                Some(PathBuf::from("C:\\dir")),
                "the Undo's restore destination is tree-derived (`C:\\dir`)"
            ),
            other => panic!(
                "exactly one forward transfer context should be queued: {}",
                other.len()
            ),
        }
    }

    /// No job is submitted when the destination is the input itself (PR#1273 review P1).
    ///
    /// The writing side truncates the destination with `File::create` before the scan, so if it
    /// were let through, the input archive would be read after it became empty = its contents
    /// vanish. It checks that it can be blocked even for a **case difference** (selecting
    /// `BACKUP.ZIP` and typing `backup.zip`) — on local Windows they are the same file, yet a
    /// plain `PathBuf` comparison sees them as different and lets it through.
    #[test]
    fn compress_refuses_to_write_over_its_own_input() {
        use crate::domain::archive_format::ArchiveFormat;

        for typed in ["BACKUP.ZIP", "backup.zip", "Backup.Zip"] {
            let (mut state, dialog_service, fs) = setup_test_state();

            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));

            let pane = &mut state.ui.pane_manager.panes[0];
            pane.active_tab_mut().list_view =
                Some(single_selected_lv("BACKUP.ZIP", "C:\\BACKUP.ZIP"));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

            dialog_service.push_compress_result(Some((
                typed.to_string(),
                ArchiveFormat::Zip,
                String::new(),
            )));

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_compress_paths(s, w)
            });

            assert!(
                fs.get_calls().is_empty(),
                "{typed}: a compression whose destination is the input itself must not be submitted"
            );
            assert_eq!(state.ui.processing_tasks_count, 0, "{typed}: 0 jobs");
        }
    }

    /// **No job is submitted when the key and the format do not fit together** (#1650).
    ///
    /// The password field is disabled following the format combo, but an extension typed directly
    /// into the name field takes priority over the format selection (`resolve_for_name`), so a
    /// route remains where a key is entered and then `backup.tar` is typed. Letting this through
    /// would produce **a plaintext archive that the user believes is encrypted**.
    ///
    /// The test goes as far as checking that the format is not remembered so that only the side
    /// effects of a rejected operation do not remain.
    #[test]
    fn compress_refuses_a_password_on_a_format_without_encryption() {
        use crate::domain::archive_format::ArchiveFormat;
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        for typed in ["backup.tar", "backup.tar.gz", "backup.txz"] {
            let (mut state, dialog_service, fs) = setup_test_state();

            let config_store = Arc::new(RecordingConfigStore::new());
            state.services.config_repository = Some(config_store.clone());
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));

            let pane = &mut state.ui.pane_manager.panes[0];
            pane.active_tab_mut().list_view =
                Some(single_selected_lv("report.txt", "C:\\report.txt"));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

            // The situation where the combo stays at ZIP (= the password field is enabled) and a
            // tar-family name was typed by hand in the name field.
            dialog_service.push_compress_result(Some((
                typed.to_string(),
                ArchiveFormat::Zip,
                "hunter2".to_string(),
            )));

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_compress_paths(s, w)
            });

            assert!(
                fs.get_calls().is_empty(),
                "{typed}: a plaintext archive must not be written ignoring the key"
            );
            assert_eq!(state.ui.processing_tasks_count, 0, "{typed}: 0 jobs");
            assert_eq!(
                config_store.load().last_compress_format(),
                ArchiveFormat::Zip,
                "{typed}: the format of a rejected operation must not be remembered"
            );
        }
    }

    /// Control: with a format that supports a key, the key reaches the FS as it is (the rejection
    /// above is not overreaching).
    #[test]
    fn compress_carries_the_password_through_to_the_filesystem() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::ArchiveFormat;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        for (typed, expected) in [
            ("secret.zip", ArchiveFormat::Zip),
            ("secret.7z", ArchiveFormat::SevenZ),
        ] {
            let (mut state, dialog_service, fs) = setup_test_state();

            let notifier = Arc::new(CapturingFileOperationNotifier::new());
            state.services.file_operation_notifier = notifier.clone();
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                notifier.clone(),
            ));

            let pane = &mut state.ui.pane_manager.panes[0];
            pane.active_tab_mut().list_view =
                Some(single_selected_lv("report.txt", "C:\\report.txt"));
            state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

            dialog_service.push_compress_result(Some((
                typed.to_string(),
                ArchiveFormat::Zip,
                "hunter2".to_string(),
            )));

            with_modal_pump(&mut state, |s, w| {
                FileOperationController::handle_compress_paths(s, w)
            });

            notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
            match fs.get_calls().as_slice() {
                [
                    crate::tests::mocks::CallLog::CompressItems(_, dest, format, password, _level),
                ] => {
                    assert_eq!(dest, &PathBuf::from(format!("C:\\{typed}")));
                    assert_eq!(
                        *format, expected,
                        "{typed}: the manually typed extension should win"
                    );
                    assert_eq!(
                        password.as_deref(),
                        Some("hunter2"),
                        "{typed}: the key did not reach the FS"
                    );
                }
                other => panic!("{typed}: compression should arrive exactly once: {other:?}"),
            }
        }
    }

    /// A destination that does not share the input's name passes as usual (a control showing the
    /// rejection above is not overreaching).
    #[test]
    fn compress_still_runs_when_the_destination_differs_from_the_input() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::ArchiveFormat;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("BACKUP.ZIP", "C:\\BACKUP.ZIP"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(Some((
            "backup~1.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
        assert_eq!(
            fs.get_calls().len(),
            1,
            "with another name it is submitted as usual"
        );
    }

    /// Individual compression (#1478): with the check on, **as many jobs as selected items are
    /// issued**.
    ///
    /// The destinations are built from **each item name**, not from the name field, and the format
    /// and the key are common to all jobs. A spelling that overlaps none of the destinations
    /// (`bundle.zip`) is put in the name field — if made the same, a mutation that "keeps using
    /// the name field" would be missed.
    #[test]
    fn separate_compress_submits_one_job_per_selected_item() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::ArchiveFormat;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("report.txt", "C:\\report.txt"),
            ("sub", "C:\\sub"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result_separate(Some((
            "bundle.zip".to_string(),
            ArchiveFormat::Zip,
            "hunter2".to_string(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion_count(2);

        let mut seen: Vec<(Vec<PathBuf>, PathBuf)> = fs
            .get_calls()
            .iter()
            .map(|call| match call {
                crate::tests::mocks::CallLog::CompressItems(srcs, dest, format, password, _) => {
                    assert_eq!(
                        *format,
                        ArchiveFormat::Zip,
                        "the format is common to all jobs"
                    );
                    assert_eq!(
                        password.as_deref(),
                        Some("hunter2"),
                        "the key should also reach all jobs"
                    );
                    (srcs.clone(), dest.clone())
                }
                other => panic!("something other than compression arrived: {other:?}"),
            })
            .collect();
        seen.sort();

        assert_eq!(
            seen,
            vec![
                (
                    vec![PathBuf::from("C:\\report.txt")],
                    PathBuf::from("C:\\report.zip")
                ),
                (vec![PathBuf::from("C:\\sub")], PathBuf::from("C:\\sub.zip")),
            ],
            "1 item = 1 archive, and the destinations should be built from each item name"
        );
        assert_eq!(
            notifier
                .completions
                .lock()
                .unwrap()
                .iter()
                .filter(|(op, _)| *op == file_op::COMPRESS_ITEMS)
                .count(),
            2,
            "there should be exactly 2 compression jobs"
        );
    }

    /// Control: without the check, **the whole selection is gathered into one** as before
    /// (#1478).
    ///
    /// With the test above alone, a mutation "always split into individual ones" passes green.
    #[test]
    fn compress_without_the_separate_check_still_bundles_everything() {
        use crate::domain::archive_format::ArchiveFormat;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("report.txt", "C:\\report.txt"),
            ("sub", "C:\\sub"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(Some((
            "bundle.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion_count(1);
        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::CompressItems(srcs, dest, ..)] => {
                assert_eq!(
                    srcs,
                    &vec![PathBuf::from("C:\\report.txt"), PathBuf::from("C:\\sub")]
                );
                assert_eq!(dest, &PathBuf::from("C:\\bundle.zip"));
            }
            other => panic!("it should be gathered into one: {other:?}"),
        }
    }

    /// Even with individual compression, **the destination does not become the compression target
    /// itself** (#1478).
    ///
    /// Selecting `backup.zip` and compressing it individually into a ZIP, built naively the
    /// destination becomes that `backup.zip` itself. The writing truncates the destination before
    /// the scan, so letting it through would make **the contents of the chosen archive vanish**.
    /// `backup.txt`, which has the same base name, is placed alongside to also check **collisions
    /// among the output names** at the same time — if only the selected items were avoided, both
    /// would become `backup~1.zip` and the later job would clobber the earlier archive.
    #[test]
    fn separate_compress_keeps_every_destination_clear_of_the_inputs() {
        use crate::domain::archive_format::ArchiveFormat;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("backup.zip", "C:\\backup.zip"),
            ("backup.txt", "C:\\backup.txt"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result_separate(Some((
            "backup.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion_count(2);

        let mut dests: Vec<PathBuf> = fs
            .get_calls()
            .iter()
            .map(|call| match call {
                crate::tests::mocks::CallLog::CompressItems(_, dest, ..) => dest.clone(),
                other => panic!("something other than compression arrived: {other:?}"),
            })
            .collect();
        dests.sort();

        assert_eq!(
            dests,
            vec![
                PathBuf::from("C:\\backup~1.zip"),
                PathBuf::from("C:\\backup~2.zip")
            ],
            "the destinations must collide neither with the selected items nor with each other"
        );
    }

    /// The chosen compression level reaches the FS and is **remembered as the initial selection
    /// for next time** (#1454).
    #[test]
    fn compress_carries_the_level_through_and_remembers_it() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();

        let config_store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(config_store.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("report.txt", "C:\\report.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result_with_level(Some((
            "report.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
            CompressionLevel::Best,
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::CompressItems(_, _, _, _, level)] => {
                assert_eq!(
                    *level,
                    CompressionLevel::Best,
                    "the chosen level did not reach the FS"
                );
            }
            other => panic!("compression should arrive exactly once: {other:?}"),
        }
        assert_eq!(
            config_store.load().last_compress_level(),
            CompressionLevel::Best,
            "it should be remembered as the initial selection the next time it is opened"
        );
    }

    /// **The level is not remembered when confirmed with a format that has no compression**
    /// (#1454).
    ///
    /// With TAR the level field is disabled, so the value confirmed there is not one the user
    /// chose. If remembered, the initial selection when ZIP is opened next would move on its own
    /// from the value before TAR was made.
    #[test]
    fn compress_does_not_remember_a_level_the_format_never_offered() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, _fs) = setup_test_state();

        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.load();
            config.last_compress_level = Some(CompressionLevel::Good.config_key().to_string());
            config_store.save(&config).expect("it can be saved");
        }
        state.services.config_repository = Some(config_store.clone());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("report.txt", "C:\\report.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // TAR does not show a level. The situation where the value of the disabled field comes
        // back as it is.
        dialog_service.push_compress_result_with_level(Some((
            "report.tar".to_string(),
            ArchiveFormat::Tar,
            String::new(),
            CompressionLevel::Store,
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);
        assert_eq!(
            config_store.load().last_compress_level(),
            CompressionLevel::Good,
            "a confirmation with a format that shows no level must not move the remembered value"
        );
        assert_eq!(
            config_store.load().last_compress_format(),
            ArchiveFormat::Tar,
            "the format side is remembered"
        );
    }

    /// The previous level is passed as the dialog's initial selection (#1454). It is taken from
    /// the same single read as the format.
    #[test]
    fn compress_offers_the_remembered_level_as_the_initial_selection() {
        use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        let (mut state, dialog_service, _fs) = setup_test_state();

        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.load();
            config.last_compress_format = Some(ArchiveFormat::SevenZ.config_key().to_string());
            config.last_compress_level = Some(CompressionLevel::Fastest.config_key().to_string());
            config_store.save(&config).expect("it can be saved");
        }
        state.services.config_repository = Some(config_store);

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("report.txt", "C:\\report.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert_eq!(
            *dialog_service.compress_calls.lock().unwrap(),
            vec![(
                "report.7z".to_string(),
                ArchiveFormat::SevenZ,
                CompressionLevel::Fastest
            )],
            "the initial selection should follow both the previous format and level"
        );
    }

    /// The default archive name does not collide with a selected item (PR#1273 review P1).
    ///
    /// If, with `backup.zip` selected, the default name also becomes `backup.zip`, the most
    /// natural operation of just pressing Enter hits the rejection above and nothing happens.
    /// It is avoided on the default-value side.
    #[test]
    fn compress_default_name_does_not_collide_with_the_selection() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("backup.zip", "C:\\backup.zip"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        let calls = dialog_service.compress_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].0, "backup~1.zip",
            "the default name must not become the selected item itself"
        );
    }

    /// With a multiple selection where up to `~1` is taken, it advances to a free number
    /// (PR#1273 review P2).
    ///
    /// Stopping at `~1` would make Enter with the default value get rejected by the destination
    /// check every time, and avoiding the collision with the default value would be pointless.
    /// Together with the single-selection control (the test above), this pins down that how far it
    /// advances is decided by the selection contents.
    #[test]
    fn compress_default_name_skips_suffixes_taken_by_other_selected_items() {
        let (mut state, dialog_service, _fs) = setup_test_state();

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(multi_selected_lv(&[
            ("backup.zip", "C:\\backup.zip"),
            ("backup~1.zip", "C:\\backup~1.zip"),
        ]));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        let calls = dialog_service.compress_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].0, "backup~2.zip",
            "if `~1` is also a selected item, it should advance to `~2`"
        );
    }

    /// Canceling the compress dialog submits no job and does not rewrite the previous format.
    #[test]
    fn cancelling_the_compress_dialog_changes_nothing() {
        use crate::domain::config::ConfigStore;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        let (mut state, dialog_service, fs) = setup_test_state();

        let config_store = Arc::new(RecordingConfigStore::new());
        state.services.config_repository = Some(config_store.clone());
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view = Some(single_selected_lv("report.txt", "C:\\report.txt"));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        dialog_service.push_compress_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert_eq!(
            dialog_service.compress_calls.lock().unwrap().len(),
            1,
            "the dialog itself is opened"
        );
        assert_eq!(state.ui.processing_tasks_count, 0, "no job is submitted");
        assert!(fs.get_calls().is_empty(), "the FS is not touched either");
        assert_eq!(
            config_store.load().last_compress_format,
            None,
            "canceling must not rewrite the previous format"
        );
    }

    /// When a tree node is selected and compressed, the target, the destination's parent and the
    /// FS are decided from **that node** (#1545 / #2086). It is unaffected even if the active
    /// pane has another location or another FS open.
    ///
    /// In the old form (the gatekeeper on the pane FS, the pane's current location as the
    /// destination), it is refused by the non-compressible pane FS and the dialog does not open,
    /// and even if it did, the destination would be a path on another FS.
    #[test]
    fn compress_takes_its_fs_and_destination_from_the_tree_node_not_the_active_pane() {
        use crate::application::job_manager::file_op;
        use crate::domain::archive_format::ArchiveFormat;
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;
        use crate::tests::mocks::{MockReadOnlyFs, MockTreeView};

        let (mut state, dialog_service, fs) = setup_test_state();

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        let tree_node = "C:\\dir\\sub";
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

        // The active pane stays on another location (another, non-compressible FS).
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_fs_for_test(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\elsewhere")));

        dialog_service.push_compress_result(Some((
            "sub.zip".to_string(),
            ArchiveFormat::Zip,
            String::new(),
        )));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        // Put the dialog check **before** waiting for the job to complete — in the old form where
        // the gatekeeper looks at the pane FS, no job is submitted and it would fail only after
        // waiting for the deadline of `wait_for_completion`.
        let calls = dialog_service.compress_calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "the node's FS is compressible, so the dialog should open"
        );
        assert_eq!(
            calls[0].0, "sub.zip",
            "the default name is from the node's display name"
        );
        drop(calls);

        notifier.wait_for_completion(file_op::COMPRESS_ITEMS);

        match fs.get_calls().as_slice() {
            [crate::tests::mocks::CallLog::CompressItems(srcs, dest, ..)] => {
                assert_eq!(
                    srcs,
                    &vec![PathBuf::from(tree_node)],
                    "the target is the node itself"
                );
                assert_eq!(
                    dest,
                    &PathBuf::from("C:\\dir\\sub.zip"),
                    "the destination should be the node's parent (not the pane's current C:\\elsewhere)"
                );
            }
            other => panic!("compression should arrive exactly once: {other:?}"),
        }
    }

    /// The not-compressible gatekeeper looks at **the target's FS**. Even if the active pane's FS
    /// is compressible, it refuses if the FS of the node chosen in the tree does not support it
    /// (#2086).
    ///
    /// In the old form (the gatekeeper on the pane FS), it passes on the pane FS and the dialog
    /// opens.
    #[test]
    fn compress_gate_checks_the_target_fs_not_the_active_pane() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::{MockReadOnlyFs, MockTreeView};

        let (mut state, dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        let tv = MockTreeView::new(vec![FileItem::new(
            "docs".to_string(),
            PathBuf::from("docs"),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        TreeViewOperation::select_node(&tv, 0);
        state.ui.tree_view_state.view = Some(Box::new(tv));
        let vpath = VirtualPath::from_string("https://onedrive.live.com/root/docs");
        assert!(
            matches!(vpath, VirtualPath::OneDrive { .. }),
            "premise: a OneDrive URL is resolved to the OneDrive variant"
        );
        state.ui.tree_view_state.item_map.insert(0, vpath);

        // Inject the node's FS (OneDrive, non-compressible). The active pane's FS is left as it is
        // (the `MockFileSystem` of `setup_test_state` = compressible).
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .inject_onedrive_personal_fs(Arc::new(MockReadOnlyFs(MockFileSystem::new(vec![]))));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert!(
            dialog_service.compress_calls.lock().unwrap().is_empty(),
            "the target's FS is non-compressible, so the dialog must not be opened"
        );
        assert!(
            fs.get_calls().is_empty(),
            "the pane's FS must not be touched"
        );
    }

    /// Even when trying to compress a root-level tree node (`C:\`), there is no parent folder in
    /// which to place the archive (the parent is the section pseudo root `drives://`), so it is
    /// not submitted (#2086).
    #[test]
    fn compress_from_a_root_node_has_nowhere_to_put_the_archive() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;

        let (mut state, dialog_service, fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        let tv = MockTreeView::new(vec![FileItem::new(
            "C:".to_string(),
            PathBuf::from("C:\\"),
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
            .insert(0, VirtualPath::from_physical(PathBuf::from("C:\\")));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_compress_paths(s, w)
        });

        assert!(
            dialog_service.compress_calls.lock().unwrap().is_empty(),
            "there is no destination, so the dialog must not be opened"
        );
        assert!(fs.get_calls().is_empty(), "the FS must not be touched");
    }

    /// Builds the state where one split target is selected, together with its contents and the
    /// folder listing (#868).
    fn setup_split_state(
        name: &str,
        data: Vec<u8>,
    ) -> (
        WindowState,
        Arc<MockDialogService>,
        Arc<MockFileSystem>,
        Arc<crate::tests::mocks::service_mock::CapturingFileOperationNotifier>,
    ) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::tests::mocks::service_mock::CapturingFileOperationNotifier;

        let (mut state, dialog_service, fs) = setup_test_state();
        let path = PathBuf::from(format!("C:\\{name}"));
        fs.set_read_data(path.clone(), data.clone());
        fs.set_directory_listing(
            PathBuf::from("C:\\"),
            vec![FileItem::new(
                name.to_string(),
                path.clone(),
                FileType::File,
                data.len() as u64,
                None,
                0,
            )],
        );

        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        state.services.file_operation_notifier = notifier.clone();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            notifier.clone(),
        ));

        // The size in the listing becomes the denominator of progress (`total_bytes`), so align it
        // with the real data (`single_selected_lv` fixes the size at 0 and cannot be used here).
        use crate::presentation::components::specs::ListViewOperation;
        let lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        lv.set_model(Box::new(
            crate::application::item_model::FileItemModel::new(vec![FileItem::new(
                name.to_string(),
                path,
                FileType::File,
                data.len() as u64,
                None,
                0,
            )]),
        ));
        lv.checked_indices.lock().unwrap().push(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(lv);
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        (state, dialog_service, fs, notifier)
    }

    /// The split route is connected end to end (#868):
    ///
    /// - The dialog's default name is the **real name of the original file** (the extension is
    ///   not dropped)
    /// - The presets are passed **including the translated annotation** (they become the
    ///   confirmed value as they are, so the spelling must be readable)
    /// - The string in the size field is parsed and passed to the job, and the parts are written
    ///   out
    #[test]
    fn split_parses_the_size_and_writes_the_parts() {
        use crate::application::job_manager::file_op;
        use crate::domain::split_size::parse_split_size;

        let data: Vec<u8> = (0u8..=255).cycle().take(2500).collect();
        let (mut state, dialog_service, fs, notifier) =
            setup_split_state("report.pdf", data.clone());

        dialog_service.push_split_result(Some(("report.pdf".to_string(), "1 KB".to_string())));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_split_file(s, w)
        });

        {
            let calls = dialog_service.split_calls.lock().unwrap();
            let (initial_name, initial_size, choices) = calls.first().expect("the dialog opens");
            assert_eq!(
                initial_name, "report.pdf",
                "the default name is the real name of the original file"
            );
            assert!(
                parse_split_size(initial_size).is_some(),
                "the initial size is a readable spelling: {initial_size}"
            );
            assert!(!choices.is_empty(), "the presets are passed");
            for choice in choices {
                assert!(
                    parse_split_size(choice).is_some(),
                    "a candidate becomes the confirmed value as it is, so it must be readable: {choice}"
                );
            }
        }

        notifier.wait_for_completion(file_op::SPLIT_FILE);
        let written: Vec<u8> = (1..=3)
            .flat_map(|i| {
                fs.get_write_data(&PathBuf::from(format!("C:\\report.pdf.{i:03}")))
                    .unwrap_or_else(|| panic!("part {i} is written"))
            })
            .collect();
        assert_eq!(
            written, data,
            "concatenating returns the original byte sequence"
        );
    }

    /// An unreadable size is not made a job (to avoid the progress dialog opening for an instant
    /// and failing).
    #[test]
    fn split_with_an_unreadable_size_does_not_submit_a_job() {
        let (mut state, dialog_service, fs, _notifier) =
            setup_split_state("report.pdf", vec![0u8; 10]);

        dialog_service.push_split_result(Some(("report.pdf".to_string(), "たくさん".to_string())));

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_split_file(s, w)
        });

        assert_eq!(state.ui.processing_tasks_count, 0, "no job is submitted");
        assert!(fs.get_calls().is_empty(), "the FS is not touched either");
    }

    /// The default output name of a merge is the original name with `.NNN` stripped (#868).
    #[test]
    fn join_defaults_the_output_name_to_the_stripped_base() {
        let (mut state, dialog_service, _fs, _notifier) =
            setup_split_state("report.pdf.001", vec![0u8; 10]);

        dialog_service.push_input_result(None);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_join_files(s, w)
        });

        let calls = dialog_service.input_calls.lock().unwrap();
        let (_, initial) = calls.first().expect("the dialog opens");
        assert_eq!(
            initial, "report.pdf",
            "restored to the original name, extension included"
        );
    }

    /// Split and merge are not started in a search result location (`search://`) (#868).
    ///
    /// `SearchFileSystem::as_writable()` delegates to the base FS, so it **cannot be rejected by
    /// writability alone**. Letting it through would go and write to an invalid path such as
    /// `search://…/<name>.001`. The menu is disabled on the registry side, but a key assigned
    /// through `[keybindings]` sends `WM_COMMAND` directly, so this is the last line of defense.
    #[test]
    fn split_and_join_refuse_a_search_result_location() {
        for open_dialog in [
            FileOperationController::handle_split_file as fn(&mut WindowState, HWND),
            FileOperationController::handle_join_files,
        ] {
            let (mut state, dialog_service, fs, _notifier) =
                setup_split_state("report.pdf.001", vec![0u8; 10]);
            let window = HWND(std::ptr::null_mut());
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(VirtualPath::from_string("search://C:\\work?q=report"));

            open_dialog(&mut state, window);

            assert!(
                dialog_service.split_calls.lock().unwrap().is_empty()
                    && dialog_service.input_calls.lock().unwrap().is_empty(),
                "the dialog is not opened"
            );
            assert_eq!(
                state.ui.processing_tasks_count, 0,
                "no job is submitted either"
            );
            assert!(fs.get_calls().is_empty(), "the FS is not touched either");
        }
    }

    /// The dialog is not opened for a name that is not sequential (the default output name cannot
    /// be built).
    #[test]
    fn join_on_a_non_part_name_never_opens_the_dialog() {
        let (mut state, dialog_service, fs, _notifier) =
            setup_split_state("report.pdf", vec![0u8; 10]);

        with_modal_pump(&mut state, |s, w| {
            FileOperationController::handle_join_files(s, w)
        });

        assert!(
            dialog_service.input_calls.lock().unwrap().is_empty(),
            "the dialog is not opened"
        );
        assert_eq!(
            state.ui.processing_tasks_count, 0,
            "no job is submitted either"
        );
        assert!(fs.get_calls().is_empty(), "the FS is not touched either");
    }

    // ─── Transfer behavior (#1583 / #1486 / #1448) ──────────────────────────
    // The settings are read in this one place only, so **the types still pass even if the keys
    // are mixed up**. A test that looks at where it arrived (the job, the FS) does not tell us
    // that a setting did not arrive.

    /// The values written in the settings reach each field of [`TransferPolicy`] as they are.
    #[test]
    fn the_transfer_policy_reads_every_key_it_declares() {
        use crate::domain::acl::AclAction;
        use crate::domain::config::{AppConfig, FileOperationsConfig};
        use crate::domain::job_ui::UnattendedPolicy;

        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: Some("preserve".to_string()),
                move_acl: Some("reinherit".to_string()),
                preserve_dir_timestamps: Some(true),
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: Some(UnattendedPolicy::Skip.as_config_str().to_string()),
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        let policy = TransferPolicy::from_config(&config);

        assert_eq!(policy.copy_acl, AclAction::PreserveFromSource);
        assert_eq!(policy.move_acl, AclAction::ReinheritAtDest);
        assert!(policy.preserve_dir_timestamps);
        assert_eq!(policy.unattended, Some(UnattendedPolicy::Skip));
    }

    /// **Which field** the location carried by the listing is mapped to, per placement
    /// (#1645 / #1479).
    ///
    /// The 3 placements fill separate fields from the same material (`FileItem::relative_dir`).
    /// The mapping happens in the one place [`FileOperationController::apply_placement`], so this
    /// is the table — **a test that looks at where it was passed (the job, the FS) cannot notice
    /// even if the mapping destinations are mixed up**.
    #[test]
    fn each_placement_writes_the_location_into_its_own_field() {
        use crate::domain::file_system::{RelativeLocation, TransferPlacement, TransferSource};

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let items: Vec<super::operations::SelectionEntry> = vec![(
            PathBuf::from("C:\\proj\\src\\a\\x.rs"),
            "x.rs".to_string(),
            RelativeLocation::from_joined("src\\a", '\\'),
            // A file (#1984).
            false,
        )];
        let placed = |placement| {
            let sources =
                TransferSource::all_from(vec![items[0].0.clone()], vec![items[0].1.clone()], &fs);
            FileOperationController::apply_placement(sources, &items, placement, '_').remove(0)
        };

        let flat = placed(TransferPlacement::Flat);
        assert!(
            flat.rel_dir.is_empty() && flat.dest_name.is_none(),
            "a plain transfer does not look at the location"
        );

        let keep = placed(TransferPlacement::KeepFolders);
        assert_eq!(
            keep.rel_dir,
            vec!["src", "a"],
            "hierarchy-preserving copy goes to the subfolder sequence"
        );
        assert!(
            keep.dest_name.is_none(),
            "hierarchy-preserving copy does not change the name"
        );

        let flatten = placed(TransferPlacement::Flatten);
        assert_eq!(
            flatten.dest_name.as_deref(),
            Some("src_a_x.rs"),
            "flatten copy goes to the head of the name"
        );
        assert!(
            flatten.rel_dir.is_empty(),
            "flatten copy does not cut subfolders"
        );
        assert!(
            flatten.descend.is_none(),
            "no descent instruction is attached to a file (#1984)"
        );
    }

    /// The descent targets of flatten copy / flatten move are **only the marked folders**
    /// (#1984).
    ///
    /// If a descent instruction were attached even to files, `is_redundant_transfer` would treat
    /// it as "never redundant", and a plain transfer with the source's parent as the destination
    /// would slip past the gatekeeper. Conversely, if it is attached in no placement, the
    /// aggregation of all the levels beneath would not work at all. `KeepFolders`
    /// (hierarchy-preserving copy) must not attach it even to folders — hierarchy-preserving copy
    /// and descent aggregation are separate placements that cannot be chosen together.
    #[test]
    fn apply_placement_marks_only_directories_for_descent() {
        use crate::domain::file_system::{Descend, TransferPlacement, TransferSource};

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let items: Vec<super::operations::SelectionEntry> = vec![
            (
                PathBuf::from("C:\\proj\\x.rs"),
                "x.rs".to_string(),
                None,
                false,
            ),
            (
                PathBuf::from("C:\\proj\\sub"),
                "sub".to_string(),
                None,
                true,
            ),
        ];
        let placed = |placement| {
            let sources = TransferSource::all_from(
                items.iter().map(|(p, ..)| p.clone()).collect(),
                items.iter().map(|(_, n, ..)| n.clone()).collect(),
                &fs,
            );
            FileOperationController::apply_placement(sources, &items, placement, '_')
        };

        for placement in [TransferPlacement::Flat, TransferPlacement::KeepFolders] {
            let sources = placed(placement);
            assert!(
                sources.iter().all(|s| s.descend.is_none()),
                "{placement:?}: no descent instruction may be attached even to a folder"
            );
        }

        let flatten = placed(TransferPlacement::Flatten);
        assert_eq!(
            flatten[0].descend, None,
            "no descent instruction is attached to a file"
        );
        assert_eq!(
            flatten[1].descend,
            Some(Descend::Flatten { separator: '_' }),
            "a descent instruction is attached to a folder"
        );
    }

    /// **A retry from the completion list also goes through the pre-operation confirmation
    /// (#1484)** (the second P2 of the PR#1915 review).
    ///
    /// The retry removes only the unattended mode and calls
    /// [`FileOperationController::submit_transfer_with_policy`] directly. When the confirmation
    /// gate was placed on the side of the thin wrapper (`submit_transfer`), **a re-transfer
    /// started without confirmation even for a user who explicitly set `before_copy = true`**.
    ///
    /// **A test that goes through the normal transfer cannot catch this regression** — that one
    /// enters from the wrapper, so it passes wherever the gate is. That is why this directly
    /// calls the function the retry goes through.
    ///
    /// The judgment is made not by "the dialog returned `false`" but by the **record of its being
    /// called**. The mock's default return value is `false`, so from the mere fact that nothing
    /// was submitted, "it was shown and declined" cannot be told apart from "it was never
    /// submitted in the first place".
    ///
    /// The cleanup of the paste (#873 / #874) is resolved **according to the answer** across the
    /// pre-operation confirmation (#1957).
    ///
    /// Once routed to the confirmation, no `JobId` is returned, so a form in which the caller
    /// branches on the return value would read **`None` = could not be submitted**. For the
    /// materialized temporary directory (#874), that means **it vanishes before the user
    /// answers** — the accepted transfer loses its source. The cut completion declaration (#873)
    /// conversely, although accepted, no note is queued and Explorer's cut display remains.
    ///
    /// **Both answers are measured.** A regression that always discards / always keeps a note
    /// passes green if only one side is looked at.
    #[test]
    fn a_paste_follow_up_survives_the_confirmation_and_follows_the_answer() {
        use crate::domain::file_system::TransferSource;
        use crate::presentation::windows::window_state::file_operation_controller::PasteFollowUp;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        for (answer, kept) in [(false, false), (true, true)] {
            let (mut state, dialog_service, fs) = setup_test_state();
            dialog_service.push_confirm_result(answer);

            let config_store = Arc::new(RecordingConfigStore::new());
            {
                let mut config = config_store.0.lock().unwrap();
                config.confirmations = Some(crate::domain::config::ConfirmationsConfig {
                    before_copy: Some(true),
                    ..Default::default()
                });
            }
            state.services.config_repository = Some(config_store.clone());
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));

            // A temporary directory standing in for a materialized item. It checks that it does not
            // vanish before the answer is heard.
            let temp_dir = std::env::temp_dir().join(format!("nextfiler-1957-{answer}"));
            std::fs::create_dir_all(&temp_dir)
                .expect("the temporary directory should be creatable");

            let dest = crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\dest"),
            );
            let sources = vec![TransferSource {
                dest_name: None,
                descend: None,
                subtree: None,
                path: std::path::PathBuf::from("C:\\src\\a.txt"),
                name: "a.txt".to_string(),
                fs: fs.clone(),
                rel_dir: Vec::new(),
            }];

            crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
                FileOperationController::submit_transfer(
                    s,
                    false,
                    sources,
                    dest,
                    fs.clone(),
                    w,
                    None,
                    Default::default(),
                    PasteFollowUp {
                        declare_move: None,
                        temp_dir: Some(temp_dir.clone()),
                    },
                )
            });

            assert_eq!(
                dialog_service.confirm_calls.lock().unwrap().len(),
                1,
                "the pre-operation confirmation was not shown (the premise is broken): answer={answer}"
            );
            assert_eq!(
                temp_dir.exists(),
                kept,
                "if accepted keep the materialized item, if declined delete it: answer={answer}"
            );
            assert_eq!(
                !state.ui.pending_paste_temp.is_empty(),
                kept,
                "note the completion-time cleanup only when accepted: answer={answer}"
            );
            let _ = std::fs::remove_dir_all(&temp_dir);
        }
    }

    /// **A note that never reached submission is cleaned up without being explicitly discarded**
    /// (PR#1963 review P3).
    ///
    /// The routes that do not go through `keep` cannot be enumerated — there are forms in which
    /// "the whole request is thrown away", such as the post failing with `PostMessageW`, or the
    /// delivery destination returning early because it cannot get `state_of`. A form that places
    /// `discard()` in each spot would leave humans to maintain that list, so it is moved to
    /// `Drop`.
    ///
    /// Here it checks that **merely building a request and dropping it** (going through none of
    /// the calling routes) cleans up. The side that went through `keep` is measured by
    /// [`a_paste_follow_up_survives_the_confirmation_and_follows_the_answer`].
    #[test]
    fn a_dropped_paste_follow_up_cleans_up_its_temp_dir() {
        use crate::presentation::windows::window_state::file_operation_controller::PasteFollowUp;

        let temp_dir = std::env::temp_dir().join("nextfiler-1963-drop");
        std::fs::create_dir_all(&temp_dir).expect("the temporary directory should be creatable");

        drop(PasteFollowUp {
            declare_move: None,
            temp_dir: Some(temp_dir.clone()),
        });

        assert!(
            !temp_dir.exists(),
            "the materialized item that never reached submission remains"
        );
    }

    #[test]
    fn a_retry_from_the_report_still_asks_for_confirmation() {
        use crate::domain::file_system::TransferSource;
        use crate::presentation::windows::window_state::pane_test_support::RecordingConfigStore;

        let (mut state, dialog_service, fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        let config_store = Arc::new(RecordingConfigStore::new());
        {
            let mut config = config_store.0.lock().unwrap();
            config.confirmations = Some(crate::domain::config::ConfirmationsConfig {
                before_copy: Some(true),
                ..Default::default()
            });
        }
        state.services.config_repository = Some(config_store.clone());
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        let dest = crate::domain::virtual_path::VirtualPath::from_physical(
            std::path::PathBuf::from("C:\\dest"),
        );
        let sources = vec![TransferSource {
            dest_name: None,
            descend: None,
            subtree: None,
            path: std::path::PathBuf::from("C:\\src\\a.txt"),
            name: "a.txt".to_string(),
            fs: fs.clone(),
            rel_dir: Vec::new(),
        }];
        // The same shape as the retry — only the unattended mode is removed, the rest follows the
        // settings.
        let mut policy = transfer_policy(&state);
        policy.unattended = None;

        // The confirmation became a post of `ModalDialogKind::TransferConfirm` (#1957), so run it
        // through to the delivery. `window` is not used here — the scaffold passes `HWND(null)`.
        let _ = window;
        crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
            FileOperationController::submit_transfer_with_policy(
                s,
                false,
                sources,
                dest,
                fs.clone(),
                w,
                None,
                Default::default(),
                policy,
                PasteFollowUp::default(),
            )
        });

        assert_eq!(
            dialog_service.confirm_calls.lock().unwrap().len(),
            1,
            "the retry bypasses the pre-operation confirmation"
        );
        // **Not judged by the return value** (#1957). Since the confirmation is now shown, `None`
        // is returned at the time of posting, so `is_none()` is no evidence of "declined". It is
        // judged by the note (for the retry of #1904), which is filled only when submitted, being
        // empty.
        assert!(
            state.ui.pending_transfer_report.is_empty(),
            "the transfer was submitted although it was declined"
        );
    }

    /// A user with no settings gets **the current behavior for every field**. If even one of them
    /// falls to the other side, the transfers of people who have not touched the settings would
    /// rewrite permissions or overwrite without confirmation.
    #[test]
    fn an_empty_config_keeps_every_current_behaviour() {
        let policy = TransferPolicy::from_config(&crate::domain::config::AppConfig::default());

        assert!(policy.copy_acl.is_noop());
        assert!(policy.move_acl.is_noop());
        assert!(!policy.preserve_dir_timestamps);
        assert_eq!(policy.unattended, None);
    }

    /// The resolved policy is passed to [`TransferBehavior`] as it is. Only `acl` is decided by
    /// the caller (it differs between copy / move / the Undo's return transfer).
    ///
    /// [`TransferBehavior`]: crate::application::job_manager::TransferBehavior
    #[test]
    fn the_behaviour_carries_the_policy_and_the_given_acl() {
        use crate::domain::acl::AclAction;
        use crate::domain::config::{AppConfig, FileOperationsConfig};
        use crate::domain::job_ui::UnattendedPolicy;

        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                flatten_separator: None,
                copy_acl: None,
                move_acl: None,
                preserve_dir_timestamps: Some(true),
                parallel_transfers: None,
                verify_after_copy: None,
                verify_after_move: None,
                attention_flash_taskbar: None,
                attention_restore_minimized: None,
                paste_name_format: None,
                clipboard_history_size: None,
                unattended: Some(UnattendedPolicy::KeepNewer.as_config_str().to_string()),
                timestamp_tolerance_secs: None,
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        let behavior =
            TransferPolicy::from_config(&config).behavior(AclAction::PreserveFromSource, false);

        assert_eq!(behavior.acl, AclAction::PreserveFromSource);
        assert!(behavior.preserve_dir_timestamps);
        assert_eq!(behavior.unattended, Some(UnattendedPolicy::KeepNewer));
    }

    /// The tolerance of the modification time (#1485) is also resolved from one generation of the
    /// settings and reaches [`TransferBehavior`].
    ///
    /// **Measure it by placing a non-default value** — measured with the default (2 seconds), it
    /// would stay green even if `from_config` put `Default::default()` without reading the
    /// settings.
    ///
    /// [`TransferBehavior`]: crate::application::job_manager::TransferBehavior
    #[test]
    fn the_behaviour_carries_the_timestamp_tolerance() {
        use crate::domain::acl::AclAction;
        use crate::domain::config::{AppConfig, FileOperationsConfig};
        use crate::domain::timestamp_tolerance::TimestampTolerance;

        let config = AppConfig {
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
                timestamp_tolerance_secs: Some(0),
                virtual_trash_days: None,
                virtual_trash_max_mb: None,
                operation_log_max_entries: None,
            }),
            ..Default::default()
        };
        let policy = TransferPolicy::from_config(&config);
        assert_eq!(policy.timestamp_tolerance, TimestampTolerance::STRICT);
        assert_eq!(
            policy
                .behavior(AclAction::SystemDefault, false)
                .timestamp_tolerance,
            TimestampTolerance::STRICT
        );

        // An old config without the whole section gets the default of 2 seconds.
        assert_eq!(
            TransferPolicy::from_config(&AppConfig::default()).timestamp_tolerance,
            TimestampTolerance::default()
        );
    }

    /// The verification after a copy (#1387) is also resolved from one generation of the settings
    /// and reaches [`TransferBehavior`]. Both true and false are checked — an implementation
    /// pinned to one value fails on the other.
    ///
    /// [`TransferBehavior`]: crate::application::job_manager::TransferBehavior
    #[test]
    fn the_behaviour_carries_verify_after_copy() {
        use crate::domain::acl::AclAction;
        use crate::domain::config::{AppConfig, FileOperationsConfig};

        for value in [true, false] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    verify_after_copy: Some(value),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let policy = TransferPolicy::from_config(&config);
            assert_eq!(policy.verify, value);
            assert_eq!(
                policy.behavior(AclAction::SystemDefault, false).verify,
                value
            );
        }

        // An old config without the whole section does not verify.
        assert!(!TransferPolicy::from_config(&AppConfig::default()).verify);
    }

    /// The verification before a move (#2621) is also resolved from one generation of the settings
    /// and reaches the move's [`TransferBehavior`]. It does not mix with the copy side's setting
    /// — set only one, and check that it is not carried in the other direction.
    ///
    /// [`TransferBehavior`]: crate::application::job_manager::TransferBehavior
    #[test]
    fn the_behaviour_carries_verify_after_move() {
        use crate::domain::acl::AclAction;
        use crate::domain::config::{AppConfig, FileOperationsConfig};

        for value in [true, false] {
            let config = AppConfig {
                file_operations: Some(FileOperationsConfig {
                    verify_after_move: Some(value),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let policy = TransferPolicy::from_config(&config);
            assert_eq!(policy.verify_move, value);
            assert_eq!(
                policy.behavior(AclAction::SystemDefault, true).verify,
                value
            );
            // In the copy direction, the move side's setting is not carried.
            assert!(!policy.behavior(AclAction::SystemDefault, false).verify);
        }

        // Conversely, setting only the copy side is not carried in the move direction.
        let config = AppConfig {
            file_operations: Some(FileOperationsConfig {
                verify_after_copy: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let policy = TransferPolicy::from_config(&config);
        assert!(policy.behavior(AclAction::SystemDefault, false).verify);
        assert!(!policy.behavior(AclAction::SystemDefault, true).verify);

        // An old config without the whole section does not verify.
        assert!(!TransferPolicy::from_config(&AppConfig::default()).verify_move);
    }

    #[test]
    fn test_handle_toggle_registered_folder_remove() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Register C:\ beforehand in canonical URL form
        state
            .services
            .registered_folder_manager
            .add("file:///C:/".to_string());
        assert_eq!(state.services.registered_folder_manager.get().len(), 1);

        // Unregister with the Q key again
        FileOperationController::handle_toggle_registered_folder(&mut state, window);

        assert!(state.services.registered_folder_manager.get().is_empty());
    }

    // ─── Dispatch of completion notifications (#1098) ───────────────────────
    // `run_job` always calls `notify_complete` for every job, so `FileOpComplete` also reaches
    // jobs that carry their result in a dedicated `AppMessage`. Sending that to the generic
    // completion route would run an all-pane re-listing on every completion, offsetting the
    // purpose of the background sort (#540) — taking the heavy sort off the UI thread.

    /// Checks whether a completion notification entered the generic route (decrementing the
    /// processing count + all-pane re-listing) by whether it is dispatched as `CompletionRoute`
    /// declares.
    ///
    /// Whether the re-listing ran is seen through `in_flight_listing` (entered **synchronously**
    /// when `request_list_directory` is submitted). Looking only at the `Dedicated` side would
    /// pass because the mock does nothing, so the `Generic` side is placed as a control (the
    /// lesson of #1049).
    #[test]
    fn completion_routing_keeps_dedicated_results_off_the_generic_path() {
        struct Case {
            op_type: usize,
            /// Whether the processing count is decremented (= whether it goes on the generic
            /// completion route).
            counts: bool,
            /// Whether the all-pane re-listing runs. **Independent of `counts`** —
            /// `GenericNoRefresh` (#643) uses progress and the count but changes nothing, so only
            /// the re-listing is skipped. Bundled into a single boolean, this distinction would
            /// slip through unnoticed.
            relists: bool,
            why: &'static str,
        }
        let cases = &[
            Case {
                op_type: crate::application::job_manager::file_op::SORT,
                counts: false,
                relists: false,
                why: "the result of the background sort is carried by SortDone; completion must not re-list (#1098)",
            },
            Case {
                op_type: crate::application::job_manager::file_op::LIST_DIR,
                counts: false,
                relists: false,
                why: "the result of the listing is carried by ListDirComplete; re-listing would make an infinite loop",
            },
            Case {
                op_type: crate::application::job_manager::file_op::CREATE_DIR,
                counts: true,
                relists: true,
                why: "a write-type job changes the tree/listing, so it re-lists on the generic route (control)",
            },
            Case {
                op_type: crate::application::job_manager::file_op::APPLY_VIEW_PROPS,
                counts: true,
                relists: true,
                why: "the subtree application is intended to go on the generic route even on the Concurrent lane (control)",
            },
            Case {
                op_type: crate::application::job_manager::file_op::HASH_FILES,
                counts: true,
                relists: false,
                why: "hash computation uses progress and cancellation but changes nothing; a re-listing would waver the selection state and, on a cloud, only hit an unnecessary listing API (#643 review P2)",
            },
        ];

        for Case {
            op_type,
            counts,
            relists,
            why,
        } in cases
        {
            let (mut state, _dialog_service, _fs) = setup_test_state();
            let window = HWND(std::ptr::null_mut());
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));
            // Set up the state with 2 file operations in progress at once (to detect an
            // over-decrement).
            state.ui.processing_tasks_count = 2;

            FileOperationController::handle_file_op_complete(
                &mut state,
                window,
                CompletePayload {
                    subjects: None,
                    job_id: crate::application::job_manager::JobId::from_raw(1),
                    op_type: *op_type,
                    result: Ok(()),
                    transfer_undo: None,
                    transfer_report: None,
                },
            );

            let relisted = state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some();
            assert_eq!(relisted, *relists, "all-pane re-listing: {why}");
            assert_eq!(
                state.ui.processing_tasks_count,
                if *counts { 1 } else { 2 },
                "processing count: {why}"
            );
        }
    }

    /// **The submission merge point writes this window as "busy" into the ledger of the
    /// completion action (#1460).**
    ///
    /// If this is missing, it falls to the dangerous side — even if a new copy is started during
    /// the countdown, the ledger stays settled, and the power is cut while that copy is being
    /// written.
    #[test]
    fn submission_marks_the_window_busy_for_the_finish_action() {
        use crate::presentation::windows::finish_action;

        finish_action::reset_for_test();
        let (mut state, _dialog_service, _fs) = setup_test_state();
        state.ui.main_window = Some(HWND(0x1467 as *mut _));
        finish_action::sync_window(&state);
        assert!(finish_action::all_idle(), "premise: nothing is running");

        FileOperationController::record_job_submission(
            &mut state,
            crate::application::job_manager::JobId::from_raw(1),
            None,
        );
        assert!(
            !finish_action::all_idle(),
            "it does not become busy even after submission"
        );
        finish_action::reset_for_test();
    }

    /// The completion merge point writes this window's "busy" back into the ledger of the
    /// completion action (#1460).
    ///
    /// If the write-back is missing, the ledger stays busy even after the jobs of all windows
    /// finish, and the reserved shutdown never happens (conversely, if the submission side is
    /// missing, it happens while jobs are running).
    #[test]
    fn completion_updates_the_finish_action_ledger() {
        use crate::presentation::windows::finish_action;

        finish_action::reset_for_test();
        let (mut state, _dialog_service, _fs) = setup_test_state();
        state.ui.main_window = Some(HWND(0x1462 as *mut _));
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        state.ui.processing_tasks_count = 2;
        finish_action::sync_window(&state);
        assert!(!finish_action::all_idle());

        let complete = |state: &mut WindowState, raw: u64| {
            FileOperationController::handle_file_op_complete(
                state,
                HWND(std::ptr::null_mut()),
                CompletePayload {
                    subjects: None,
                    job_id: crate::application::job_manager::JobId::from_raw(raw),
                    op_type: crate::application::job_manager::file_op::COPY_ITEMS,
                    result: Ok(()),
                    transfer_undo: None,
                    transfer_report: None,
                },
            );
        };
        complete(&mut state, 1);
        assert!(!finish_action::all_idle(), "one is still running");
        complete(&mut state, 2);
        assert!(finish_action::all_idle(), "the last one has finished");
        finish_action::reset_for_test();
    }

    // ================================================================
    // Freezing the drag source for spring-loaded navigation (#902)
    // ================================================================

    /// The sequence of paths of the frozen source (empty if it could not be frozen).
    fn frozen_paths(
        frozen: &crate::presentation::windows::window_state::state::FrozenDragSource,
    ) -> Vec<PathBuf> {
        frozen
            .sources
            .as_ref()
            .map(|s| s.iter().map(|i| i.path.clone()).collect())
            .unwrap_or_default()
    }

    /// Puts pane 0 into the state "current location `current` / one selected item
    /// `(name, path)`". Used to build the before and after of the spring-loaded navigation
    /// separately.
    fn set_pane0(state: &mut WindowState, current: &str, name: &str, path: &str) {
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(current)));
        pane.active_tab_mut().list_view = Some(single_selected_lv(name, path));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
    }

    /// The freeze captures the selection **before** the spring-loaded navigation and is unaffected
    /// even if the listing is rebuilt by the navigation. Without the freeze, the selection of the
    /// post-navigation listing would become the source at drop time.
    #[test]
    fn frozen_drag_source_survives_the_listing_replacement() {
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(&mut state, r"C:\src", "a.txt", r"C:\src\a.txt");

        FileOperationController::freeze_drag_source(&mut state);

        // Build the situation where the listing and the selection were rebuilt by the
        // spring-loaded navigation.
        set_pane0(&mut state, r"C:\dst", "b.txt", r"C:\dst\b.txt");

        let frozen = state.ui.frozen_drag_source.as_ref().expect("it is frozen");
        assert_eq!(
            frozen_paths(frozen),
            vec![PathBuf::from(r"C:\src\a.txt")],
            "the pre-navigation selection is kept"
        );
        assert!(!frozen.contains_root, "a normal file is not a root");
        // The raw selection has changed to the post-navigation one (= without the freeze in
        // effect, something else would be grabbed).
        assert_eq!(
            FileOperationController::get_selected_items(&state),
            vec![(PathBuf::from(r"C:\dst\b.txt"), "b.txt".to_string())],
        );
    }

    /// The freeze happens once per drag. It is not overwritten by the selection **after**
    /// navigation in consecutive springs.
    #[test]
    fn freeze_drag_source_is_idempotent_within_one_drag() {
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(&mut state, r"C:\src", "a.txt", r"C:\src\a.txt");
        FileOperationController::freeze_drag_source(&mut state);

        // The second-stage spring. It must not be overwritten by the post-navigation selection.
        set_pane0(&mut state, r"C:\dst", "b.txt", r"C:\dst\b.txt");
        FileOperationController::freeze_drag_source(&mut state);

        assert_eq!(
            frozen_paths(state.ui.frozen_drag_source.as_ref().unwrap()),
            vec![PathBuf::from(r"C:\src\a.txt")],
            "the first freeze remains"
        );
    }

    /// The clear at drag start cuts the freeze at the drag boundary (the only release
    /// convention).
    #[test]
    fn clear_drag_source_drops_the_freeze() {
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(&mut state, r"C:\src", "a.txt", r"C:\src\a.txt");
        FileOperationController::freeze_drag_source(&mut state);
        assert!(state.ui.frozen_drag_source.is_some());

        FileOperationController::clear_drag_source(&mut state);
        assert!(
            state.ui.frozen_drag_source.is_none(),
            "it is not carried over to the next drag"
        );
    }

    /// If the selection is empty, nothing is frozen. Creating an empty freeze would make later
    /// drops silently do nothing with "no source" (missing what reading the raw selection could
    /// have picked up).
    #[test]
    fn freeze_drag_source_ignores_empty_selection() {
        let (mut state, _dialog, _fs) = setup_test_state();
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::ui_mock::MockListView::new()));
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        FileOperationController::freeze_drag_source(&mut state);
        assert!(state.ui.frozen_drag_source.is_none());
    }

    /// The allow/deny judgment (cursor display) also reads the freeze. If it did not, a mismatch
    /// would occur: "the cursor shows not-allowed yet the submission goes through" / the reverse.
    ///
    /// The post-navigation selection has a parent matching the destination, so it is `Redundant`
    /// = not allowed. The frozen pre-navigation selection has a parent different from the
    /// destination, so it can be submitted. This difference tells uniquely which one was read.
    #[test]
    fn drop_effect_at_uses_the_frozen_source() {
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(&mut state, r"C:\src", "a.txt", r"C:\src\a.txt");
        FileOperationController::freeze_drag_source(&mut state);
        set_pane0(&mut state, r"C:\dst", "b.txt", r"C:\dst\b.txt");

        // The handles of MockListView are all NULL, so the destination resolves to pane 0 (= the
        // current location C:\dst).
        let target = crate::presentation::components::specs::DropDestination::View {
            view: HWND(std::ptr::null_mut()),
            x: 0,
            y: 0,
        };
        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, target, false, false),
            Some(crate::presentation::components::specs::DropEffectKind::Move),
            "the frozen pre-navigation selection can be moved to the destination"
        );

        // Discarding the freeze reads the raw selection, whose parent is the same as the
        // destination's, so it is Redundant = not allowed.
        FileOperationController::clear_drag_source(&mut state);
        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, target, false, false),
            None,
            "without the freeze, the post-navigation selection is read (= the hole this Issue closed)"
        );
    }

    // ================================================================
    // Destination label of the drop description (#2745)
    // ================================================================

    /// Makes the strip of pane 0 a `MockTabControl` and gives it 2 tabs (`C:\a` = showing
    /// `前面タブ`, `C:\b` = `背面タブ`).
    fn pane0_with_two_captioned_tabs(state: &mut WindowState) {
        use crate::presentation::components::specs::TabControlOperation;
        let mut tc = crate::tests::mocks::ui_mock::MockTabControl::new();
        tc.insert_tab(0, "前面タブ", None);
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\a")));
        pane.tab_control = Some(Box::new(tc));
        pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\b")));
        pane.tab_control
            .as_mut()
            .unwrap()
            .set_item_text(1, "背面タブ");
    }

    fn null_view_at(x: i32, y: i32) -> crate::presentation::components::specs::DropDestination {
        crate::presentation::components::specs::DropDestination::View {
            view: HWND(std::ptr::null_mut()),
            x,
            y,
        }
    }

    /// A drop onto a tab shows **that tab's** caption.
    ///
    /// Fails when: an implementation shows the active tab's name (`前面タブ`) or the current
    /// location.
    #[test]
    fn drop_label_for_a_tab_is_that_tabs_caption() {
        use crate::presentation::components::specs::{DropDestination, DropLabel};
        let (mut state, _dialog, _fs) = setup_test_state();
        pane0_with_two_captioned_tabs(&mut state);

        let label = FileOperationController::drop_label_at(
            &mut state,
            DropDestination::Tab {
                pane_index: 0,
                tab_index: 1,
            },
        );

        assert_eq!(label, Some(DropLabel::Into("背面タブ".to_string())));
    }

    /// The blank area of the list gets the caption of that pane's active tab.
    ///
    /// The branch that returns the name of a folder row cannot be built here, because
    /// `MockListView` does not implement `folder_index_at` (it is always `None`).
    ///
    /// Fails when: an implementation shows the name or path of the back tab on the blank area.
    #[test]
    fn drop_label_for_list_blank_is_the_current_folder() {
        use crate::presentation::components::specs::DropLabel;
        let (mut state, _dialog, _fs) = setup_test_state();
        pane0_with_two_captioned_tabs(&mut state);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::ui_mock::MockListView::new()));

        let label = FileOperationController::drop_label_at(&mut state, null_view_at(0, 0));

        assert_eq!(label, Some(DropLabel::Into("前面タブ".to_string())));
    }

    /// When there is no tab bar, it becomes the trailing name built from the path alone (the FS's
    /// display name is not looked up).
    ///
    /// Fails when: an implementation returns an empty string or the full path when the caption
    /// cannot be obtained.
    #[test]
    fn drop_label_falls_back_to_the_path_without_a_tab_bar() {
        use crate::presentation::components::specs::DropLabel;
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(
            &mut state,
            r"C:\work\project",
            "a.txt",
            r"C:\work\project\a.txt",
        );
        assert!(state.ui.pane_manager.panes[0].tab_control.is_none());

        let label = FileOperationController::drop_label_at(&mut state, null_view_at(0, 0));

        assert_eq!(label, Some(DropLabel::Into("project".to_string())));
    }

    /// A tab that is being listed builds its name from the current location (= the destination),
    /// not from the pre-update strip caption.
    ///
    /// The caption stays old until the listing completes, and the current location advances with
    /// the first batch.
    ///
    /// Fails when: an implementation returns `caption` (`前面タブ`) even during listing.
    #[test]
    fn drop_label_ignores_a_stale_caption_while_listing() {
        use crate::application::job_manager::JobId;
        use crate::presentation::components::specs::{DropDestination, DropLabel};
        let (mut state, _dialog, _fs) = setup_test_state();
        pane0_with_two_captioned_tabs(&mut state);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::ui_mock::MockListView::new()));
        let pane = &mut state.ui.pane_manager.panes[0];
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(r"C:\new")));
        pane.active_tab_mut().in_flight_listing = Some(JobId::from_raw(1));

        assert_eq!(
            FileOperationController::drop_label_at(&mut state, null_view_at(0, 0)),
            Some(DropLabel::Into("new".to_string())),
            "the blank area of the list"
        );

        // The same rule applies to the back tab (Tab destination).
        let back = &mut state.ui.pane_manager.panes[0].tabs[1];
        back.in_flight_listing = Some(JobId::from_raw(2));
        assert_eq!(
            FileOperationController::drop_label_at(
                &mut state,
                DropDestination::Tab {
                    pane_index: 0,
                    tab_index: 1,
                },
            ),
            Some(DropLabel::Into("b".to_string())),
            "the back tab"
        );
    }

    /// A drop onto a folder row of the list gets that row's name.
    ///
    /// Fails when: an implementation returns the tab's caption even though a row is hit.
    #[test]
    fn drop_label_for_a_folder_row_is_the_row_name() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::DropLabel;
        let (mut state, _dialog, _fs) = setup_test_state();
        pane0_with_two_captioned_tabs(&mut state);
        let lv = crate::tests::mocks::ui_mock::MockListView::new();
        lv.model_items.lock().unwrap().push(FileItem::new(
            "dstA".to_string(),
            PathBuf::from(r"C:\a\dstA"),
            FileType::Directory,
            0,
            None,
            0,
        ));
        *lv.folder_hit.lock().unwrap() = Some(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        let label = FileOperationController::drop_label_at(&mut state, null_view_at(0, 0));

        assert_eq!(label, Some(DropLabel::Into("dstA".to_string())));
    }

    /// A folder bar button gets the bookmark's display name. If the generation differs, there is
    /// no destination.
    ///
    /// Fails when: an implementation returns the trailing path name instead of the display name,
    /// or lets an old generation through.
    #[test]
    fn drop_label_for_a_registered_folder_is_its_label() {
        use crate::presentation::components::specs::{DropDestination, DropLabel};
        let (mut state, _dialog, _fs) = setup_test_state();
        state
            .services
            .registered_folder_manager
            .add_with_label(r"C:\dst".to_string(), Some("お気に入り".to_string()));
        let (generation, _) = state.services.registered_folder_manager.snapshot();

        assert_eq!(
            FileOperationController::drop_label_at(
                &mut state,
                DropDestination::RegisteredFolder {
                    index: 0,
                    generation,
                },
            ),
            Some(DropLabel::Into("お気に入り".to_string()))
        );
        assert_eq!(
            FileOperationController::drop_label_at(
                &mut state,
                DropDestination::RegisteredFolder {
                    index: 0,
                    generation: generation + 1,
                },
            ),
            None,
            "a different generation is not made a destination"
        );
    }

    /// The blank area of a synthetic view with no real entity (search results) has no
    /// destination.
    ///
    /// Fails when: an implementation builds the name from the current location without going
    /// through `resolve_drop_target`.
    #[test]
    fn drop_label_without_a_destination_is_none() {
        use crate::domain::virtual_path::SearchQuery;
        let (mut state, _dialog, _fs) = setup_test_state();
        set_pane0(&mut state, r"C:\src", "a.txt", r"C:\src\a.txt");
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\src"))),
                query: Box::new(SearchQuery::new("x")),
            });

        assert_eq!(
            FileOperationController::drop_label_at(&mut state, null_view_at(0, 0)),
            None
        );
    }

    /// A drop onto a tag node of the tree is an assignment with the tag name.
    ///
    /// Fails when: an implementation yields `Into(..)` (showing the name as a transfer
    /// destination).
    #[test]
    fn drop_label_for_a_tag_node_assigns_that_tag() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::{DropLabel, TreeViewOperation};
        use crate::tests::mocks::MockTreeView;

        let (mut state, _dialog, _fs) = setup_test_state();
        let tv = MockTreeView::new(vec![FileItem::new(
            "仕事".to_string(),
            PathBuf::from("tag://work"),
            FileType::Directory,
            0,
            None,
            0,
        )]);
        let node = tv.root_nodes()[0];
        state.ui.tree_view_state.view = Some(Box::new(tv));
        state
            .ui
            .tree_view_state
            .item_map
            .insert(node, VirtualPath::TagQuery { id: "work".into() });

        // The mock tree has 1 row = 2 units, and y = 0 is the first row.
        let label = FileOperationController::drop_label_at(&mut state, null_view_at(0, 0));

        assert_eq!(label, Some(DropLabel::AssignTag("仕事".to_string())));
    }

    /// Carrying an armed pin to another pin row of the same section is a reorder with no name.
    ///
    /// Fails when: an implementation yields `Into(..)` (what is meant as a reorder looks like a
    /// move into a real folder).
    #[test]
    fn drop_label_for_a_pinned_row_is_reorder() {
        use crate::application::pinned_folder_manager::PinnedFolderManager;
        use crate::domain::file_system::{FileItem, FileType};
        use crate::presentation::components::specs::{DropLabel, TreeViewOperation};
        use crate::presentation::windows::window_state::state::PinnedDragSource;
        use crate::tests::mocks::MockTreeView;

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
        let (mut state, _dialog, _fs) = setup_test_state();
        let pinned_root = crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        let tv = MockTreeView::new(vec![dir(pinned_root, "ピン留め")]);
        let section = tv.root_nodes()[0];
        tv.expand_node(section);
        let kids = TreeViewOperation::set_children(
            &tv,
            section,
            vec![dir(r"C:\p1", "p1"), dir(r"C:\p2", "p2")],
        );
        let view = tv.get_handle();
        state.ui.tree_view_state.view = Some(Box::new(tv));
        let item_map = &mut state.ui.tree_view_state.item_map;
        item_map.insert(section, VirtualPath::Physical(PathBuf::from(pinned_root)));
        item_map.insert(kids[0], VirtualPath::from_physical(PathBuf::from(r"C:\p1")));
        item_map.insert(kids[1], VirtualPath::from_physical(PathBuf::from(r"C:\p2")));

        let mgr = Arc::new(PinnedFolderManager::new());
        let urls: Vec<String> = [r"C:\p1", r"C:\p2"]
            .iter()
            .map(|p| VirtualPath::from_physical(PathBuf::from(p)).to_canonical_url())
            .collect();
        mgr.load_state(&urls);
        state.services.cloud_fs.set_pinned_folder_manager(mgr);
        state.ui.pinned_drag_source = Some(PinnedDragSource {
            view,
            url: urls[0].clone(),
        });

        // Rows: 0 = section heading, 1 = p1, 2 = p2 (1 row = 2 units). Carry it to the row of p2.
        let label = FileOperationController::drop_label_at(&mut state, null_view_at(0, 4));

        assert_eq!(label, Some(DropLabel::Reorder));
    }

    /// The operation label of the progress dialog is the verb only (#2018). The summary of the
    /// target (`target`) does not fit in a single-line STATIC 20px high, so
    /// `build_operation_label` takes only `operation` from `pending_op_labels`.
    ///
    /// Fails when: an implementation lets the summary of the target flow into the progress
    /// dialog.
    #[test]
    fn the_progress_dialog_label_shows_the_verb_without_the_target() {
        crate::tests::i18n::init_i18n();
        let (mut state, _dialog, _fs) = setup_test_state();
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.pending_op_labels.insert(
            job_id,
            crate::presentation::windows::window_state::OpLabel::new(crate::fl!(
                "progress-operation-copy"
            ))
            .with_target("report.txt ほか 3 件 → D:\\backup".to_string()),
        );

        let label = FileOperationController::build_operation_label(&state, job_id);

        assert!(
            !label.contains("D:\\backup") && !label.contains("report.txt"),
            "the summary of the target must not be mixed into the operation label of the progress dialog: {label:?}"
        );
        assert_eq!(
            label,
            crate::fl!("progress-operation-copy"),
            "without a remaining count it is the verb itself"
        );
    }

    // ================================================================
    // "(N queued)" counts only the Exclusive lane's waiting line (#2022)
    // ================================================================

    fn descriptor(
        raw_id: u64,
        lane: crate::application::job_manager::JobLane,
        status: crate::application::job_manager::JobStatus,
    ) -> crate::application::job_manager::JobDescriptor {
        crate::application::job_manager::JobDescriptor {
            id: crate::application::job_manager::JobId::from_raw(raw_id),
            status,
            lane,
            op_type: crate::application::job_manager::file_op::COPY_ITEMS,
            submitted_at: std::time::SystemTime::UNIX_EPOCH,
            cancel_requested: false,
        }
    }

    /// The very reproduction of the Issue: a verification (Concurrent, running) started in the
    /// middle of a copy (Exclusive, running) is not waiting in line, so it does not enter the
    /// "queued" count.
    ///
    /// Fails when: an implementation counts "unfinished jobs other than itself" without looking
    /// at the lane (the same mistake as the old `processing_tasks_count - 1`).
    #[test]
    fn queued_exclusive_count_ignores_running_concurrent_jobs() {
        use crate::application::job_manager::{JobLane, JobStatus};
        let jobs = vec![
            descriptor(1, JobLane::Exclusive, JobStatus::Running),
            descriptor(2, JobLane::Concurrent, JobStatus::Running),
        ];
        assert_eq!(
            FileOperationController::queued_exclusive_count(&jobs),
            0,
            "a verification running in parallel is not waiting in line"
        );
    }

    /// Snapshot right after submission: `submit()` also puts a Concurrent job into the registry
    /// as `Queued`, and it becomes `Running` after the spawned thread starts running. The label
    /// update runs synchronously with that `submit()`, so a Concurrent job must not be counted
    /// even when counting with the descriptors of this moment.
    ///
    /// Fails when: an implementation narrows by `status == Queued` alone. "(1 queued)" is
    /// attached at the moment of submission and does not disappear until the next submission or
    /// completion.
    #[test]
    fn queued_exclusive_count_ignores_a_concurrent_job_still_marked_queued() {
        use crate::application::job_manager::{JobLane, JobStatus};
        let jobs = vec![
            descriptor(1, JobLane::Exclusive, JobStatus::Running),
            descriptor(2, JobLane::Concurrent, JobStatus::Queued),
        ];
        assert_eq!(
            FileOperationController::queued_exclusive_count(&jobs),
            0,
            "a Concurrent job is not waiting in line even if it looks `Queued` for a moment"
        );
    }

    /// An Exclusive job submitted while the lane is free is still `Queued` at the moment the
    /// label is assembled, but it is not waiting in line (the worker is about to take it out).
    /// This is the route pointed out in the PR review: submitting a copy while the dialog of a
    /// verification (Concurrent) is displayed.
    ///
    /// Fails when: an implementation counts `Exclusive && Queued` as it is. "(1 queued)" is
    /// attached to the verification dialog and does not disappear until the next submission or
    /// completion.
    #[test]
    fn queued_exclusive_count_does_not_count_the_head_job_when_the_lane_is_idle() {
        use crate::application::job_manager::{JobLane, JobStatus};
        let jobs = vec![
            descriptor(1, JobLane::Concurrent, JobStatus::Running),
            descriptor(2, JobLane::Exclusive, JobStatus::Queued),
        ];
        assert_eq!(
            FileOperationController::queued_exclusive_count(&jobs),
            0,
            "with no running job on Exclusive, the head waiting job is about to run = not waiting in line"
        );
        let jobs = vec![
            descriptor(1, JobLane::Concurrent, JobStatus::Running),
            descriptor(2, JobLane::Exclusive, JobStatus::Queued),
            descriptor(3, JobLane::Exclusive, JobStatus::Queued),
        ];
        assert_eq!(
            FileOperationController::queued_exclusive_count(&jobs),
            1,
            "if the head is about to run, only the one behind it is waiting in line"
        );
    }

    /// Control: all jobs actually waiting in line on the Exclusive lane are counted (the
    /// displayed own job is `Running` and so is naturally excluded, and since the lane is
    /// occupied, the subtraction of the head does not happen either).
    ///
    /// Fails when: an implementation whose narrowing is too strong and drops even the real
    /// waiting queue, or one that subtracts the own job again and shows one fewer.
    #[test]
    fn queued_exclusive_count_counts_exclusive_jobs_waiting_in_line() {
        use crate::application::job_manager::{JobLane, JobStatus};
        let jobs = vec![
            descriptor(1, JobLane::Exclusive, JobStatus::Running),
            descriptor(2, JobLane::Exclusive, JobStatus::Queued),
            descriptor(3, JobLane::Exclusive, JobStatus::Queued),
            descriptor(4, JobLane::Concurrent, JobStatus::Running),
        ];
        assert_eq!(
            FileOperationController::queued_exclusive_count(&jobs),
            2,
            "only the 2 waiting in line; the running own job and the parallel job are not included"
        );
    }

    /// The source of the remaining count is the registry of `JobManager`, not
    /// `processing_tasks_count`. If the registry is empty (0 jobs), no suffix is attached
    /// whatever the processing count is.
    ///
    /// Fails when: an implementation leaves (or also uses) `processing_tasks_count - 1`. With 3
    /// processing, "(2 queued)" is attached and this turns red.
    #[test]
    fn the_remaining_count_comes_from_the_job_manager_not_the_processing_count() {
        crate::tests::i18n::init_i18n();
        let (mut state, _dialog, _fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let job_id = crate::application::job_manager::JobId::from_raw(1);
        state.ui.pending_op_labels.insert(
            job_id,
            crate::presentation::windows::window_state::OpLabel::new(crate::fl!(
                "progress-operation-copy"
            )),
        );
        state.ui.processing_tasks_count = 3;

        let label = FileOperationController::build_operation_label(&state, job_id);

        assert_eq!(
            label,
            crate::fl!("progress-operation-copy"),
            "with no waiting job in the registry, no remaining count is attached whatever the processing count is"
        );
    }

    // ================================================================
    // One progress dialog per job (#2021)
    // ================================================================

    /// When Concurrent and Exclusive run at the same time, the progress of the side that came
    /// later used to be dropped by an early return, and the dialog stayed at one and did not
    /// increase.
    ///
    /// Fails when: an implementation still has the early return that "ignores progress whose
    /// JobId differs from the displayed dialog". The `Created` of job2 is not recorded and
    /// `progress_dialogs.len()` stays at 1.
    #[test]
    fn progress_for_a_second_job_opens_its_own_dialog_instead_of_being_dropped() {
        let (mut state, dialog, _fs) = setup_test_state();
        let job1 = crate::application::job_manager::JobId::from_raw(1);
        let job2 = crate::application::job_manager::JobId::from_raw(2);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job1, 10, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 20, 0),
        );

        assert_eq!(
            state.ui.progress_dialogs.len(),
            2,
            "one is opened per job, so there should be 2"
        );
        let created: Vec<_> = dialog
            .progress_events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ProgressEvent::Created { .. }))
            .cloned()
            .collect();
        assert_eq!(
            created,
            vec![
                ProgressEvent::Created {
                    job_id: job1,
                    slot: 0
                },
                ProgressEvent::Created {
                    job_id: job2,
                    slot: 1
                },
            ],
            "if the early return remains, the Created of job2 is not recorded"
        );
    }

    /// Progress reaches only the window of its own `JobId`.
    ///
    /// Fails when: an implementation sends the progress of all jobs together into a single
    /// dialog (or a wrong routing). The `processed_items: 7` of job2 gets recorded in job1's
    /// window as well.
    #[test]
    fn progress_is_routed_to_the_dialog_of_its_own_job() {
        let (mut state, dialog, _fs) = setup_test_state();
        let job1 = crate::application::job_manager::JobId::from_raw(1);
        let job2 = crate::application::job_manager::JobId::from_raw(2);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job1, 10, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 20, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 20, 7),
        );

        let events = dialog.progress_events.lock().unwrap();
        assert!(
            events.contains(&ProgressEvent::Progress {
                job_id: job2,
                processed_items: 7
            }),
            "progress should have reached job2's own window: {events:?}"
        );
        assert!(
            !events.contains(&ProgressEvent::Progress {
                job_id: job1,
                processed_items: 7
            }),
            "job2's progress must not be mixed into job1's window: {events:?}"
        );
    }

    /// The completion of one job closes only its own dialog, and the remaining dialogs update
    /// their labels (because the remaining count may have decreased).
    ///
    /// Fails when: an implementation closes all dialogs regardless of the completed job, or one
    /// that forgets to update the labels of the remaining dialogs after closing.
    #[test]
    fn completing_one_job_closes_only_its_own_dialog_and_relabels_the_rest() {
        let (mut state, dialog, _fs) = setup_test_state();
        let job1 = crate::application::job_manager::JobId::from_raw(1);
        let job2 = crate::application::job_manager::JobId::from_raw(2);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job1, 10, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 20, 0),
        );
        dialog.progress_events.lock().unwrap().clear();

        FileOperationController::handle_file_op_complete(
            &mut state,
            window,
            CompletePayload {
                subjects: None,
                job_id: job1,
                op_type: crate::application::job_manager::file_op::COPY_ITEMS,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        let events = dialog.progress_events.lock().unwrap();
        let closed: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, ProgressEvent::Closed { .. }))
            .cloned()
            .collect();
        assert_eq!(
            closed,
            vec![ProgressEvent::Closed { job_id: job1 }],
            "only the one of the completed job1 is closed: {events:?}"
        );
        assert!(
            !state.ui.progress_dialogs.contains_key(&job1),
            "the entry of the completed job1 should have been removed"
        );
        assert!(
            state.ui.progress_dialogs.contains_key(&job2),
            "the dialog of job2 should remain"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ProgressEvent::Label { job_id, .. } if *job_id == job2)),
            "the label of the remaining job2 should have been updated: {events:?}"
        );
    }

    /// When a new window opens (= that job started running), the labels of the windows already
    /// open are re-fetched as well (#1475). Under parallel execution, a job submitted next to a
    /// running job looks `Queued` only at the moment of submission, and "(1 queued)" of the
    /// neighboring window remains until the next event.
    ///
    /// Fails when: an implementation only creates the window and does not update the labels of
    /// the other windows.
    #[test]
    fn opening_a_new_dialog_relabels_the_dialogs_already_open() {
        let (mut state, dialog, _fs) = setup_test_state();
        let job1 = crate::application::job_manager::JobId::from_raw(1);
        let job2 = crate::application::job_manager::JobId::from_raw(2);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job1, 10, 0),
        );
        dialog.progress_events.lock().unwrap().clear();

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 20, 0),
        );

        let events = dialog.progress_events.lock().unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ProgressEvent::Label { job_id, .. } if *job_id == job1)),
            "when job2's window opened, job1's label should have been re-fetched: {events:?}"
        );
    }

    /// The cascade step is "the smallest value not used by the open dialogs" (#2021). The step of
    /// a closed dialog is reused by the next window.
    ///
    /// Fails when: an implementation pins the step at 0 always, or increases it monotonically
    /// and never reuses it.
    #[test]
    fn new_dialogs_take_the_lowest_free_slot() {
        let (mut state, dialog, _fs) = setup_test_state();
        let job1 = crate::application::job_manager::JobId::from_raw(1);
        let job2 = crate::application::job_manager::JobId::from_raw(2);
        let job3 = crate::application::job_manager::JobId::from_raw(3);
        let window = HWND(std::ptr::null_mut());

        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job1, 10, 0),
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job2, 10, 0),
        );
        FileOperationController::handle_file_op_complete(
            &mut state,
            window,
            CompletePayload {
                subjects: None,
                job_id: job1,
                op_type: crate::application::job_manager::file_op::COPY_ITEMS,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );
        FileOperationController::handle_file_op_progress(
            &mut state,
            window,
            progress_payload(job3, 10, 0),
        );

        let created: Vec<_> = dialog
            .progress_events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, ProgressEvent::Created { .. }))
            .cloned()
            .collect();
        assert_eq!(
            created,
            vec![
                ProgressEvent::Created {
                    job_id: job1,
                    slot: 0
                },
                ProgressEvent::Created {
                    job_id: job2,
                    slot: 1
                },
                ProgressEvent::Created {
                    job_id: job3,
                    slot: 0
                },
            ],
            "job3 after job1 closed should go back to the free step 0"
        );

        assert_eq!(
            FileOperationController::next_free_slot([0, 1].into_iter()),
            2
        );
        assert_eq!(FileOperationController::next_free_slot([1].into_iter()), 0);
        assert_eq!(
            FileOperationController::next_free_slot(std::iter::empty()),
            0
        );
    }

    /// "(N queued)" is attached only to the dialogs of Exclusive-lane jobs (#2021).
    ///
    /// Fails when: an implementation returns `queued_exclusive_count` as it is without looking at
    /// the lane. "(2 queued)" gets attached to the dialog of a Concurrent job (verification,
    /// etc.) as well.
    #[test]
    fn the_remaining_count_is_appended_only_to_the_exclusive_jobs_label() {
        use crate::application::job_manager::{JobLane, JobStatus};
        let jobs = vec![
            descriptor(1, JobLane::Exclusive, JobStatus::Running),
            descriptor(2, JobLane::Exclusive, JobStatus::Queued),
            descriptor(3, JobLane::Exclusive, JobStatus::Queued),
            descriptor(4, JobLane::Concurrent, JobStatus::Running),
        ];
        assert_eq!(
            FileOperationController::remaining_for(
                &jobs,
                crate::application::job_manager::JobId::from_raw(1)
            ),
            2,
            "an Exclusive job gets the waiting line of the Exclusive lane"
        );
        assert_eq!(
            FileOperationController::remaining_for(
                &jobs,
                crate::application::job_manager::JobId::from_raw(4)
            ),
            0,
            "it is not attached to a Concurrent job"
        );
        assert_eq!(
            FileOperationController::remaining_for(
                &jobs,
                crate::application::job_manager::JobId::from_raw(99)
            ),
            0,
            "0 if the registry has no descriptor"
        );
    }

    /// #2353: when a single rename ends up with an alias (`b (2).txt`) to avoid a conflict, the
    /// cursor's following target is replaced with the real name. With the planned name left as it
    /// is, the cursor after the re-listing would land on the conflicting `b.txt` of someone else.
    /// Only a tab that "has the planned name as its following target and is viewing the plan's
    /// parent folder" is replaced.
    #[test]
    fn rename_cursor_follows_the_actual_destination() {
        use crate::application::job_manager::{JobId, TransferUndoInfo};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::presentation::windows::window_state::undo_controller::{
            JobHistoryContext, OperationRecord,
        };

        let fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let record = || {
            JobHistoryContext::Forward(OperationRecord::Rename {
                fs: fs.clone(),
                old_path: PathBuf::from("C:\\d\\a.txt"),
                old_name: "a.txt".to_string(),
                new_path: PathBuf::from("C:\\d\\b.txt"),
                new_name: "b.txt".to_string(),
            })
        };
        let info = |new: &str| TransferUndoInfo {
            virtual_trash_fs: None,
            trash_gone: Vec::new(),
            removed_sources: Default::default(),
            ensured_dirs: Default::default(),
            virtual_trashed: Vec::new(),
            links: Default::default(),
            items: vec![(PathBuf::from("C:\\d\\a.txt"), PathBuf::from(new))],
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
            unarrived: Vec::new(),
            exact_sent_dirs: Default::default(),
            arrived_names: Default::default(),
            partly_arrived: Vec::new(),
            merged_arrivals: Vec::new(),
            renamed_below: Default::default(),
            gone_sources: Vec::new(),
        };
        let id = JobId::from_raw(1);
        let setup = |after: &str, dir: &str| {
            let mut state = create_test_state();
            state.ui.undo.pending.insert(id, record());
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.navigator
                .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from(dir)));
            tab.select_after_op = Some(after.to_string());
            state
        };
        let after = |state: &WindowState| {
            state.ui.pane_manager.panes[0]
                .active_tab()
                .select_after_op
                .clone()
        };

        // The real name differs from the plan: it is replaced.
        let mut state = setup("b.txt", "C:\\d");
        FileOperationController::retarget_rename_cursor(
            &mut state,
            id,
            Some(&info("C:\\d\\b (2).txt")),
        );
        assert_eq!(after(&state).as_deref(), Some("b (2).txt"));

        // A tab viewing an ancestor (where an item beneath was renamed in the flattened view) is
        // also replaced.
        let mut state = setup("b.txt", "C:\\");
        FileOperationController::retarget_rename_cursor(
            &mut state,
            id,
            Some(&info("C:\\d\\b (2).txt")),
        );
        assert_eq!(after(&state).as_deref(), Some("b (2).txt"));

        // The real name is as planned / no results: left as it is.
        let mut state = setup("b.txt", "C:\\d");
        FileOperationController::retarget_rename_cursor(
            &mut state,
            id,
            Some(&info("C:\\d\\b.txt")),
        );
        assert_eq!(after(&state).as_deref(), Some("b.txt"));
        FileOperationController::retarget_rename_cursor(&mut state, id, None);
        assert_eq!(after(&state).as_deref(), Some("b.txt"));

        // A tab that moved to another folder / a tab with another following target is not
        // touched.
        let mut state = setup("b.txt", "C:\\elsewhere");
        FileOperationController::retarget_rename_cursor(
            &mut state,
            id,
            Some(&info("C:\\d\\b (2).txt")),
        );
        assert_eq!(after(&state).as_deref(), Some("b.txt"));
        let mut state = setup("z.txt", "C:\\d");
        FileOperationController::retarget_rename_cursor(
            &mut state,
            id,
            Some(&info("C:\\d\\b (2).txt")),
        );
        assert_eq!(after(&state).as_deref(), Some("z.txt"));
    }

    /// The recording point of the persistent operation log (#1449) records exactly one entry for
    /// the completion of a job that declared its subjects, and reads its source **before the Undo
    /// context is consumed**.
    ///
    /// If the read were moved after `UndoController::handle_completion`, the context would
    /// already have been removed, and every Undo and Redo would be recorded as "normal"
    /// (self-review medium). The scan test only looks at the number of recording points, so the
    /// contents are pinned here.
    #[test]
    fn the_completion_records_one_entry_with_the_undo_origin() {
        use crate::application::operation_log::{LogOrigin, OperationSubjects, SubjectItem};
        use crate::presentation::components::operation_log::capture_records;
        use crate::presentation::windows::window_state::undo_controller::{
            HistoryEntry, JobHistoryContext, OperationRecord,
        };

        let (mut state, _, _) = setup_test_state();
        let job_id = crate::application::job_manager::JobId::from_raw(4242);
        state.ui.undo.pending.insert(
            job_id,
            JobHistoryContext::Undo(HistoryEntry::from(OperationRecord::Opaque {
                op_type: crate::application::job_manager::file_op::DELETE_ITEMS,
            })),
        );
        let subjects = OperationSubjects::new(
            [SubjectItem::of(
                "a.txt",
                std::path::Path::new("C:\\w\\a.txt"),
            )],
            None,
        );
        let recorded = capture_records(|| {
            FileOperationController::handle_file_op_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                CompletePayload {
                    job_id,
                    op_type: crate::application::job_manager::file_op::DELETE_ITEMS,
                    result: Ok(()),
                    transfer_undo: None,
                    transfer_report: None,
                    subjects: Some(subjects),
                },
            );
        });
        assert_eq!(
            recorded.len(),
            1,
            "a completion that declared its subjects is recorded exactly once"
        );
        assert_eq!(recorded[0].origin, LogOrigin::Undo);
        assert_eq!(recorded[0].items[0].path, "C:\\w\\a.txt");
        assert!(
            !state.ui.undo.pending.contains_key(&job_id),
            "premise: the completion handling consumes the Undo context (so reading before the consumption has meaning)"
        );
    }

    /// The completion of a job that declares no subjects (a read-only one) is not recorded.
    #[test]
    fn a_completion_without_subjects_records_nothing() {
        use crate::presentation::components::operation_log::capture_records;

        let (mut state, _, _) = setup_test_state();
        let recorded = capture_records(|| {
            FileOperationController::handle_file_op_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                CompletePayload {
                    job_id: crate::application::job_manager::JobId::from_raw(4243),
                    op_type: crate::application::job_manager::file_op::HASH_FILES,
                    result: Ok(()),
                    transfer_undo: None,
                    transfer_report: None,
                    subjects: None,
                },
            );
        });
        assert!(recorded.is_empty(), "{recorded:?}");
    }
}
