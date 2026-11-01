//! The main-window side of the subfolder completion (#2317) of the move-to / destination dialogs.
//!
//! The completion state (keystrokes, candidates, keys) is held by the dialog in a
//! [`PathCompletionSession`](crate::presentation::components::path_completion_session::PathCompletionSession).
//! What this side is responsible for is only the two things the dialog cannot hold — **resolving
//! the FS and submitting the listing** (the active pane's `Navigator` and the `JobManager` are in
//! the main window's state) and **receiving the completion of the listing** (the completion of a
//! `TreeExpansionJob` reaches the main window as `AppMessage::TreeExpandComplete`).
//!
//! - A request arrives as [`AppMessage::DialogPathCompletion`]. The side that opens the dialog is
//!   in the zero-borrow section (#1940), so `&mut WindowState` may be built here.
//! - Submission is the same [`request_completion_listing`] as the address bar's completion
//!   (#1377), with only the destination set to [`ExpansionTarget::DialogPathCompletion`].
//! - On completion, [`on_ready`](DialogPathCompletionController::on_ready) checks against the note
//!   and returns the forwarding destination and the payload **by value**. The forwarding
//!   ([`forward`](DialogPathCompletionController::forward)) is done by the caller after closing
//!   the borrow.
//!
//! [`AppMessage::DialogPathCompletion`]: crate::presentation::windows::main_window::app_message::AppMessage::DialogPathCompletion
//! [`request_completion_listing`]: super::omnibar_path_completion::request_completion_listing

use super::WindowState;
use super::omnibar_path_completion::request_completion_listing;
use super::ui_components::DialogPathCompletionSlot;
use crate::application::job_manager::{ExpansionTarget, JobId};
use crate::domain::FileItem;
use crate::domain::error::AppError;
use crate::presentation::components::path_completion::folder_names;
use crate::presentation::windows::main_window::app_message::{
    DialogPathCompletionRequest, DialogPathListing, WM_NF_PATH_COMPLETION_LISTING,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SendMessageW};

pub struct DialogPathCompletionController;

impl DialogPathCompletionController {
    /// A request from the dialog ([`DialogPathCompletionRequest`]).
    pub fn on_request(state: &mut WindowState, request: DialogPathCompletionRequest) {
        match request {
            DialogPathCompletionRequest::Start {
                dialog,
                parent_text,
                location_aliases,
            } => {
                Self::cancel_slot(state);
                // A parent that cannot be resolved (a cloud that is not logged in, a connection
                // target that is not connected) is silently not completed. The dialog side keeps
                // that parent as being fetched and does not request again on keystrokes for the
                // same parent.
                let Some(job_id) = request_completion_listing(
                    state,
                    &parent_text,
                    ExpansionTarget::DialogPathCompletion,
                    location_aliases,
                ) else {
                    return;
                };
                state.ui.ui_components.dialog_path_completion = Some(DialogPathCompletionSlot {
                    dialog,
                    parent_text,
                    job_id,
                });
            }
            DialogPathCompletionRequest::Cancel { dialog } => {
                if state
                    .ui
                    .ui_components
                    .dialog_path_completion
                    .as_ref()
                    .is_some_and(|slot| slot.dialog == dialog)
                {
                    Self::cancel_slot(state);
                }
            }
        }
    }

    /// The completion of a listing (addressed to [`ExpansionTarget::DialogPathCompletion`]). If it
    /// is the noted request, it empties the note and returns the forwarding destination and the
    /// payload. `None` for the completion of an old request (canceled, or moved on to the next
    /// parent).
    pub fn on_ready(
        state: &mut WindowState,
        job_id: JobId,
        result: Result<Vec<FileItem>, AppError>,
    ) -> Option<(HWND, DialogPathListing)> {
        let slot = &mut state.ui.ui_components.dialog_path_completion;
        if !slot.as_ref().is_some_and(|slot| slot.job_id == job_id) {
            return None;
        }
        let slot = slot.take()?;
        Some((
            slot.dialog,
            DialogPathListing {
                parent_text: slot.parent_text,
                names: folder_names(result),
            },
        ))
    }

    /// Sends the listing result to the dialog (synchronous). **Call it without holding a borrow of
    /// `WindowState`** — the receiving dialog does not touch the main window's state, but the
    /// convention is to send outside the borrow so that nothing overlaps even if the dialog sends
    /// the next request back during the send.
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `listing` stays alive until the send returns (self-evident, as
    /// the send is synchronous).
    pub unsafe fn forward(dialog: HWND, listing: &DialogPathListing) {
        // The dialog cancels the listing being fetched when it closes, so a completion that
        // arrives after closing does not match the note and never gets here. Check anyway, so that
        // a miss does not send a `WM_APP` band of a different meaning to a destroyed window (whose
        // value was reused).
        if !unsafe { IsWindow(Some(dialog)) }.as_bool() {
            return;
        }
        unsafe {
            let _ = SendMessageW(
                dialog,
                WM_NF_PATH_COMPLETION_LISTING,
                Some(WPARAM(0)),
                Some(LPARAM(listing as *const DialogPathListing as isize)),
            );
        }
    }

    fn cancel_slot(state: &mut WindowState) {
        if let Some(slot) = state.ui.ui_components.dialog_path_completion.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(slot.job_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileType;
    use crate::presentation::windows::window_state::pane_test_support::create_test_state;
    use std::path::PathBuf;

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn test_state() -> WindowState {
        let mut state = create_test_state();
        // The submission target of listing jobs. The completion notification goes to the default
        // no-op, so the test imitates the arrival by calling `on_ready` itself.
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        state
    }

    fn hwnd(n: usize) -> HWND {
        HWND(n as *mut std::ffi::c_void)
    }

    fn start(state: &mut WindowState, dialog: HWND, parent: &str) {
        DialogPathCompletionController::on_request(
            state,
            DialogPathCompletionRequest::Start {
                dialog,
                parent_text: parent.to_string(),
                location_aliases: false,
            },
        );
    }

    fn slot_job(state: &WindowState) -> Option<JobId> {
        state
            .ui
            .ui_components
            .dialog_path_completion
            .as_ref()
            .map(|slot| slot.job_id)
    }

    /// A request throws a listing and notes it, and the completion is returned as that note's
    /// dialog and parent spelling (only once).
    #[test]
    fn a_request_is_listed_and_forwarded_to_its_dialog_once() {
        let mut state = test_state();
        start(&mut state, hwnd(7), r"C:\");
        let job = slot_job(&state).expect("C:\\ should be listed");

        let (dialog, listing) = DialogPathCompletionController::on_ready(
            &mut state,
            job,
            Ok(vec![dir(".."), dir("Windows")]),
        )
        .expect("the completion of the noted request");
        assert_eq!(dialog, hwnd(7));
        assert_eq!(listing.parent_text, r"C:\");
        assert_eq!(listing.names, vec!["Windows".to_string()]);
        assert!(slot_job(&state).is_none(), "the note is used up");
        assert!(
            DialogPathCompletionController::on_ready(&mut state, job, Ok(vec![])).is_none(),
            "the same completion is not forwarded twice"
        );
    }

    /// The next request replaces the previous listing, and the previous completion is not
    /// forwarded.
    #[test]
    fn a_new_request_supersedes_the_previous_one() {
        let mut state = test_state();
        start(&mut state, hwnd(7), r"C:\");
        let old = slot_job(&state).unwrap();
        start(&mut state, hwnd(7), r"C:\Windows\");
        let new = slot_job(&state).unwrap();
        assert_ne!(old, new);

        assert!(
            DialogPathCompletionController::on_ready(&mut state, old, Ok(vec![dir("x")])).is_none()
        );
        assert_eq!(slot_job(&state), Some(new), "the new request is alive");
    }

    /// A cancellation affects only the note of the same dialog.
    #[test]
    fn cancel_only_touches_its_own_dialog() {
        let mut state = test_state();
        start(&mut state, hwnd(7), r"C:\");
        DialogPathCompletionController::on_request(
            &mut state,
            DialogPathCompletionRequest::Cancel { dialog: hwnd(8) },
        );
        assert!(
            slot_job(&state).is_some(),
            "a cancellation from another dialog is ignored"
        );

        DialogPathCompletionController::on_request(
            &mut state,
            DialogPathCompletionRequest::Cancel { dialog: hwnd(7) },
        );
        assert!(slot_job(&state).is_none());
    }

    /// A parent that is not completed throws no listing and makes no note (the previous note is
    /// canceled).
    #[test]
    fn uncompletable_parents_are_not_listed() {
        let mut state = test_state();
        start(&mut state, hwnd(7), r"C:\");
        for parent in [
            r"rel\",
            r"\\server\",
            "gdrive://root/",
            "archive://C:/x.zip!/",
        ] {
            start(&mut state, hwnd(7), parent);
            assert!(slot_job(&state).is_none(), "{parent}");
        }
    }
}
