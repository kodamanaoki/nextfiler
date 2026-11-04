//! The command body of bulk file creation (#2678).
//!
//! Flow:
//!
//! 1. [`start`](BulkCreateController::start) — checks that the destination is a local physical
//!    folder, fixes the list of kinds and the names that already exist at the moment of the press,
//!    and posts [`ModalDialogKind::BulkCreateFiles`].
//! 2. [`open`](BulkCreateController::open) (the delivery target) — dialog, then submission.
//! 3. [`show_outcome`](BulkCreateController::show_outcome) — shows the number created and the
//!    failures in a toast.
//!
//! Building and judging the names is done by [`bulk_create`](crate::application::bulk_create),
//! creation by `CreateFilesFromTemplateJob`, and Undo by `OperationRecord::CreateFiles`. This
//! module owns only "where it is accepted", "how the dialog is slotted in", and "how the history
//! and the result receiver are registered".

use super::{FileOperationController, OpLabel, WindowState, popup_host};
use crate::application::bulk_create::ExistingNames;
use crate::application::job_manager::{CreateFilesOutcome, JobId};
use crate::domain::FileSystem;
use crate::presentation::components::toast_notification::ToastOptions;
use crate::presentation::dialogs::bulk_create_dialog::{
    BulkCreateChoice, BulkCreateKind, BulkCreateRequest,
};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, post_app_message,
};
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::op_label::summarize_targets;
use crate::presentation::windows::window_state::undo_controller::{
    JobHistoryContext, PendingCreateFiles,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::HWND;

/// The material of a creation fixed at the moment of the press (carried by
/// [`ModalDialogKind::BulkCreateFiles`]).
///
/// **The destination is fixed here and carried by value.** Even if the pane moves before delivery,
/// what gets created is in the folder of the moment of the press (the same practice as checksum
/// creation, #1391).
pub struct BulkCreateModal {
    pub dialog: BulkCreateRequest,
    pub fs: Arc<dyn FileSystem>,
    /// The destination (the FS boundary path of the pane's current location).
    pub parent: PathBuf,
}

pub struct BulkCreateController;

impl BulkCreateController {
    /// The body of `IDM_FILE_BULK_CREATE`.
    ///
    /// **If it is not a local physical folder, it refuses before showing the dialog.** The
    /// graying out of the menu and the palette works through `needs_local_folder`, but keys from
    /// `[keybindings]` do not pass through it (the same double gate as creating from a template,
    /// #884).
    pub fn start(state: &mut WindowState, window: HWND, pane_index: usize) {
        match Self::create_modal(state, pane_index) {
            Some(kind) => {
                post_app_message(window, AppMessage::ShowModalDialog(kind));
            }
            None => {
                if let Some(toast) = &mut state.ui.toast_manager {
                    toast.show(ToastOptions::warning(crate::fl!(
                        "toast-bulk-create-local-only"
                    )));
                }
            }
        }
    }

    /// Builds the material to post. `None` for a location where it cannot be created.
    pub(crate) fn create_modal(state: &WindowState, pane_index: usize) -> Option<ModalDialogKind> {
        if !FileOperationController::local_physical_dest_ok(state, pane_index) {
            return None;
        }
        let pane = &state.ui.pane_manager.panes[pane_index];
        // The names that already exist are taken from **all items before filtering** (an item
        // hidden only by the instant filter is not judged "absent"; the same as folder comparison,
        // #861). No I/O — the destination includes SMB shares, and calling `exists` per name would
        // stall the UI. An existing item that does not appear in the list (for example under a
        // setting that hides items with certain attributes) is counted as a failure by the job's
        // exclusive create, without changing the existing item. Case is not distinguished (the
        // destination is limited to local physical folders).
        let mut names: Vec<String> = Vec::new();
        if let Some(view) = pane.active_tab().list_view.as_ref() {
            view.for_each_unfiltered_item(&mut |item| names.push(item.name.clone()));
        }
        Some(ModalDialogKind::BulkCreateFiles {
            request: Box::new(BulkCreateModal {
                dialog: BulkCreateRequest {
                    kinds: Self::kinds(),
                    existing: ExistingNames::from_names(names),
                },
                fs: pane.get_current_fs(),
                parent: pane.get_current_path().fs_boundary_path(),
            }),
        })
    }

    /// The choices of kind. The first is an empty file, followed by the same template list as
    /// "New" (in the same order).
    fn kinds() -> Vec<BulkCreateKind> {
        let mut kinds = vec![BulkCreateKind {
            label: crate::fl!("bulk-create-kind-empty"),
            stem: crate::fl!("new-file-default-name"),
            template: None,
        }];
        kinds.extend(
            crate::infrastructure::shell_new::templates()
                .iter()
                .map(|t| BulkCreateKind {
                    label: format!("{} ({})", t.display_name, t.extension),
                    stem: FileOperationController::template_stem(t),
                    template: Some(t.clone()),
                }),
        );
        kinds
    }

    /// Shows the dialog and, once confirmed, submits the job
    /// (the delivery target of [`ModalDialogKind::BulkCreateFiles`]).
    ///
    /// The borrow has 3 stages (the same form as `popup_host`):
    /// 1. **Before opening** — take the font and the services **by value**.
    /// 2. **While modal** — zero borrows.
    /// 3. **After closing** — borrow again and submit.
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub unsafe fn open(window: HWND, modal: BulkCreateModal) {
        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let h_font = state.ui.theme_state.ui_font.unwrap_or_default();
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. While modal: zero borrows of `WindowState` ---
        let choice = dialog_service.show_bulk_create_dialog(window, &modal.dialog, h_font);

        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if let Some(choice) = choice {
            Self::submit(state, modal, choice);
        }
        LayoutController::restore_focus(state);
    }

    /// Submits the create job and registers the history (`ForwardCreateFiles`) and the result
    /// receiver under the same `JobId`.
    pub(crate) fn submit(
        state: &mut WindowState,
        modal: BulkCreateModal,
        choice: BulkCreateChoice,
    ) -> Option<JobId> {
        let outcome = Arc::new(Mutex::new(CreateFilesOutcome::default()));
        let outcome_for_job = outcome.clone();
        state.ui.current_op_label = Some(
            OpLabel::new(crate::fl!("progress-operation-bulk-create"))
                .with_target(summarize_targets(&choice.names, None)),
        );
        let pending = PendingCreateFiles {
            fs: modal.fs,
            parent: modal.parent.clone(),
            template: choice.template.clone(),
        };
        let job_id = FileOperationController::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardCreateFiles(pending)),
            |jm| {
                jm.request_create_files_from_template(
                    choice.template,
                    modal.parent,
                    choice.names,
                    outcome_for_job,
                )
            },
        );
        if let Some(id) = job_id {
            state.ui.pending_create_files.insert(id, outcome);
        }
        job_id
    }

    /// The completion toast. With no failures it reports the number created as information; with
    /// failures it reports the first failure and its reason in an error-leaning toast (the same
    /// form as bulk folder creation). Nothing is shown if the user canceled and nothing was
    /// created.
    pub fn show_outcome(state: &mut WindowState, outcome: &CreateFilesOutcome) {
        let options = match outcome.failed.first() {
            None if outcome.created == 0 => return,
            None => ToastOptions::info(crate::fl!(
                "toast-bulk-create-done",
                created = outcome.created
            )),
            Some((first, reason)) => ToastOptions::error(crate::fl!(
                "toast-bulk-create-partial",
                created = outcome.created,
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
}
