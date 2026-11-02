use crate::application::job_manager::{FileOperationNotifier, JobId};
use crate::domain::ProgressInfo;
use crate::domain::archive_format::{ArchiveFormat, CompressionLevel};
use crate::domain::error::AppError;
use crate::domain::job_ui::UnattendedPolicy;
use crate::presentation::dialogs::duplicate_dialog::DeleteTarget;
use crate::presentation::dialogs::file_operation_dialog::CompressChoice;
use crate::presentation::dialogs::service::{DialogService, ProgressDialog};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

pub type CompletionLog = (usize, Result<(), String>);

pub struct CapturingFileOperationNotifier {
    pub progress: Arc<Mutex<Vec<ProgressInfo>>>,
    pub completions: Arc<Mutex<Vec<CompletionLog>>>,
    /// The `TransferUndoInfo` (results) carried by the completion notification. Kept to verify
    /// that a job reports "what it actually applied/transferred" correctly whether it succeeded
    /// or not (#939).
    pub transfer_undos: Arc<Mutex<Vec<Option<crate::application::job_manager::TransferUndoInfo>>>>,
    /// The `TransferReport` carried by the completion notification (the list of items that were
    /// not carried; #1904).
    /// **Kept separately from `transfer_undos`** — a transfer that overwrote drops its Undo
    /// record, so looking only at that one cannot tell it apart from "no list was produced
    /// either".
    pub transfer_reports: Arc<Mutex<Vec<Option<crate::application::job_manager::TransferReport>>>>,
    /// The subjects of the operation carried by the completion notification
    /// (`FileJob::log_subjects`; persistent operation log #1449).
    pub subjects: Arc<Mutex<Vec<Option<crate::application::operation_log::OperationSubjects>>>>,
    /// The text of a completion that was turned from a job body's panic (#2626). `run_job`
    /// turns a panic into an `Err` completion, so an `assert!` inside a job or a mock's "must
    /// not be called" `panic!` would **go green as an expected failure** in a test that only
    /// looks at `is_err()`. To prevent that, `wait_*` fails immediately unless
    /// [`accept_job_panics`](Self::accept_job_panics) is set.
    job_panics: Arc<Mutex<Vec<String>>>,
    accept_job_panics: bool,
}

impl Default for CapturingFileOperationNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl CapturingFileOperationNotifier {
    pub fn new() -> Self {
        Self {
            progress: Arc::new(Mutex::new(Vec::new())),
            completions: Arc::new(Mutex::new(Vec::new())),
            transfer_undos: Arc::new(Mutex::new(Vec::new())),
            transfer_reports: Arc::new(Mutex::new(Vec::new())),
            subjects: Arc::new(Mutex::new(Vec::new())),
            job_panics: Arc::new(Mutex::new(Vec::new())),
            accept_job_panics: false,
        }
    }

    /// For tests that expect a job to panic (#2626). Does not fail the wait on a
    /// panic-originated completion.
    pub fn accept_job_panics() -> Self {
        Self {
            accept_job_panics: true,
            ..Self::new()
        }
    }

    /// Waits until the job of `op_type` submitted to the `JobManager` completes.
    ///
    /// `JobManager::run_job` calls `notify_complete` **after** it has run the job body (i.e. the
    /// calls into `MockFileSystem`), so by the time the completion notification arrives, the
    /// records in `MockFileSystem::get_calls()` are already done. The removal from the registry
    /// also comes before `notify_complete`, so once the notification has been observed,
    /// `JobManager::job_status()` reliably returns `None` (#450).
    ///
    /// Waiting with a fixed sleep would fall short and turn flaky on a machine busy with other
    /// builds, so this polls until the condition is met (#1076 / #1143).
    ///
    /// Every job flows its completion notification into the same `FileOperationNotifier`
    /// whatever its lane, so the target job is identified by `op_type`, not by the number of
    /// notifications (leaving the wait on the completion of a different kind of job would bring
    /// back the same flakiness as a fixed sleep).
    ///
    /// The mark of the wait is the push into `completions`. `notify_complete` is contracted to
    /// push into `completions` **only after it has finished the other records
    /// (`transfer_undos`)**, so once this wait is left, every record can be read.
    pub fn wait_for_completion(&self, op_type: usize) {
        self.wait_until(
            || {
                self.completions
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(completed_op, _)| *completed_op == op_type)
            },
            &format!("completion notification of the job with op_type={op_type}"),
        );
    }

    /// Waits until `count` completion notifications have accumulated.
    ///
    /// Used when one test submits several jobs and also verifies the **order** of `completions`
    /// (waiting per `op_type` would miss a later job that has not arrived yet).
    pub fn wait_for_completion_count(&self, count: usize) {
        self.wait_until(
            || self.completions.lock().unwrap().len() >= count,
            &format!("{count} job completion notifications"),
        );
    }

    /// Polls until `cond` becomes true. On timeout it panics, showing what it was waiting for.
    ///
    /// The upper limit is the shared value of [`crate::tests::wait`]. **Do not make it short
    /// here** — this wait is a means of synchronization, not a check on how fast the completion
    /// notification is (#1689).
    ///
    /// If a job's panic arrives as a completion while waiting, it fails on the spot instead of
    /// leaving the wait (#2626).
    ///
    /// **Evaluate `cond()` first, then look at the panic records.** `notify_complete` writes
    /// `job_panics` before `completions`, so in this order the panic of a completion that
    /// `cond()` observed is always visible. In the reverse order, both could be written right
    /// after the records were looked at, so only `cond()` turns true and the panic slips through.
    fn wait_until(&self, cond: impl Fn() -> bool, waiting_for: &str) {
        crate::tests::wait::until(
            || {
                let done = cond();
                if !self.accept_job_panics {
                    let panics = self.job_panics.lock().unwrap();
                    assert!(
                        panics.is_empty(),
                        "a job panicked (run_job turned it into an Err completion): {panics:?}"
                    );
                }
                done
            },
            waiting_for,
        );
    }
}

impl FileOperationNotifier for CapturingFileOperationNotifier {
    fn notify_progress(&self, _job_id: JobId, info: ProgressInfo) {
        self.progress.lock().unwrap().push(info);
    }

    fn notify_complete(
        &self,
        _job_id: JobId,
        op_type: usize,
        result: Result<(), AppError>,
        transfer_undo: Option<crate::application::job_manager::TransferUndoInfo>,
        transfer_report: Option<crate::application::job_manager::TransferReport>,
        subjects: Option<crate::application::operation_log::OperationSubjects>,
    ) {
        if let Err(AppError::InternalError(crate::domain::error::ErrorDetail::Localized {
            key,
            args,
        })) = &result
            && *key == crate::application::job_manager::JOB_PANICKED_KEY
        {
            self.job_panics.lock().unwrap().push(format!("{args:?}"));
        }
        let res: Result<(), String> = result.map_err(|e| e.to_string());
        // The push into `completions` is done **last**. `wait_for_completion` uses it as the
        // mark of completion, so unless the other records are finished first, the side that left
        // the wait would read `transfer_undos` while it is still empty (the records live in
        // separate Mutexes, so pushing after the mark gives no ordering guarantee).
        self.transfer_undos.lock().unwrap().push(transfer_undo);
        self.transfer_reports.lock().unwrap().push(transfer_report);
        self.subjects.lock().unwrap().push(subjects);
        self.completions.lock().unwrap().push((op_type, res));
    }
}

/// The events that the progress dialog mock records (#2021). Lets a test confirm what reached
/// which job's window, including that each job has its own independent window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgressEvent {
    Created {
        job_id: JobId,
        slot: usize,
    },
    Progress {
        job_id: JobId,
        processed_items: usize,
    },
    Label {
        job_id: JobId,
        text: String,
    },
    Closed {
        job_id: JobId,
    },
}

/// The progress dialog mock. In addition to the strings passed to `set_rate`, it records what
/// reached which job's window as [`ProgressEvent`]s, so a test can confirm both the wiring of
/// speed and remaining time (#904) and the independence of each job's window (#2021).
pub struct MockProgressDialog {
    pub job_id: JobId,
    pub events: Arc<Mutex<Vec<ProgressEvent>>>,
    pub rate_texts: Arc<Mutex<Vec<String>>>,
}
impl ProgressDialog for MockProgressDialog {
    fn show(
        &mut self,
        _title: &str,
        _operation: &str,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> anyhow::Result<()> {
        Ok(())
    }
    fn set_progress(&self, info: &crate::domain::file_system::ProgressInfo) {
        self.events.lock().unwrap().push(ProgressEvent::Progress {
            job_id: self.job_id,
            processed_items: info.processed_items,
        });
    }
    fn set_operation_label(&self, text: &str) {
        self.events.lock().unwrap().push(ProgressEvent::Label {
            job_id: self.job_id,
            text: text.to_string(),
        });
    }
    fn set_rate(&self, text: &str) {
        self.rate_texts.lock().unwrap().push(text.to_string());
    }
    fn reveal(&self) {}
    fn close(&mut self) {
        self.events.lock().unwrap().push(ProgressEvent::Closed {
            job_id: self.job_id,
        });
    }
}

type RegisteredFolderDialogResult = (
    Option<crate::presentation::dialogs::registered_folder_dialog::RegisteredFolderPick>,
    bool,
);
/// The return value of the compress dialog (#866 / #1650 / #1454 / #1478) = (the archive name
/// entered, the format chosen in the combo, the string in the password field, the compression
/// level, the check state of individual compression).
type CompressDialogResult = (String, ArchiveFormat, String, CompressionLevel, bool);
/// The arguments passed to the compress dialog = (initial name, initially selected format,
/// initially selected level).
type CompressDialogCall = (String, ArchiveFormat, CompressionLevel);
/// The return value of the split dialog (#868) = (the base name entered, the string in the size
/// field).
type SplitDialogResult = (String, String);
/// The arguments passed to the split dialog = (initial name, initial size, preset candidates).
type SplitDialogCall = (String, String, Vec<String>);
/// The return value of the new-folder dialog (#1412 / #1483)
/// = (the folder name entered, whether to move, whether to open after creating).
type CreateDirDialogResult = (String, bool, bool);
/// The return value of the extract-destination dialog (#1364) = (the destination entered,
/// whether to strip the single root).
type ExtractDialogResult = (String, bool);
/// The return value of the destination-entry dialog (#2017 / #1473)
/// = (the destination entered, the conflict policy chosen, the string in the name field (`None`
/// if there is no row)).
type TransferDestDialogResult = (String, Option<UnattendedPolicy>, Option<String>);
/// The arguments passed to the destination-entry dialog = (title, initial value, initial policy,
/// initial value of the name row). The fourth is `Some` only when opened from `copy-as` /
/// `move-as` (#1473).
type TransferDestDialogCall = (String, String, Option<UnattendedPolicy>, Option<String>);
/// The return value of the destination-entry dialog for creating a link (#1342) = (the
/// destination entered, the kind chosen).
type CreateLinkDialogResult = (String, crate::domain::link::LinkMode);

/// Work to run while the folder compare dialog is open (#2283).
type CompareDuringModal = Arc<
    Mutex<
        Option<
            Box<dyn FnOnce(&mut crate::presentation::windows::window_state::WindowState) + Send>,
        >,
    >,
>;

pub struct MockDialogService {
    pub error_calls: Arc<Mutex<Vec<(String, String)>>>,
    pub confirm_results: Arc<Mutex<VecDeque<bool>>>,
    /// The record of the `(title, body)` passed to the generic confirm dialog (#1484).
    /// Whether it was shown is observed through the call list, not through leftover return
    /// values (the same reason as [`rename_calls`](Self::rename_calls) — with a mock that
    /// returns `false` by default, "called and refused" and "not called" cannot be told apart
    /// from the result).
    pub confirm_calls: Arc<Mutex<Vec<(String, String)>>>,
    pub rename_results: Arc<Mutex<VecDeque<Option<String>>>>,
    /// The record of the current names passed to the single rename dialog (to verify the `..`
    /// exclusion of #1274). Whether it was opened is observed through the call list, not
    /// through leftover return values.
    pub rename_calls: Arc<Mutex<Vec<String>>>,
    pub delete_confirm_results: Arc<Mutex<VecDeque<bool>>>,
    /// The list of display names passed to the latest delete confirm dialog (to verify that the
    /// real names are passed).
    pub delete_confirm_names: Arc<Mutex<Vec<String>>>,
    /// Whether the latest delete confirm dialog was called as a permanent deletion (#862).
    pub delete_confirm_permanent: Arc<Mutex<Option<bool>>>,
    /// The heading passed to the latest delete confirm dialog (conditional deletion, #2240).
    /// `None` is the default heading.
    pub delete_confirm_summary: Arc<Mutex<Option<String>>>,
    pub overwrite_results: Arc<
        Mutex<VecDeque<crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice>>,
    >,
    /// The record of the conflict information passed to the overwrite confirm dialog (to verify
    /// the comparison material of #801).
    pub overwrite_conflicts: Arc<Mutex<Vec<crate::domain::job_ui::ConflictInfo>>>,
    /// The **gate** of the overwrite confirm dialog (#1475). While `true`,
    /// `show_overwrite_confirm_dialog` does not return after pushing `"enter"` into
    /// `overwrite_events` at the entrance, imitating a state where the modal loop keeps running
    /// until the user closes the dialog. Open it with [`release_overwrite_dialogs`].
    ///
    /// "The second does not open before the first is closed" can only be measured by **leaving
    /// the first open** — with a mock that returns immediately, the call list is the same
    /// whether the gate exists or not (the same shape as #1689's "make the not-yet-done state
    /// with a gated mock").
    ///
    /// [`release_overwrite_dialogs`]: Self::release_overwrite_dialogs
    pub overwrite_hold: Arc<(Mutex<bool>, std::sync::Condvar)>,
    /// The sequence of entrances (`"enter"`) and exits (`"exit"`) of the overwrite confirm
    /// dialog. Whether the gate exists is read from this order (`enter, exit, enter, exit` or
    /// `enter, enter, …`).
    pub overwrite_events: Arc<Mutex<Vec<&'static str>>>,
    pub registered_folder_results: Arc<Mutex<VecDeque<RegisteredFolderDialogResult>>>,
    /// The return value of the batch rename dialog (#935). Queuing `None` is equivalent to
    /// cancel.
    pub batch_rename_results:
        Arc<Mutex<VecDeque<Option<crate::application::batch_rename::RenamePlan>>>>,
    /// The list of `(path, display name)` passed to the latest batch rename dialog (to verify
    /// the targets).
    pub batch_rename_items: Arc<Mutex<Vec<(std::path::PathBuf, String)>>>,
    /// The list of named presets passed to the latest batch rename dialog (#1452; to verify the
    /// input).
    pub batch_rename_presets_in: Arc<Mutex<Vec<crate::domain::config::BatchRenamePresetConfig>>>,
    /// The preset list that the batch rename dialog returns (#1452). Setting `Some` is
    /// equivalent to "the user saved/deleted", and the caller is expected to write it back to
    /// the settings.
    pub batch_rename_presets_out:
        Arc<Mutex<Option<Vec<crate::domain::config::BatchRenamePresetConfig>>>>,
    /// The return value of the folder compare dialog (#861). Queuing `None` is equivalent to
    /// cancel.
    pub compare_results:
        Arc<Mutex<VecDeque<Option<crate::application::folder_compare::CompareCriteria>>>>,
    /// The path of the opposite pane passed to the latest folder compare dialog (to verify the
    /// comparison counterpart).
    pub compare_other_path: Arc<Mutex<Option<String>>>,
    /// Work to run only once "while the folder compare dialog is open" (#2283).
    ///
    /// Reproduces the situation where an asynchronous pane transition completes during the
    /// modal. It receives the `WindowState` that `with_modal_pump` loaded (the product side
    /// does not borrow `WindowState` during the modal, #1942).
    pub compare_during_modal: CompareDuringModal,
    /// The return value of the duplicate search options dialog (#1466). Queuing `None` is
    /// equivalent to cancel. If nothing is queued, it cancels (the same as the default of the
    /// other dialogs).
    pub duplicate_options_results: Arc<
        Mutex<
            VecDeque<
                Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions>,
            >,
        >,
    >,
    /// The requests passed to the duplicate search options dialog (one element per call).
    pub duplicate_options_requests: Arc<
        Mutex<Vec<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest>>,
    >,
    /// The return value of the sync preview (#940 / #1383). Empty is equivalent to `Cancel`.
    pub sync_preview_results:
        Arc<Mutex<VecDeque<crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome>>>,
    /// The scan result passed to the latest sync preview (to verify the differences).
    pub sync_preview_scan: Arc<Mutex<Option<crate::application::folder_sync::SyncScan>>>,
    /// The initial mode, options and overrides passed to the latest sync preview (#1383; to
    /// verify that a rescan carries them over).
    pub sync_preview_initial: Arc<
        Mutex<
            Option<(
                crate::application::folder_sync::SyncMode,
                crate::application::folder_sync::SyncOptions,
                crate::application::folder_sync::SyncOverrides,
            )>,
        >,
    >,
    /// The `(left, right)` display paths passed to the latest sync preview (to verify the
    /// direction).
    pub sync_preview_paths: Arc<Mutex<Option<(String, String)>>>,
    /// The computation results passed to the file verify dialog (#643). One element is pushed
    /// per call (kept as a call list rather than an `Option` so that opening it is visible even
    /// with an empty result).
    pub file_verify_calls: Arc<Mutex<Vec<Vec<crate::application::file_hash::FileHashEntry>>>>,
    /// Whether the call passed to the file verify dialog "was a target of signature
    /// verification" (#1240). Lined up with the same indices as `file_verify_calls`.
    pub file_verify_signature_checked: Arc<Mutex<Vec<bool>>>,
    /// The return value of the duplicate files dialog (#879). Queuing `None` is equivalent to
    /// "just closed".
    pub duplicate_results: Arc<Mutex<VecDeque<Option<Vec<DeleteTarget>>>>>,
    /// The scan result passed to the latest duplicate files dialog (to verify the decision).
    pub duplicate_scan: Arc<Mutex<Option<crate::application::duplicate_finder::DuplicateScan>>>,
    /// The strings passed to the speed / remaining-time row of the progress dialog (#904).
    pub progress_rate_texts: Arc<Mutex<Vec<String>>>,
    /// The counts passed when a progress dialog was created (they affect the choice between the
    /// single-file and multi-file variants, #2577).
    pub progress_created_totals: Arc<Mutex<Vec<usize>>>,
    /// The record of the events that reached progress dialogs (creation, progress, label, close;
    /// #2021). Used to confirm in a test that each job has its own independent window.
    pub progress_events: Arc<Mutex<Vec<ProgressEvent>>>,
    /// The return value of the input dialog (`show_input_dialog`). Queuing `None` is equivalent
    /// to cancel.
    pub input_results: Arc<Mutex<VecDeque<Option<String>>>>,
    /// The record of the `(title, initial value)` passed to the input dialog (to verify the
    /// duplicate name of #1087). Also used to decide whether the dialog was opened.
    pub input_calls: Arc<Mutex<Vec<(String, String)>>>,
    /// The string in the duplicate count field that the duplicate name input
    /// (`show_duplicate_name_dialog`, #2677) returns. The name is taken from `input_results`;
    /// if this is empty, it is `"1"` (equivalent to confirming without touching the field).
    pub duplicate_count_results: Arc<Mutex<VecDeque<String>>>,
    /// The return value of the compress dialog (#866). Queuing `None` is equivalent to cancel.
    pub compress_results: Arc<Mutex<VecDeque<Option<CompressDialogResult>>>>,
    /// The record of the `(initial name, initially selected format, initially selected level)`
    /// passed to the compress dialog. **The initial selection is recorded too** so that a test
    /// can confirm that the restoration of the previous selection works.
    pub compress_calls: Arc<Mutex<Vec<CompressDialogCall>>>,
    /// The return value of the options dialog of the list export (#1366). Queuing `None` is
    /// equivalent to cancel. If nothing is queued, it is `None` (nothing is written even if it
    /// is opened).
    pub export_list_results:
        Arc<Mutex<VecDeque<Option<crate::application::list_export::ExportOptions>>>>,
    /// The record of the description of the target passed to the options dialog (whether it was
    /// opened, and the count and whether recursion is possible).
    pub export_list_calls:
        Arc<Mutex<Vec<crate::presentation::dialogs::export_list_dialog::ExportDialogRequest>>>,
    /// The return value of the checksum file creation dialog (#1391). Queuing `None` is
    /// equivalent to cancel. If nothing is queued, it is `None`.
    pub checksum_create_results: Arc<
        Mutex<
            VecDeque<
                Option<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice>,
            >,
        >,
    >,
    /// The record of the description of the target passed to the creation dialog.
    pub checksum_create_calls: Arc<
        Mutex<Vec<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateRequest>>,
    >,
    /// The return value of the bulk file creation dialog (#2678). Queuing `None` is equivalent
    /// to cancel. If nothing is queued, it is `None`.
    pub bulk_create_results: Arc<
        Mutex<VecDeque<Option<crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice>>>,
    >,
    /// The record of the material passed to the bulk creation dialog.
    pub bulk_create_calls:
        Arc<Mutex<Vec<crate::presentation::dialogs::bulk_create_dialog::BulkCreateRequest>>>,
    /// The record of the results passed to the result dialog of verifying with a checksum
    /// (#1391).
    pub checksum_verify_calls:
        Arc<Mutex<Vec<crate::application::checksum_file::ChecksumVerifyOutcome>>>,
    /// The return value of the character encoding conversion dialog (#1369). Queuing `None` is
    /// equivalent to cancel. If nothing is queued, it is `None`.
    pub text_convert_results: Arc<
        Mutex<
            VecDeque<Option<crate::presentation::dialogs::text_convert_dialog::TextConvertChoice>>,
        >,
    >,
    /// The record of the detection results passed to the character encoding conversion dialog.
    pub text_convert_calls:
        Arc<Mutex<Vec<crate::presentation::dialogs::text_convert_dialog::TextConvertRequest>>>,
    /// The return value of the auto-sort dialog (#1368). Queuing `None` is equivalent to
    /// cancel. If nothing is queued, it is `None`.
    pub similar_sort_results: Arc<
        Mutex<
            VecDeque<Option<crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice>>,
        >,
    >,
    /// The record of the material passed to the auto-sort dialog.
    pub similar_sort_calls:
        Arc<Mutex<Vec<crate::presentation::dialogs::similar_sort_dialog::SimilarSortRequest>>>,
    /// The return value of the choice of save destination (#1366). Queuing `None` is equivalent
    /// to cancel.
    pub export_path_results: Arc<Mutex<VecDeque<Option<std::path::PathBuf>>>>,
    /// The record of the formats passed to the choice of save destination.
    pub export_path_calls: Arc<Mutex<Vec<crate::application::list_export::ExportFormat>>>,
    /// The return value of the password entry dialog (#1397). Queuing `None` is equivalent to
    /// cancel.
    pub archive_password_results: Arc<Mutex<VecDeque<Option<String>>>>,
    /// The record of the `(archive name, kind of wording)` passed to the password entry dialog.
    /// **The kind is recorded too** so that a test can confirm that after a wrong password the
    /// wording changes to a re-entry.
    pub archive_password_calls: Arc<
        Mutex<
            Vec<(
                String,
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
            )>,
        >,
    >,
    /// A hook to run **while the password entry dialog is open** (#1961). Defaults to `None`.
    ///
    /// The product's modal loop keeps delivering posts while it is open, so the shape "the
    /// second arrives while the first is open" occurs. Running this before returning the answer
    /// lets a test create that shape (it calls `crate::tests::modal_pump::deliver_pending`).
    #[allow(clippy::type_complexity)]
    pub archive_password_on_show: Arc<Mutex<Option<Box<dyn Fn() + Send>>>>,
    /// The return value `(base name, string in the size field)` of the split dialog (#868).
    /// `None` is equivalent to cancel.
    pub split_results: Arc<Mutex<VecDeque<Option<SplitDialogResult>>>>,
    /// The record of the `(initial name, initial size, preset candidates)` passed to the split
    /// dialog. **The candidates are recorded too** so that a test can confirm that the presets
    /// arrive assembled together with their translated text.
    pub split_calls: Arc<Mutex<Vec<SplitDialogCall>>>,
    /// The return value `(name, whether to move the selected items, whether to open after
    /// creating)` of the new-folder dialog (#1412 / #1483). Queuing `None` is equivalent to
    /// cancel.
    pub create_dir_results: Arc<Mutex<VecDeque<Option<CreateDirDialogResult>>>>,
    /// The record of the `(whether the move was offered, initial check state of the move,
    /// initial check state of entering)` passed to the new-folder dialog.
    /// **Whether it was offered is recorded too** so that a test can confirm that the move
    /// checkbox is not shown when there is no selection. The initial value of entering is for
    /// verifying that the previous choice is restored from the settings.
    pub create_dir_calls: Arc<Mutex<Vec<(bool, bool, bool)>>>,
    /// The return value `(destination, whether to strip the single root)` of the
    /// extract-destination dialog (#1364). Queuing `None` is equivalent to cancel.
    pub extract_results: Arc<Mutex<VecDeque<Option<ExtractDialogResult>>>>,
    /// The record of the `(initial value, initial check state)` passed to the extract-destination
    /// dialog. **The initial check is recorded too** so that a test can confirm that the
    /// previous choice is restored from the settings.
    pub extract_calls: Arc<Mutex<Vec<(String, bool)>>>,
    /// The return value of the destination-entry dialog (`show_transfer_dest_dialog`) (#2017).
    /// Queuing `None` is equivalent to cancel.
    pub transfer_dest_results: Arc<Mutex<VecDeque<Option<TransferDestDialogResult>>>>,
    /// The record of the `(title, initial value, initial policy, initial value of the name row)`
    /// passed to the destination-entry dialog. **The initial policy is recorded too** so that a
    /// test can confirm that the value from the settings reaches the initial value of the combo.
    /// The initial value of the name row (#1473) is to see that the name field does not leak
    /// into a plain `C` / `M`, and that the source name sits in the initial value.
    pub transfer_dest_calls: Arc<Mutex<Vec<TransferDestDialogCall>>>,
    /// The record of the verify row passed to the destination-entry dialog (#1387 / #2621).
    /// `Some(Copy|Move)` shows the row for that direction; `None` shows no row.
    pub transfer_dest_verify_calls: Arc<
        Mutex<Vec<Option<crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow>>>,
    >,
    /// The check state of "Verify after copying" that the destination-entry dialog returns on
    /// confirmation (#1387). Defaults to `None`.
    pub transfer_dest_verify_answer: Arc<Mutex<Option<bool>>>,
    /// The return value of the destination-entry dialog for creating a link
    /// (`show_create_link_dialog`) (#1342). Queuing `None` is equivalent to cancel.
    pub create_link_results: Arc<Mutex<VecDeque<Option<CreateLinkDialogResult>>>>,
    /// The record of the `(title, initial value, initial mode)` passed to the destination-entry
    /// dialog for creating a link. **The initial mode is recorded too** to see that the initial
    /// value passed by the caller reaches the combo.
    pub create_link_calls: Arc<Mutex<Vec<(String, String, crate::domain::link::LinkMode)>>>,
}

impl MockDialogService {
    pub fn new() -> Self {
        Self {
            error_calls: Arc::new(Mutex::new(Vec::new())),
            confirm_results: Arc::new(Mutex::new(VecDeque::new())),
            confirm_calls: Arc::new(Mutex::new(Vec::new())),
            rename_results: Arc::new(Mutex::new(VecDeque::new())),
            rename_calls: Arc::new(Mutex::new(Vec::new())),
            delete_confirm_results: Arc::new(Mutex::new(VecDeque::new())),
            delete_confirm_names: Arc::new(Mutex::new(Vec::new())),
            delete_confirm_permanent: Arc::new(Mutex::new(None)),
            delete_confirm_summary: Arc::new(Mutex::new(None)),
            overwrite_results: Arc::new(Mutex::new(VecDeque::new())),
            overwrite_conflicts: Arc::new(Mutex::new(Vec::new())),
            overwrite_hold: Arc::new((Mutex::new(false), std::sync::Condvar::new())),
            overwrite_events: Arc::new(Mutex::new(Vec::new())),
            registered_folder_results: Arc::new(Mutex::new(VecDeque::new())),
            batch_rename_results: Arc::new(Mutex::new(VecDeque::new())),
            batch_rename_items: Arc::new(Mutex::new(Vec::new())),
            batch_rename_presets_in: Arc::new(Mutex::new(Vec::new())),
            batch_rename_presets_out: Arc::new(Mutex::new(None)),
            compare_results: Arc::new(Mutex::new(VecDeque::new())),
            compare_other_path: Arc::new(Mutex::new(None)),
            compare_during_modal: Arc::new(Mutex::new(None)),
            duplicate_options_results: Arc::new(Mutex::new(VecDeque::new())),
            duplicate_options_requests: Arc::new(Mutex::new(Vec::new())),
            sync_preview_results: Arc::new(Mutex::new(VecDeque::new())),
            sync_preview_scan: Arc::new(Mutex::new(None)),
            sync_preview_initial: Arc::new(Mutex::new(None)),
            sync_preview_paths: Arc::new(Mutex::new(None)),
            file_verify_calls: Arc::new(Mutex::new(Vec::new())),
            file_verify_signature_checked: Arc::new(Mutex::new(Vec::new())),
            duplicate_results: Arc::new(Mutex::new(VecDeque::new())),
            duplicate_scan: Arc::new(Mutex::new(None)),
            input_results: Arc::new(Mutex::new(VecDeque::new())),
            input_calls: Arc::new(Mutex::new(Vec::new())),
            duplicate_count_results: Arc::new(Mutex::new(VecDeque::new())),
            progress_rate_texts: Arc::new(Mutex::new(Vec::new())),
            progress_created_totals: Arc::new(Mutex::new(Vec::new())),
            progress_events: Arc::new(Mutex::new(Vec::new())),
            compress_results: Arc::new(Mutex::new(VecDeque::new())),
            compress_calls: Arc::new(Mutex::new(Vec::new())),
            export_list_results: Arc::new(Mutex::new(VecDeque::new())),
            export_list_calls: Arc::new(Mutex::new(Vec::new())),
            checksum_create_results: Arc::new(Mutex::new(VecDeque::new())),
            checksum_create_calls: Arc::new(Mutex::new(Vec::new())),
            bulk_create_results: Arc::new(Mutex::new(VecDeque::new())),
            bulk_create_calls: Arc::new(Mutex::new(Vec::new())),
            checksum_verify_calls: Arc::new(Mutex::new(Vec::new())),
            text_convert_results: Arc::new(Mutex::new(VecDeque::new())),
            text_convert_calls: Arc::new(Mutex::new(Vec::new())),
            similar_sort_results: Arc::new(Mutex::new(VecDeque::new())),
            similar_sort_calls: Arc::new(Mutex::new(Vec::new())),
            export_path_results: Arc::new(Mutex::new(VecDeque::new())),
            export_path_calls: Arc::new(Mutex::new(Vec::new())),
            archive_password_results: Arc::new(Mutex::new(VecDeque::new())),
            archive_password_calls: Arc::new(Mutex::new(Vec::new())),
            archive_password_on_show: Arc::new(Mutex::new(None)),
            split_results: Arc::new(Mutex::new(VecDeque::new())),
            split_calls: Arc::new(Mutex::new(Vec::new())),
            create_dir_results: Arc::new(Mutex::new(VecDeque::new())),
            create_dir_calls: Arc::new(Mutex::new(Vec::new())),
            extract_results: Arc::new(Mutex::new(VecDeque::new())),
            extract_calls: Arc::new(Mutex::new(Vec::new())),
            transfer_dest_results: Arc::new(Mutex::new(VecDeque::new())),
            transfer_dest_calls: Arc::new(Mutex::new(Vec::new())),
            transfer_dest_verify_calls: Arc::new(Mutex::new(Vec::new())),
            transfer_dest_verify_answer: Arc::new(Mutex::new(None)),
            create_link_results: Arc::new(Mutex::new(VecDeque::new())),
            create_link_calls: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn push_input_result(&self, result: Option<String>) {
        self.input_results.lock().unwrap().push_back(result);
    }

    /// Queues the return value of the destination-entry dialog (#2017) **without a name field**.
    /// `None` is equivalent to cancel.
    ///
    /// A test that wants to specify the name field too (#1473) uses
    /// [`push_transfer_dest_result_named`](Self::push_transfer_dest_result_named).
    pub fn push_transfer_dest_result(&self, result: Option<(String, Option<UnattendedPolicy>)>) {
        self.transfer_dest_results
            .lock()
            .unwrap()
            .push_back(result.map(|(path, policy)| (path, policy, None)));
    }

    /// Queues the return value of the destination-entry dialog together with the string of the
    /// name field (#1473). `None` is equivalent to cancel.
    pub fn push_transfer_dest_result_named(&self, result: Option<TransferDestDialogResult>) {
        self.transfer_dest_results.lock().unwrap().push_back(result);
    }

    /// Queues the return value of the destination-entry dialog for creating a link (#1342).
    /// `None` is equivalent to cancel.
    pub fn push_create_link_result(&self, result: Option<CreateLinkDialogResult>) {
        self.create_link_results.lock().unwrap().push_back(result);
    }

    /// Queues the return value of the new-folder dialog **with "do not open after creating"**
    /// (#1412). `None` is equivalent to cancel.
    ///
    /// A test that wants to specify entering too uses
    /// [`push_create_dir_result_entering`](Self::push_create_dir_result_entering).
    /// This is arranged so that tests that existed before #1483 keep passing written the same way
    /// as "back when the concept of entering did not exist" (the same convention as
    /// `push_compress_result`) — they are not about entering.
    pub fn push_create_dir_result(&self, result: Option<(&str, bool)>) {
        self.push_create_dir_result_entering(
            result.map(|(name, move_selection)| (name, move_selection, false)),
        );
    }

    /// Queues the return value of the new-folder dialog as
    /// `(name, whether to move the selected items, whether to open after creating)` (#1483).
    pub fn push_create_dir_result_entering(&self, result: Option<(&str, bool, bool)>) {
        self.create_dir_results
            .lock()
            .unwrap()
            .push_back(result.map(|(name, move_selection, enter_created)| {
                (name.to_string(), move_selection, enter_created)
            }));
    }

    /// Queues the return value of the compress dialog **at the standard level**. `None` is
    /// equivalent to cancel.
    ///
    /// A test that wants to specify the level too uses
    /// [`push_compress_result_with_level`](Self::push_compress_result_with_level).
    /// This is arranged so that tests that existed before #1454 keep passing written the same
    /// way as "back when the concept of a level did not exist" — they are not about the
    /// compression level.
    pub fn push_compress_result(&self, result: Option<(String, ArchiveFormat, String)>) {
        self.push_compress_result_with_level(
            result.map(|(name, format, password)| {
                (name, format, password, CompressionLevel::default())
            }),
        );
    }

    /// Queues the return value of the compress dialog, specifying the compression level too
    /// (#1454). Individual compression is treated as off — a test about that uses
    /// [`push_compress_result_separate`](Self::push_compress_result_separate).
    pub fn push_compress_result_with_level(
        &self,
        result: Option<(String, ArchiveFormat, String, CompressionLevel)>,
    ) {
        self.compress_results.lock().unwrap().push_back(
            result.map(|(name, format, password, level)| (name, format, password, level, false)),
        );
    }

    /// Queues the return value of confirming with "Create a separate archive for each selected
    /// item" checked (#1478).
    pub fn push_compress_result_separate(&self, result: Option<(String, ArchiveFormat, String)>) {
        self.compress_results
            .lock()
            .unwrap()
            .push_back(result.map(|(name, format, password)| {
                (name, format, password, CompressionLevel::default(), true)
            }));
    }

    /// Queues the return value of the extract-destination dialog (#1364). `None` is equivalent
    /// to cancel.
    pub fn push_extract_result(&self, result: Option<(&str, bool)>) {
        self.extract_results
            .lock()
            .unwrap()
            .push_back(result.map(|(dest, skip)| (dest.to_string(), skip)));
    }

    /// Queues the return value of the password entry dialog (#1397). `None` is equivalent to
    /// cancel.
    pub fn push_archive_password_result(&self, result: Option<String>) {
        self.archive_password_results
            .lock()
            .unwrap()
            .push_back(result);
    }

    /// Sets a hook to run **while the password entry dialog is open** (#1961).
    ///
    /// It runs once just before the answer is returned. It is the entry point for creating, from
    /// a test, the shape where the product's modal loop delivers unconsumed posts on the spot;
    /// normally `crate::tests::modal_pump::deliver_pending` is passed.
    pub fn set_archive_password_on_show(&self, hook: impl Fn() + Send + 'static) {
        *self.archive_password_on_show.lock().unwrap() = Some(Box::new(hook));
    }

    /// Queues the return value of the split dialog (#868): `(base name, string in the size
    /// field)`.
    pub fn push_split_result(&self, result: Option<SplitDialogResult>) {
        self.split_results.lock().unwrap().push_back(result);
    }

    pub fn push_compare_result(
        &self,
        result: Option<crate::application::folder_compare::CompareCriteria>,
    ) {
        self.compare_results.lock().unwrap().push_back(result);
    }

    /// Queues work to run while the compare dialog is open (#2283).
    pub fn run_during_compare_dialog(
        &self,
        f: impl FnOnce(&mut crate::presentation::windows::window_state::WindowState) + Send + 'static,
    ) {
        *self.compare_during_modal.lock().unwrap() = Some(Box::new(f));
    }

    /// Queues approval (`Some` = run with that plan) or cancel (`None`).
    pub fn push_sync_preview_result(
        &self,
        result: Option<crate::application::folder_sync::SyncPlan>,
    ) {
        use crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome;
        self.push_sync_preview_outcome(result.map_or(SyncPreviewOutcome::Cancel, |plan| {
            SyncPreviewOutcome::Execute(plan)
        }));
    }

    pub fn push_sync_preview_outcome(
        &self,
        outcome: crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome,
    ) {
        self.sync_preview_results.lock().unwrap().push_back(outcome);
    }

    pub fn push_duplicate_options_result(
        &self,
        result: Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions>,
    ) {
        self.duplicate_options_results
            .lock()
            .unwrap()
            .push_back(result);
    }

    pub fn push_duplicate_result(&self, result: Option<Vec<DeleteTarget>>) {
        self.duplicate_results.lock().unwrap().push_back(result);
    }

    pub fn push_batch_rename_result(
        &self,
        result: Option<crate::application::batch_rename::RenamePlan>,
    ) {
        self.batch_rename_results.lock().unwrap().push_back(result);
    }

    /// Prepares the list that the batch rename dialog returns as "the presets were saved/deleted"
    /// (#1452). If nothing is prepared, `None` (= the user did not touch them) is returned.
    pub fn set_batch_rename_presets_out(
        &self,
        presets: Vec<crate::domain::config::BatchRenamePresetConfig>,
    ) {
        *self.batch_rename_presets_out.lock().unwrap() = Some(presets);
    }

    pub fn push_registered_folder_result(&self, result: RegisteredFolderDialogResult) {
        self.registered_folder_results
            .lock()
            .unwrap()
            .push_back(result);
    }

    pub fn push_overwrite_result(
        &self,
        result: crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice,
    ) {
        self.overwrite_results.lock().unwrap().push_back(result);
    }

    /// Keeps the overwrite confirm dialogs from now on open
    /// ([`overwrite_hold`](Self::overwrite_hold)).
    pub fn hold_overwrite_dialogs(&self) {
        *self.overwrite_hold.0.lock().unwrap() = true;
    }

    /// Closes all the overwrite confirm dialogs left open (from now on they return immediately).
    pub fn release_overwrite_dialogs(&self) {
        *self.overwrite_hold.0.lock().unwrap() = false;
        self.overwrite_hold.1.notify_all();
    }

    pub fn push_confirm_result(&self, result: bool) {
        self.confirm_results.lock().unwrap().push_back(result);
    }

    pub fn push_rename_result(&self, result: Option<String>) {
        self.rename_results.lock().unwrap().push_back(result);
    }

    pub fn push_delete_confirm_result(&self, result: bool) {
        self.delete_confirm_results
            .lock()
            .unwrap()
            .push_back(result);
    }
}

impl Default for MockDialogService {
    fn default() -> Self {
        Self::new()
    }
}

impl DialogService for MockDialogService {
    fn show_error_message(&self, _parent: Option<HWND>, _title: &str, _message: &str) {
        self.error_calls
            .lock()
            .unwrap()
            .push((_title.to_string(), _message.to_string()));
    }

    fn show_confirm_dialog(&self, _parent: Option<HWND>, _title: &str, _message: &str) -> bool {
        self.confirm_calls
            .lock()
            .unwrap()
            .push((_title.to_string(), _message.to_string()));
        self.confirm_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(false)
    }
    fn show_input_dialog(
        &self,
        _parent: HWND,
        title: &str,
        initial_value: &str,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        self.input_calls
            .lock()
            .unwrap()
            .push((title.to_string(), initial_value.to_string()));
        Ok(self.input_results.lock().unwrap().pop_front().flatten())
    }

    fn show_duplicate_name_dialog(
        &self,
        _parent: HWND,
        title: &str,
        initial_name: &str,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>> {
        // As in the existing tests, whether it was opened is decided by `input_calls`.
        self.input_calls
            .lock()
            .unwrap()
            .push((title.to_string(), initial_name.to_string()));
        let count = self
            .duplicate_count_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "1".to_string());
        Ok(self
            .input_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
            .map(|name| (name, count)))
    }

    fn show_create_dir_dialog(
        &self,
        _parent: HWND,
        title: &str,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        offer_move: bool,
        move_initially_checked: bool,
        enter_initially_checked: bool,
    ) -> anyhow::Result<Option<(String, bool, bool)>> {
        // The title and the initial value are pushed into the same list as the input dialog's,
        // because the existing tests that check "was the dialog opened" (the read-only guard) go
        // by `input_calls`.
        self.input_calls
            .lock()
            .unwrap()
            .push((title.to_string(), String::new()));
        self.create_dir_calls.lock().unwrap().push((
            offer_move,
            move_initially_checked,
            enter_initially_checked,
        ));
        let result = self
            .create_dir_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten();
        // The combination where the check comes back true although the move was not offered
        // never happens in the real dialog. The entering row is always shown, so that one returns
        // the queued value as is.
        Ok(result.map(|(name, move_selection, enter_created)| {
            (name, move_selection && offer_move, enter_created)
        }))
    }

    fn show_compress_dialog(
        &self,
        _parent: HWND,
        _title: &str,
        initial_name: &str,
        initial_format: ArchiveFormat,
        initial_level: CompressionLevel,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<CompressChoice>> {
        self.compress_calls.lock().unwrap().push((
            initial_name.to_string(),
            initial_format,
            initial_level,
        ));
        Ok(self
            .compress_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
            .map(|(name, format, password, level, separate)| CompressChoice {
                name,
                format,
                level,
                password,
                separate,
            }))
    }

    fn show_extract_dialog(
        &self,
        _parent: HWND,
        _title: &str,
        initial_value: &str,
        initially_checked: bool,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, bool)>> {
        self.extract_calls
            .lock()
            .unwrap()
            .push((initial_value.to_string(), initially_checked));
        Ok(self.extract_results.lock().unwrap().pop_front().flatten())
    }

    fn show_transfer_dest_dialog(
        &self,
        _parent: HWND,
        title: &str,
        initial_value: &str,
        initial_policy: Option<UnattendedPolicy>,
        rename_from: Option<&str>,
        initial_verify: Option<
            crate::presentation::dialogs::file_operation_dialog::TransferVerifyRow,
        >,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<
        Option<crate::presentation::dialogs::file_operation_dialog::TransferDestChoice>,
    > {
        self.transfer_dest_calls.lock().unwrap().push((
            title.to_string(),
            initial_value.to_string(),
            initial_policy,
            rename_from.map(str::to_string),
        ));
        self.transfer_dest_verify_calls
            .lock()
            .unwrap()
            .push(initial_verify);
        let verify = *self.transfer_dest_verify_answer.lock().unwrap();
        Ok(self
            .transfer_dest_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
            .map(|(dest, policy, new_name)| {
                crate::presentation::dialogs::file_operation_dialog::TransferDestChoice {
                    dest,
                    policy,
                    new_name,
                    verify,
                }
            }))
    }

    fn show_create_link_dialog(
        &self,
        _parent: HWND,
        title: &str,
        initial_value: &str,
        initial_mode: crate::domain::link::LinkMode,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice>>
    {
        self.create_link_calls.lock().unwrap().push((
            title.to_string(),
            initial_value.to_string(),
            initial_mode,
        ));
        Ok(self
            .create_link_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
            .map(|(dest, mode)| {
                crate::presentation::dialogs::file_operation_dialog::CreateLinkChoice { dest, mode }
            }))
    }

    fn show_archive_password_dialog(
        &self,
        _parent: HWND,
        archive_name: &str,
        prompt: crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String> {
        self.archive_password_calls
            .lock()
            .unwrap()
            .push((archive_name.to_string(), prompt));
        // **Decide the answer first.** If another dialog opens from inside the hook, it would
        // `pop_front` first and **the order queued and the order asked would drift apart** (the
        // records are already done above, yet only the answers get swapped). If it is taken out
        // before running the hook, both orders stay as queued.
        let answer = self
            .archive_password_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten();
        // Run it **before returning the answer** (#1961). This is "while the modal is open", which
        // in the product corresponds to the stretch where the modal loop is delivering unconsumed
        // posts. Do not go in holding the lock — the hook may touch the same mock (the delivery
        // target may open another dialog).
        let hook = self.archive_password_on_show.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
            *self.archive_password_on_show.lock().unwrap() = Some(hook);
        }
        answer
    }

    fn show_exclude_pattern_dialog(
        &self,
        _parent: HWND,
        _is_move: bool,
        _initial: &str,
        _history: &[String],
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<String> {
        // The processing after it closes is checked by calling `finish_transfer_excluding`
        // directly (the dialog is opened only in the 3 stages where posts land, and tests do
        // not go through them).
        None
    }

    fn show_export_list_dialog(
        &self,
        _parent: HWND,
        request: &crate::presentation::dialogs::export_list_dialog::ExportDialogRequest,
        _initial: &crate::application::list_export::ExportOptions,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::list_export::ExportOptions> {
        self.export_list_calls.lock().unwrap().push(request.clone());
        self.export_list_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_bulk_create_dialog(
        &self,
        _parent: HWND,
        request: &crate::presentation::dialogs::bulk_create_dialog::BulkCreateRequest,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::bulk_create_dialog::BulkCreateChoice> {
        self.bulk_create_calls.lock().unwrap().push(request.clone());
        self.bulk_create_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_checksum_create_dialog(
        &self,
        _parent: HWND,
        request: &crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateRequest,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::checksum_create_dialog::ChecksumCreateChoice> {
        self.checksum_create_calls
            .lock()
            .unwrap()
            .push(request.clone());
        self.checksum_create_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_checksum_verify_dialog(
        &self,
        _parent: HWND,
        outcome: crate::application::checksum_file::ChecksumVerifyOutcome,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        self.checksum_verify_calls.lock().unwrap().push(outcome);
    }

    fn show_text_convert_dialog(
        &self,
        _parent: HWND,
        request: &crate::presentation::dialogs::text_convert_dialog::TextConvertRequest,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::text_convert_dialog::TextConvertChoice> {
        self.text_convert_calls
            .lock()
            .unwrap()
            .push(request.clone());
        self.text_convert_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_similar_sort_dialog(
        &self,
        _parent: HWND,
        request: &crate::presentation::dialogs::similar_sort_dialog::SimilarSortRequest,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::similar_sort_dialog::SimilarSortChoice> {
        self.similar_sort_calls
            .lock()
            .unwrap()
            .push(request.clone());
        self.similar_sort_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn choose_export_list_path(
        &self,
        _parent: HWND,
        format: crate::application::list_export::ExportFormat,
    ) -> Option<std::path::PathBuf> {
        self.export_path_calls.lock().unwrap().push(format);
        self.export_path_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_split_dialog(
        &self,
        _parent: HWND,
        _title: &str,
        initial_name: &str,
        initial_size: &str,
        size_choices: &[String],
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<(String, String)>> {
        self.split_calls.lock().unwrap().push((
            initial_name.to_string(),
            initial_size.to_string(),
            size_choices.to_vec(),
        ));
        Ok(self.split_results.lock().unwrap().pop_front().flatten())
    }

    fn create_progress_dialog(
        &self,
        _parent: HWND,
        total_items: usize,
        job_id: JobId,
        slot: usize,
    ) -> Box<dyn ProgressDialog> {
        self.progress_created_totals
            .lock()
            .unwrap()
            .push(total_items);
        self.progress_events
            .lock()
            .unwrap()
            .push(ProgressEvent::Created { job_id, slot });
        Box::new(MockProgressDialog {
            job_id,
            events: self.progress_events.clone(),
            rate_texts: self.progress_rate_texts.clone(),
        })
    }

    fn show_rename_dialog(
        &self,
        _parent: HWND,
        current_name: &str,
        _history: Vec<String>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _history_manager: std::sync::Arc<crate::application::history_manager::HistoryManager>,
        _registered_folder_manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
    ) -> anyhow::Result<Option<String>> {
        self.rename_calls
            .lock()
            .unwrap()
            .push(current_name.to_string());
        Ok(self.rename_results.lock().unwrap().pop_front().flatten())
    }

    fn show_batch_rename_dialog(
        &self,
        _parent: HWND,
        items: Vec<(std::path::PathBuf, String)>,
        _fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        presets: Vec<crate::domain::config::BatchRenamePresetConfig>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _metadata_resolver: Option<
            std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
        >,
    ) -> crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialogOutcome {
        *self.batch_rename_items.lock().unwrap() = items;
        *self.batch_rename_presets_in.lock().unwrap() = presets;
        crate::presentation::dialogs::batch_rename_dialog::BatchRenameDialogOutcome {
            plan: self
                .batch_rename_results
                .lock()
                .unwrap()
                .pop_front()
                .flatten(),
            presets: self.batch_rename_presets_out.lock().unwrap().take(),
        }
    }

    fn show_folder_compare_dialog(
        &self,
        _parent: HWND,
        other_path: &str,
        _initial: crate::application::folder_compare::CompareCriteria,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::application::folder_compare::CompareCriteria> {
        *self.compare_other_path.lock().unwrap() = Some(other_path.to_string());
        let during = self.compare_during_modal.lock().unwrap().take();
        if let Some(during) = during {
            let ptr = crate::tests::modal_pump::installed_state()
                .expect("work during the modal is used inside `with_modal_pump`");
            // SAFETY: the product side does not borrow `WindowState` during the modal (the 3
            // stages of #1942).
            during(unsafe { &mut *ptr });
        }
        self.compare_results.lock().unwrap().pop_front().flatten()
    }

    fn show_duplicate_options_dialog(
        &self,
        _parent: HWND,
        request: crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptionsRequest,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<crate::presentation::dialogs::duplicate_options_dialog::DuplicateOptions> {
        self.duplicate_options_requests
            .lock()
            .unwrap()
            .push(request);
        self.duplicate_options_results
            .lock()
            .unwrap()
            .pop_front()
            .flatten()
    }

    fn show_sync_preview_dialog(
        &self,
        _parent: HWND,
        request: crate::presentation::dialogs::sync_preview_dialog::SyncPreviewRequest<'_>,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> crate::presentation::dialogs::sync_preview_dialog::SyncPreviewOutcome {
        *self.sync_preview_initial.lock().unwrap() =
            Some((request.mode, request.options, request.overrides));
        *self.sync_preview_scan.lock().unwrap() = Some(request.scan);
        *self.sync_preview_paths.lock().unwrap() = Some((
            request.source_path.to_string(),
            request.target_path.to_string(),
        ));
        self.sync_preview_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default()
    }

    fn show_file_verify_dialog(
        &self,
        _parent: HWND,
        entries: Vec<crate::application::file_hash::FileHashEntry>,
        signature_checked: bool,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) {
        self.file_verify_calls.lock().unwrap().push(entries);
        self.file_verify_signature_checked
            .lock()
            .unwrap()
            .push(signature_checked);
    }

    fn show_duplicate_dialog(
        &self,
        _parent: HWND,
        scan: crate::application::duplicate_finder::DuplicateScan,
        _root_label: &str,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
    ) -> Option<Vec<DeleteTarget>> {
        *self.duplicate_scan.lock().unwrap() = Some(scan);
        self.duplicate_results.lock().unwrap().pop_front().flatten()
    }

    fn show_delete_confirm_dialog(
        &self,
        _parent: HWND,
        items: &[String],
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        permanent: bool,
        summary: Option<&str>,
    ) -> bool {
        *self.delete_confirm_names.lock().unwrap() = items.to_vec();
        *self.delete_confirm_permanent.lock().unwrap() = Some(permanent);
        *self.delete_confirm_summary.lock().unwrap() = summary.map(str::to_string);
        self.delete_confirm_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(false)
    }

    fn show_overwrite_confirm_dialog(
        &self,
        _parent: HWND,
        conflict: &crate::domain::job_ui::ConflictInfo,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _show_all_buttons: bool,
    ) -> crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice {
        self.overwrite_conflicts
            .lock()
            .unwrap()
            .push(conflict.clone());
        self.overwrite_events.lock().unwrap().push("enter");
        {
            let (held, opened) = &*self.overwrite_hold;
            let mut guard = held.lock().unwrap();
            while *guard {
                guard = opened.wait(guard).unwrap();
            }
        }
        self.overwrite_events.lock().unwrap().push("exit");
        self.overwrite_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(
                crate::presentation::dialogs::overwrite_confirm_dialog::OverwriteChoice::Overwrite,
            )
    }

    fn show_registered_folder_dialog(
        &self,
        _parent: HWND,
        _manager: std::sync::Arc<
            crate::application::registered_folder_manager::RegisteredFolderManager,
        >,
        _h_font: windows::Win32::Graphics::Gdi::HFONT,
        _action_label: Option<String>,
    ) -> RegisteredFolderDialogResult {
        self.registered_folder_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or((None, false))
    }
}

/// A `ListDirectoryNotifier` that sends the paths of the submitted listing requests into a
/// channel (#977).
///
/// `ListDirCompletion` arrives exactly once whether the listing succeeds, fails or is canceled,
/// so even for a drive that has no real entity in `MockFileSystem`, "where it tried to
/// navigate" can be observed. It is the only observation point that directly shows "did it
/// transition", so tests that verify the wiring of navigation use it wherever they live (moved
/// to the shared mock in #1483 because a second user appeared).
pub struct CapturingListNotifier {
    tx: Mutex<std::sync::mpsc::Sender<crate::domain::virtual_path::VirtualPath>>,
}

impl CapturingListNotifier {
    pub fn new(tx: std::sync::mpsc::Sender<crate::domain::virtual_path::VirtualPath>) -> Self {
        Self { tx: Mutex::new(tx) }
    }
}

impl crate::application::job_manager::ListDirectoryNotifier for CapturingListNotifier {
    fn notify_list_complete(&self, completion: crate::application::job_manager::ListDirCompletion) {
        let _ = self.tx.lock().unwrap().send(completion.path);
    }
}

/// [`CapturingListNotifier`] with the pane number attached (#1393). For a command in which two
/// panes move at the same time, it observes "which pane went to which path".
pub struct PaneCapturingListNotifier {
    tx: Mutex<std::sync::mpsc::Sender<(usize, crate::domain::virtual_path::VirtualPath)>>,
}

impl PaneCapturingListNotifier {
    pub fn new(
        tx: std::sync::mpsc::Sender<(usize, crate::domain::virtual_path::VirtualPath)>,
    ) -> Self {
        Self { tx: Mutex::new(tx) }
    }
}

impl crate::application::job_manager::ListDirectoryNotifier for PaneCapturingListNotifier {
    fn notify_list_complete(&self, completion: crate::application::job_manager::ListDirCompletion) {
        let _ = self
            .tx
            .lock()
            .unwrap()
            .send((completion.pane_index, completion.path));
    }
}
