//! The command body of rotating the image file itself (#2016).
//!
//! The flow:
//!
//! 1. [`start`](ImageRotateController::start) — checks the target (the selected image files) and
//!    the location as of the moment of the press, and throws a job that rotates only losslessly
//!    ([`RotateMode::LosslessOnly`]). In the history, an [`OperationRecord::RotateImages`] for only
//!    "what could actually be rotated" is added as a `ForwardBulkChange` (Undo rotates in the
//!    opposite direction; the inverse of a lossless rotation is lossless, so it returns to the
//!    original pixels).
//! 2. [`on_rotate_complete`](ImageRotateController::on_rotate_complete) — shows the count in a
//!    toast, and if JPEGs that could not be rotated losslessly remain, posts
//!    [`ModalDialogKind::ImageReencodeConfirm`] (the caller holds `&mut WindowState` and the modal
//!    loop would overlap that borrow, so it is not opened here; #1942).
//! 3. [`confirm_reencode`](ImageRotateController::confirm_reencode) (the delivery target) — shows
//!    the count to confirm, and once approved rotates only those with
//!    [`RotateMode::AllowReencode`]. Image quality does not return for these, so no inverse
//!    operation is given, and on completion `is_recordable_mutation` adds them as "record only".
//!
//! The rotation itself (WIC, the lossless judgment, the write-back) belongs to
//! `infrastructure::image_rotate` and `application::image_rotate`. This side is responsible only
//! for "what to take as the target", "which locations to accept" and "how to interpose the
//! confirmation".

use super::undo_controller::{JobHistoryContext, OperationRecord};
use super::{FileOperationController, FileVerifyController, OpLabel, WindowState, popup_host};
use crate::application::image_rotate::{
    ImageRotator, QuarterTurn, RotateMode, is_rotatable_image_name, is_unrotatable_link,
};
use crate::application::job_manager::{JobId, RotateImagesOutcome, RotateTarget};
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::infrastructure::image_rotate::WicImageRotator;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::op_label::summarize_targets;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// The receiver for the result of the running rotation job. Looked up on the completion
/// notification (`op_type = ROTATE_IMAGES`).
pub struct PendingRotateImages {
    pub outcome: Arc<Mutex<RotateImagesOutcome>>,
    /// The FS at the moment of the press. The second job from the re-encode confirmation is also
    /// rotated with this.
    pub fs: Arc<dyn FileSystem>,
    pub turn: QuarterTurn,
    /// Whether this is the second job that asked for re-encoding. No confirmation is shown on the
    /// completion of the second job.
    pub reencode: bool,
    /// The number of files in the selection that were excluded because they are not images (their
    /// extension is out of scope). The count is reported on completion — excluding silently would
    /// make users think "everything was rotated".
    pub skipped: usize,
}

/// The FS of the rotation targets, the items, and the number excluded for not being images
/// ([`ImageRotateController::targets`]).
pub(crate) type RotateTargets = (Arc<dyn FileSystem>, Vec<RotateTarget>, usize);

pub struct ImageRotateController;

impl ImageRotateController {
    /// The body of `IDM_FILE_ROTATE_IMAGE_LEFT` / `_RIGHT`.
    ///
    /// **If the location cannot be written to, refuse before throwing.** Only local real folders
    /// (SMB included) are targets. WIC and `ReplaceFileW` require a real file path, and for the
    /// cloud, inside an archive, search results and the like the write-back destination is not
    /// settled. The menu's graying out stops at `needs_target`, and the `[keybindings]` keys do
    /// not pass through it (the same relationship as character-encoding conversion).
    pub fn start(state: &mut WindowState, pane_index: usize, turn: QuarterTurn) {
        match Self::targets(state, pane_index) {
            Ok((fs, items, skipped)) => {
                Self::submit(state, fs, items, turn, RotateMode::LosslessOnly, skipped);
                LayoutController::restore_focus(state);
            }
            Err(message) => Self::toast_warn(state, message),
        }
    }

    /// The rotation targets and the FS, and the number excluded for not being images. When
    /// refusing, the wording of the reason.
    pub(crate) fn targets(state: &WindowState, pane_index: usize) -> Result<RotateTargets, String> {
        let Some((fs, files)) = FileVerifyController::collect_targets(state, pane_index) else {
            return Err(crate::fl!("toast-image-rotate-no-images"));
        };
        let current = state.ui.pane_manager.panes[pane_index].get_current_path();
        // It must be a real local path (an absolute path). `is_physical` is true even for the root
        // of a pseudo-Physical (`onedrive-root://`, etc.), so look at it in the same form as
        // character-encoding conversion.
        let local = current.as_physical_path().is_some_and(|p| p.is_absolute());
        if !local || current.is_synthetic_view() || fs.as_shell_actionable().is_none() {
            return Err(crate::fl!("toast-image-rotate-unsupported"));
        }
        let (images, others): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|f| is_rotatable_image_name(&f.name));
        if images.is_empty() {
            return Err(crate::fl!("toast-image-rotate-no-images"));
        }
        // A file link is refused. `ReplaceFileW` replaces the link itself with a real file, and
        // the link target is not rotated (the link disappears). Excluding it silently would make
        // users think "everything was rotated", so the whole is refused with the name (the same
        // judgment as character-encoding conversion).
        if let Some(link) = state.ui.pane_manager.panes[pane_index]
            .get_selected_file_items()
            .into_iter()
            .find(|item| {
                !item.is_dir() && is_rotatable_image_name(&item.name) && is_unrotatable_link(item)
            })
        {
            return Err(crate::fl!("toast-image-rotate-link", name = link.name));
        }
        let items = images
            .into_iter()
            .map(|f| RotateTarget {
                path: f.path,
                name: f.name,
            })
            .collect();
        Ok((fs, items, others.len()))
    }

    /// Throws the rotation job and notes the receiver looked up on completion. In the lossless-only
    /// case (a forward operation), the history context is registered with `ForwardBulkChange` so
    /// that only what could actually be rotated can be undone.
    pub(crate) fn submit(
        state: &mut WindowState,
        fs: Arc<dyn FileSystem>,
        items: Vec<RotateTarget>,
        turn: QuarterTurn,
        mode: RotateMode,
        skipped: usize,
    ) -> Option<JobId> {
        if items.is_empty() {
            return None;
        }
        let outcome = Arc::new(Mutex::new(RotateImagesOutcome::default()));
        let outcome_for_job = outcome.clone();
        let names: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-rotate-images"))
                .with_target(summarize_targets(&names, None)),
        );
        // Re-encoding does not bring the image quality back, so no inverse operation is given (no
        // context is registered, and on completion `is_recordable_mutation` adds only a record).
        let history = (mode == RotateMode::LosslessOnly).then(|| {
            JobHistoryContext::ForwardBulkChange(OperationRecord::RotateImages {
                fs: fs.clone(),
                items: items.iter().map(|i| i.path.clone()).collect(),
                turn,
            })
        });
        let rotator: Arc<dyn ImageRotator> = Arc::new(WicImageRotator);
        let job_id = FileOperationController::with_job_manager_history(state, history, |jm| {
            jm.request_rotate_images(items, turn, mode, rotator, outcome_for_job)
        });
        if let Some(id) = job_id {
            state.ui.pending_rotate_images.insert(
                id,
                PendingRotateImages {
                    outcome,
                    fs,
                    turn,
                    reencode: mode == RotateMode::AllowReencode,
                    skipped,
                },
            );
        }
        job_id
    }

    /// On completion of the rotation job, reports the count, and if there are JPEGs that could not
    /// be rotated losslessly, posts the re-encode confirmation. The failure itself is shown by the
    /// error notification (the generic route). The caller calls it after closing the progress
    /// dialog.
    pub fn on_rotate_complete(
        state: &mut WindowState,
        window: HWND,
        pending: PendingRotateImages,
        result: &Result<(), AppError>,
    ) {
        let outcome = pending
            .outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(toast) = &mut state.ui.toast_manager {
            for (warning, message) in
                completion_toasts(&outcome, pending.skipped, pending.reencode, result.is_ok())
            {
                toast.show(if warning {
                    ToastOptions::warning(message)
                } else {
                    ToastOptions::info(message)
                });
            }
        }
        // Do not ask right after the user stopped it themselves (it would make them confirm again
        // the operation they stopped).
        if !pending.reencode
            && !outcome.needs_reencode.is_empty()
            && !matches!(result, Err(AppError::OperationCancelled))
        {
            post_app_message(
                window,
                AppMessage::ShowModalDialog(ModalDialogKind::ImageReencodeConfirm {
                    fs: pending.fs,
                    items: outcome.needs_reencode,
                    turn: pending.turn,
                }),
            );
        }
    }

    /// Confirms whether to re-encode and rotate the JPEGs that could not be rotated losslessly, and
    /// throws the job once approved (the delivery target of
    /// [`ModalDialogKind::ImageReencodeConfirm`]).
    ///
    /// The borrow has 3 sections (the same shape as `popup_host`). The targets are what the first
    /// job settled.
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be the main window.
    pub unsafe fn confirm_reencode(
        window: HWND,
        fs: Arc<dyn FileSystem>,
        items: Vec<RotateTarget>,
        turn: QuarterTurn,
    ) {
        // --- 1. Before opening ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. During the modal: zero borrows ---
        let title = crate::fl!("confirm-image-reencode-title");
        let message = crate::fl!("confirm-image-reencode-message", count = items.len());
        let confirmed = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if confirmed {
            Self::submit(state, fs, items, turn, RotateMode::AllowReencode, 0);
        }
        LayoutController::restore_focus(state);
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }
}

/// The toasts shown on completion of the rotation (`(is it a warning, wording)` in the order to
/// show).
///
/// - The rotated count is shown only on success (a failure is shown by the error notification
///   with the item name). The second job of re-encoding is shown with wording that makes that
///   clear.
/// - The count not rotated because of an out-of-scope format (those whose contents were out of
///   scope + those excluded by extension) is shown **regardless of success or failure**.
/// - The count that could not be rotated losslessly is not shown here — the confirmation dialog
///   that follows shows the count.
pub(crate) fn completion_toasts(
    outcome: &RotateImagesOutcome,
    skipped: usize,
    reencode: bool,
    succeeded: bool,
) -> Vec<(bool, String)> {
    let mut toasts = Vec::new();
    if succeeded && !outcome.rotated.is_empty() {
        let count = outcome.rotated.len();
        toasts.push((
            false,
            if reencode {
                crate::fl!("toast-image-rotated-reencoded", count = count)
            } else {
                crate::fl!("toast-image-rotated", count = count)
            },
        ));
    }
    let unsupported = outcome.unsupported.len() + skipped;
    if unsupported > 0 {
        toasts.push((
            true,
            crate::fl!("toast-image-rotate-skipped-format", count = unsupported),
        ));
    }
    toasts
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn outcome(rotated: usize, unsupported: usize, needs: usize) -> RotateImagesOutcome {
        RotateImagesOutcome {
            rotated: (0..rotated)
                .map(|i| PathBuf::from(format!("{i}.jpg")))
                .collect(),
            unsupported: (0..unsupported).map(|i| format!("{i}.jpg")).collect(),
            needs_reencode: (0..needs)
                .map(|i| RotateTarget {
                    path: PathBuf::from(format!("n{i}.jpg")),
                    name: format!("n{i}.jpg"),
                })
                .collect(),
            ..Default::default()
        }
    }

    /// Fails when: the count excluded by extension is forgotten in the sum / the excluded count is
    /// not shown when it ended in failure.
    #[test]
    fn skipped_and_unsupported_are_reported_together_even_on_failure() {
        crate::tests::i18n::init_i18n();
        let toasts = completion_toasts(&outcome(0, 1, 0), 2, false, false);
        assert_eq!(
            toasts,
            vec![(
                true,
                crate::fl!("toast-image-rotate-skipped-format", count = 3)
            )]
        );
    }

    /// Fails when: the second job of re-encoding is shown with the same wording as lossless / the
    /// count is shown on failure.
    #[test]
    fn rotated_count_is_shown_on_success_with_the_reencode_wording() {
        crate::tests::i18n::init_i18n();
        assert_eq!(
            completion_toasts(&outcome(2, 0, 1), 0, false, true),
            vec![(false, crate::fl!("toast-image-rotated", count = 2))]
        );
        assert_eq!(
            completion_toasts(&outcome(1, 0, 0), 0, true, true),
            vec![(
                false,
                crate::fl!("toast-image-rotated-reencoded", count = 1)
            )]
        );
        assert!(completion_toasts(&outcome(2, 0, 0), 0, false, false).is_empty());
        assert!(
            completion_toasts(&outcome(0, 0, 3), 0, false, true).is_empty(),
            "the confirmation dialog shows the count that could not be rotated losslessly"
        );
    }
}
