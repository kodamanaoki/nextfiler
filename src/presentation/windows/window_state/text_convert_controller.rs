//! The command body of batch conversion of text character encoding and line endings (#1369).
//!
//! The flow (the same "scan → dialog → main job" as conditional deletion #2240):
//!
//! 1. [`start`](TextConvertController::start) — checks the target (the selected files) and the
//!    location as of the moment of the press, and throws the analysis job (`AnalyzeTextJob`).
//! 2. [`on_analyze_complete`](TextConvertController::on_analyze_complete) — once the analysis is
//!    done, posts [`ModalDialogKind::TextConvert`] (the caller holds `&mut WindowState` and the
//!    modal loop would overlap that borrow, so it is not opened here; #1942).
//! 3. [`open`](TextConvertController::open) (the delivery target) — dialog → submitting the
//!    conversion job.
//! 4. [`on_convert_complete`](TextConvertController::on_convert_complete) — shows the count in a
//!    toast.
//!
//! The analysis and the conversion belong to the job (`text_convert_jobs`) and the pure functions
//! (`text_convert`). This side is responsible only for "what to take as the target", "which
//! locations to accept" and "how to interpose the dialog".

use super::{FileOperationController, FileVerifyController, OpLabel, WindowState, popup_host};
use crate::application::file_hash::HashTarget;
use crate::application::job_manager::{AnalyzedText, ConvertItem, ConvertTextOutcome, JobId};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::text_convert_dialog::{
    TextConvertChoice, TextConvertRequest, TextConvertRow,
};
use crate::presentation::error_notification::ErrorPresenter;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::op_label::summarize_targets;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// The receiver for the result of the running analysis job. Looked up on the completion
/// notification (`op_type = ANALYZE_TEXT`) and taken to the dialog. The FS is handed over as it is
/// to the conversion job (it writes with the FS at the moment of the press).
pub struct PendingAnalyzeText {
    pub outcome: Arc<Mutex<Vec<AnalyzedText>>>,
    pub fs: Arc<dyn FileSystem>,
}

/// The receiver for the result of the running conversion job. Looked up on the completion
/// notification (`op_type = CONVERT_TEXT`).
pub struct PendingConvertText {
    pub outcome: Arc<Mutex<ConvertTextOutcome>>,
}

pub struct TextConvertController;

impl TextConvertController {
    /// The body of `IDM_TOOLS_CONVERT_TEXT`.
    ///
    /// **If the location cannot be written to, refuse before starting the analysis.** Limited to
    /// real folders (local, SMB) on an FS that can create `.bak` exclusively. The cloud is
    /// ID-based and has no guarantee of "replacing the contents of the same item", and inside an
    /// archive, in search results and the like the write-back destination is not settled. The
    /// menu's graying out stops at `needs_target`, and the `[keybindings]` keys do not pass through
    /// it (the same relationship as creating a checksum).
    pub fn start(state: &mut WindowState, pane_index: usize) {
        match Self::analyze_targets(state, pane_index) {
            Ok((fs, items)) => {
                Self::submit_analyze(state, fs, items);
            }
            Err(message) => Self::toast_warn(state, message),
        }
    }

    /// The targets to analyze and the FS. When refusing, the wording of the reason.
    pub(crate) fn analyze_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> Result<(Arc<dyn FileSystem>, Vec<HashTarget>), String> {
        let Some((fs, items)) = FileVerifyController::collect_targets(state, pane_index) else {
            return Err(crate::fl!("toast-text-convert-no-files"));
        };
        if items.is_empty() {
            return Err(crate::fl!("toast-text-convert-no-files"));
        }
        // A file link is refused. The overwrite writer rewrites the link target's contents, and the
        // `.bak` is created in the link's own folder — the restore destination disagrees with the
        // link target. Excluding it silently would make users think "everything was converted", so
        // the whole is refused with the name (the same judgment as creating a checksum).
        if let Some(link) = state.ui.pane_manager.panes[pane_index]
            .get_selected_file_items()
            .into_iter()
            .find(|item| {
                !item.is_dir()
                    && (item.file_type == crate::domain::file_system::FileType::Symlink
                        || item.is_opaque_reparse_point())
            })
        {
            return Err(crate::fl!("toast-checksum-create-link", name = link.name));
        }
        let current = state.ui.pane_manager.panes[pane_index].get_current_path();
        let exclusive = fs
            .as_writable()
            .is_some_and(|w| w.supports_exclusive_create());
        // It must be a real local path (an absolute path). `is_physical` is true even for the root
        // of a pseudo-Physical (`onedrive-root://`, etc.), so look at it in the same form as
        // signature verification (`supports_signature_check`).
        let local = current.as_physical_path().is_some_and(|p| p.is_absolute());
        if !exclusive || !local || current.is_synthetic_view() {
            return Err(crate::fl!("toast-text-convert-unsupported"));
        }
        Ok((fs, items))
    }

    /// Throws the analysis job and notes the receiver looked up on completion.
    pub(crate) fn submit_analyze(
        state: &mut WindowState,
        fs: Arc<dyn FileSystem>,
        items: Vec<HashTarget>,
    ) -> Option<JobId> {
        let outcome = Arc::new(Mutex::new(Vec::new()));
        let outcome_for_job = outcome.clone();
        let names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-analyze-text"))
                .with_target(summarize_targets(&names, None)),
        );
        let fs_for_job = fs.clone();
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_analyze_text(
                items,
                fs_for_job,
                crate::infrastructure::preview_resolver::ansi_default(),
                outcome_for_job,
            )
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_analyze_text
                .insert(id, PendingAnalyzeText { outcome, fs });
        }
        job_id
    }

    /// Receives the completion of the analysis job and posts the dialog. The caller calls it after
    /// closing the progress dialog.
    pub fn on_analyze_complete(window: HWND, pending: PendingAnalyzeText) {
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::TextConvert {
                pending: Box::new(pending),
            }),
        );
    }

    /// Builds the rows passed to the dialog from the analysis result. The reason for a row that
    /// could not be read is resolved here into the current locale (the dialog is modal, and the
    /// language does not change while it is open).
    pub(crate) fn request_of(analyzed: &[AnalyzedText]) -> TextConvertRequest {
        TextConvertRequest {
            rows: analyzed
                .iter()
                .map(|a| TextConvertRow {
                    name: a.target.name.clone(),
                    detection: a.detection.clone(),
                    sample: a.sample.clone(),
                    unreadable_reason: a.error.as_ref().map(ErrorPresenter::localize_detail),
                })
                .collect(),
        }
    }

    /// Shows the dialog and, once confirmed, submits the conversion job (the delivery target of
    /// [`ModalDialogKind::TextConvert`]).
    ///
    /// The borrow has 3 sections (the same shape as `popup_host`):
    /// 1. **Before opening** — take the font and the services **by value**.
    /// 2. **During the modal** — zero borrows.
    /// 3. **After closing** — re-take and submit.
    ///
    /// # Safety
    ///
    /// `window` is the main window; call it from the UI thread.
    pub unsafe fn open(window: HWND, pending: PendingAnalyzeText) {
        let analyzed =
            std::mem::take(&mut *pending.outcome.lock().unwrap_or_else(|e| e.into_inner()));
        if analyzed.is_empty() {
            return;
        }
        let request = Self::request_of(&analyzed);

        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. During the modal: zero borrows of `WindowState` ---
        let choice = dialog_service.show_text_convert_dialog(window, &request, h_font);

        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(choice) = choice {
            Self::submit_convert(state, &analyzed, pending.fs, choice);
        }
        LayoutController::restore_focus(state);
    }

    /// Submits the conversion job and notes the receiver looked up on completion.
    ///
    /// No history context is registered — it has no inverse operation (what restores is the
    /// `.bak`), and on completion `is_recordable_mutation` adds it as a "record only" entry (the
    /// same as creating a checksum).
    pub(crate) fn submit_convert(
        state: &mut WindowState,
        analyzed: &[AnalyzedText],
        fs: Arc<dyn FileSystem>,
        choice: TextConvertChoice,
    ) -> Option<JobId> {
        let items: Vec<ConvertItem> = choice
            .sources
            .iter()
            .filter_map(|&(index, source)| {
                analyzed.get(index).map(|a| ConvertItem {
                    target: a.target.clone(),
                    source,
                })
            })
            .collect();
        if items.is_empty() {
            return None;
        }
        let outcome = Arc::new(Mutex::new(ConvertTextOutcome::default()));
        let outcome_for_job = outcome.clone();
        let names: Vec<String> = items.iter().map(|i| i.target.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-convert-text"))
                .with_target(summarize_targets(&names, None)),
        );
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_convert_text(
                items,
                fs,
                choice.target,
                choice.eol,
                choice.keep_backup,
                outcome_for_job,
            )
        });
        if let Some(id) = job_id {
            state
                .ui
                .pending_convert_text
                .insert(id, PendingConvertText { outcome });
        }
        job_id
    }

    /// Reports the count on completion of the conversion job. The failure itself is shown by the
    /// error notification (the generic route).
    ///
    /// When it failed midway through writing and left a `.bak`, that name is reported regardless of
    /// success or failure — the original may be broken, and that `.bak` is the only means of
    /// restoring.
    pub fn on_convert_complete(
        state: &mut WindowState,
        pending: PendingConvertText,
        result: &Result<(), AppError>,
    ) {
        let outcome = pending
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(toast) = &mut state.ui.toast_manager else {
            return;
        };
        for (warning, message) in completion_toasts(&outcome, result.is_ok()) {
            toast.show(if warning {
                ToastOptions::warning(message)
            } else {
                ToastOptions::info(message)
            });
        }
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
    }
}

/// The toasts shown on completion of the conversion (`(is it a warning, wording)` in the order to
/// show).
///
/// - For a `.bak` left by a failure midway through writing, the first name and the remaining count
///   are shown **regardless of success or failure** (a user who had turned off `keep_backup` does
///   not even know that a `.bak` exists).
/// - The count is shown only on success. A failure is shown by the error notification (the
///   generic route) with the item name.
pub(crate) fn completion_toasts(
    outcome: &ConvertTextOutcome,
    succeeded: bool,
) -> Vec<(bool, String)> {
    let mut toasts = Vec::new();
    if let Some(first) = outcome.preserved_backups.first() {
        let others: usize = outcome.preserved_backups.len() - 1;
        toasts.push((
            true,
            crate::fl!(
                "toast-text-convert-backup-kept",
                name = first.as_str(),
                others = others
            ),
        ));
    }
    if succeeded {
        toasts.push((
            false,
            if outcome.converted.is_empty() {
                crate::fl!("toast-text-convert-nothing")
            } else {
                crate::fl!("toast-text-converted", count = outcome.converted.len())
            },
        ));
    }
    toasts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(converted: &[&str], preserved: &[&str]) -> ConvertTextOutcome {
        ConvertTextOutcome {
            converted: converted.iter().map(|s| s.to_string()).collect(),
            preserved_backups: preserved.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    /// Fails when: a `.bak` left by a failure midway through writing is not reported when the job
    /// ended in failure (a regression that moves it behind the count toast = inside the
    /// `succeeded` condition) / the count of the second and later ones is dropped.
    #[test]
    fn preserved_backups_are_reported_even_on_failure_with_their_count() {
        crate::tests::i18n::init_i18n();
        let toasts = completion_toasts(&outcome(&[], &["a.txt.bak", "b.txt.bak"]), false);
        assert_eq!(
            toasts.len(),
            1,
            "the count toast is not shown on failure: {toasts:?}"
        );
        assert!(toasts[0].0, "shown as a warning");
        assert_eq!(
            toasts[0].1,
            crate::fl!(
                "toast-text-convert-backup-kept",
                name = "a.txt.bak",
                others = 1
            )
        );
        assert!(toasts[0].1.contains("a.txt.bak"));
        assert!(
            toasts[0].1.contains('1'),
            "the remaining count is shown: {}",
            toasts[0].1
        );
    }

    #[test]
    fn success_reports_the_converted_count_or_nothing_to_do() {
        crate::tests::i18n::init_i18n();
        assert_eq!(
            completion_toasts(&outcome(&["a.txt", "b.txt"], &[]), true),
            vec![(false, crate::fl!("toast-text-converted", count = 2))]
        );
        assert_eq!(
            completion_toasts(&outcome(&[], &[]), true),
            vec![(false, crate::fl!("toast-text-convert-nothing"))]
        );
        assert!(completion_toasts(&outcome(&["a.txt"], &[]), false).is_empty());
    }
}
