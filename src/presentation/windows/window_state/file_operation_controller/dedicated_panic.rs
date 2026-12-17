//! Releasing the UI-side wait when a job on the dedicated route (`CompletionRoute::Dedicated`)
//! panics (#2646).
//!
//! `run_job` catches a panic in the job body and puts it into `notify_complete` as an `Err`
//! (`is_job_panic`), but a `Dedicated` job carries its result through a **dedicated notifier → a
//! dedicated `AppMessage`**. A job that panicked does not emit that dedicated message, so when
//! `handle_file_op_complete` discards the `FileOpComplete`, the "waiting" marks such as
//! `in_flight_listing` are left in place with nobody to clear them.
//!
//! This file **builds the failure version of that dedicated message on the UI side**. The caller
//! posts what is built (so that the receivers' borrowing conventions — the tree-expansion
//! breadcrumb cannot be called while holding `&mut WindowState` (#1725), and the dialog completion
//! forwards after closing its borrow — go through the same `app_messages` dispatch as a normal
//! completion. The handlers are not called directly).
//!
//! It is not put on the generic completion route (`refresh_ui_after_op`, the processing count,
//! the progress dialog). Doing so would make a loop of "completion → re-enumerate all panes →
//! submit jobs → completion" (#477 / #1098).

use super::FileOperationController;
use crate::application::job_manager::{
    ExpansionTarget, FolderSizePhase, FolderSizeUpdate, InfoLinksPayload, InfoMetadataPayload,
    JobId, ListDirCompletion, PreviewReadyPayload, TreeExpansionCompletion, file_op,
};
use crate::application::preview::{MetaReason, PreviewMeta, PreviewResult};
use crate::domain::error::AppError;
use crate::presentation::itemviews::item_list_view::ViewPlaceholder;
use crate::presentation::windows::main_window::app_message::AppMessage;
use crate::presentation::windows::window_state::WindowState;
use crate::presentation::windows::window_state::ui_components::PathListing;

/// What the caller does as a result of releasing the wait.
pub(super) struct DedicatedRelease {
    /// The dedicated message (failure version) to post. `None` if no owner of the wait is found.
    pub post: Option<AppMessage>,
    /// Whether the completion side shows an error notification, for the kinds whose receiver does
    /// not show the failure to the user.
    pub notify: bool,
}

impl DedicatedRelease {
    fn nothing() -> Self {
        Self {
            post: None,
            notify: false,
        }
    }

    fn post(message: AppMessage) -> Self {
        Self {
            post: Some(message),
            notify: false,
        }
    }
}

/// Copies the panic's `Err` so that it can be put into the dedicated message. `AppError` is not
/// `Clone`, so it is rebuilt only for the form that satisfies `is_job_panic` (i.e. one that merely
/// carries an `ErrorDetail`).
fn panic_error_copy(err: &AppError) -> AppError {
    match err {
        AppError::InternalError(detail) => AppError::InternalError(detail.clone()),
        // The caller passes only what went through `is_job_panic`. Even if something else comes in
        // by chance, the purpose is to release the wait, so it falls to a form whose wording is
        // readable.
        other => AppError::InternalError(other.as_detail()),
    }
}

impl FileOperationController {
    /// Builds the dedicated message (failure version) that releases the wait of the job that
    /// panicked.
    ///
    /// If the UI state has no owner waiting for `job_id` (it was already removed by a cancel or a
    /// navigation), `post` is `None`. The owner of "what is being waited for" differs per kind, so
    /// the place to look differs too.
    pub(super) fn release_dedicated_wait(
        state: &mut WindowState,
        job_id: JobId,
        op_type: usize,
        err: &AppError,
    ) -> Option<DedicatedRelease> {
        // `None` means "the handling of a panic for this kind has not been decided". That every
        // Dedicated kind returns `Some` is asserted by `every_dedicated_op_has_a_panic_release`.
        match op_type {
            file_op::LIST_DIR => Some(Self::release_list_dir(state, job_id, err)),
            file_op::TREE_EXPAND => Some(Self::release_tree_expand(state, job_id, err)),
            file_op::PREVIEW => Some(Self::release_preview(state, job_id)),
            file_op::INFO_METADATA => Some(Self::release_info_metadata(state, job_id)),
            file_op::INFO_LINKS => Some(Self::release_info_links(state, job_id)),
            file_op::FOLDER_SIZE => Some(Self::release_folder_size(state, job_id)),
            // For the following 4 kinds, the material from submission (sort order, link path,
            // target items) does not remain on the UI side, so the dedicated message cannot be
            // rebuilt. The wait field is cleared directly, only when it matches `job_id`.
            file_op::SORT => Some(Self::release_sort(state, job_id)),
            file_op::RESOLVE_SHORTCUT => Some(Self::release_pending_pair(
                &mut state.ui.in_flight_shortcut,
                job_id,
            )),
            file_op::RESOLVE_DUPLICATE_NAME => Some(Self::release_pending_pair(
                &mut state.ui.in_flight_duplicate_name,
                job_id,
            )),
            file_op::METADATA_SCAN => Some(Self::release_metadata_scan(state, job_id, err)),
            // ROLE_RESOLVE **permanently does nothing**. This matches the existing handling where
            // in_flight also remains when a resolve ends with `Err`. If it were cleared here, it
            // could loop: every sync of the visible range resubmits the same range → panics again
            // → is cleared.
            file_op::ROLE_RESOLVE => Some(DedicatedRelease::nothing()),
            _ => None,
        }
    }

    /// The wait of a background sort. It does **not fall back** to a synchronous re-sort such as
    /// `apply_sort_sync` (the same comparison could panic the UI thread). The cleanup, including
    /// the memory of the request, is the same as `forget_discarded_sort`. The header display just
    /// returns to what it was, so no notification is shown.
    fn release_sort(state: &mut WindowState, job_id: JobId) -> DedicatedRelease {
        let view_id = state
            .ui
            .pane_manager
            .panes
            .iter()
            .flat_map(|pane| pane.tabs.iter())
            .find(|tab| tab.in_flight_sort == Some(job_id))
            .map(|tab| tab.view_id);
        if let Some(view_id) = view_id {
            crate::presentation::windows::window_state::RolesController::forget_discarded_sort(
                state, view_id, job_id,
            );
        }
        DedicatedRelease::nothing()
    }

    /// Clears a wait of the form `(index, JobId)` (shortcut resolution, unique-name resolution for
    /// a duplicate) only when it matches `job_id`. The operation the user started would vanish
    /// silently, so a notification is shown.
    fn release_pending_pair(slot: &mut Option<(usize, JobId)>, job_id: JobId) -> DedicatedRelease {
        if slot.is_some_and(|(_, id)| id == job_id) {
            *slot = None;
            return DedicatedRelease {
                post: None,
                notify: true,
            };
        }
        DedicatedRelease::nothing()
    }

    /// Clears the wait of the whole-metadata scan. **It neither resubmits (`ensure_metadata_scan`)
    /// nor applies the pending mark with the values available now (`apply_pending_mark`)** — for
    /// an input that always panics, resubmitting would loop panic → resubmit, and applying while
    /// still unscanned would produce a wrong mark. The mark that was waiting for this scan is
    /// discarded (if left, a later `ensure_metadata_scan` would apply it with unscanned values).
    ///
    /// If an instant filter on a metadata condition (#2572) is active, the list's placeholder is
    /// switched to a failure and a notification is shown. The "loading" display is decided not by
    /// the presence of a job but by whether `Unscanned` remains in the key
    /// (`filter_awaits_metadata`), so merely clearing the wait would leave a list with 0 visible
    /// rows stuck at "Reading metadata…" that never finishes (PR#2654 review P2). Values that were
    /// not obtained are not written as scanned (not treated as success). The placeholder is not
    /// drawn if there is even one row, so it can be set without looking at the row count.
    fn release_metadata_scan(
        state: &mut WindowState,
        job_id: JobId,
        err: &AppError,
    ) -> DedicatedRelease {
        for pane in state.ui.pane_manager.panes.iter_mut() {
            for tab in pane.tabs.iter_mut() {
                if tab.metadata_scan != Some(job_id) {
                    continue;
                }
                tab.metadata_scan = None;
                let awaited = tab
                    .pending_metadata_mark
                    .as_ref()
                    .is_some_and(|m| m.awaiting == Some(job_id));
                if awaited {
                    tab.pending_metadata_mark = None;
                }
                let filter_waits = tab
                    .list_view
                    .as_ref()
                    .is_some_and(|lv| lv.filter_reads_metadata());
                if filter_waits && let Some(lv) = &tab.list_view {
                    lv.set_placeholder(ViewPlaceholder::Error {
                        key: err.message_key(),
                        args: err.message_args(),
                    });
                }
                return DedicatedRelease {
                    post: None,
                    notify: awaited || filter_waits,
                };
            }
        }
        DedicatedRelease::nothing()
    }

    /// Finds the tab with `Tab.in_flight_listing == Some(job_id)` and builds
    /// `ListDirComplete(Err)`. The receiver (`handle_list_dir_complete`) clears in_flight and
    /// shows the error.
    fn release_list_dir(state: &WindowState, job_id: JobId, err: &AppError) -> DedicatedRelease {
        for (pane_index, pane) in state.ui.pane_manager.panes.iter().enumerate() {
            if let Some(tab) = pane
                .tabs
                .iter()
                .find(|t| t.in_flight_listing == Some(job_id))
            {
                // The receiver decides where to show the failure by "current location == requested
                // path", so the requested path is taken from the note. Only when there is no note
                // (or it belongs to another job) is the current location used as a substitute.
                let path = match &tab.in_flight_listing_path {
                    Some((id, requested)) if *id == job_id => requested.clone(),
                    _ => tab.navigator.get_current_path().clone(),
                };
                return DedicatedRelease::post(AppMessage::ListDirComplete(ListDirCompletion {
                    job_id,
                    pane_index,
                    path,
                    result: Err(panic_error_copy(err)),
                }));
            }
        }
        DedicatedRelease::nothing()
    }

    /// Looks for the owner of `job_id` among 6 waits (tree node, breadcrumb flyout, address bar
    /// completion, dialog completion, cascade destination menu, preview advance) and builds the
    /// `TreeExpandComplete(Err)` addressed to its `ExpansionTarget`.
    fn release_tree_expand(state: &WindowState, job_id: JobId, err: &AppError) -> DedicatedRelease {
        let ui = &state.ui;
        let target = if let Some((&node, _)) = ui
            .tree_view_state
            .in_flight_expansions
            .iter()
            .find(|(_, id)| **id == job_id)
        {
            Some(ExpansionTarget::TreeNode(node as isize))
        } else if ui
            .ui_components
            .breadcrumb_flyout
            .as_ref()
            .is_some_and(|p| p.job_id == job_id)
        {
            Some(ExpansionTarget::BreadcrumbFlyout)
        } else if ui
            .ui_components
            .path_completion
            .as_ref()
            .is_some_and(|c| matches!(c.listing, PathListing::Pending(id) if id == job_id))
        {
            Some(ExpansionTarget::PathCompletion)
        } else if ui
            .ui_components
            .dialog_path_completion
            .as_ref()
            .is_some_and(|slot| slot.job_id == job_id)
        {
            Some(ExpansionTarget::DialogPathCompletion)
        } else if ui
            .ui_components
            .cascade_dest
            .as_ref()
            .is_some_and(|slot| slot.pending.iter().any(|(id, _)| *id == job_id))
        {
            Some(ExpansionTarget::CascadeDestMenu)
        } else if ui
            .layout_state
            .preview_advance
            .as_ref()
            .is_some_and(|p| p.job_id == job_id)
        {
            Some(ExpansionTarget::PreviewSibling)
        } else {
            None
        };
        match target {
            Some(target) => {
                DedicatedRelease::post(AppMessage::TreeExpandComplete(TreeExpansionCompletion {
                    job_id,
                    target,
                    result: Err(panic_error_copy(err)),
                }))
            }
            None => DedicatedRelease::nothing(),
        }
    }

    /// When `preview_in_flight == Some(job_id)`, builds the same meta display as for an unreadable
    /// file (`DecodeFailed`) as the result. The generation is the current one — a value that
    /// passes the receiver's check.
    fn release_preview(state: &WindowState, job_id: JobId) -> DedicatedRelease {
        let layout = &state.ui.layout_state;
        if layout.preview_in_flight != Some(job_id) {
            return DedicatedRelease::nothing();
        }
        let meta = match layout.preview_request.as_ref() {
            Some(request) => PreviewMeta::from_request(request, MetaReason::DecodeFailed),
            // `submit_preview` notes the request before in_flight, so it normally exists. Even
            // without it the wait is released (the result is an empty meta display).
            None => PreviewMeta {
                path: std::path::PathBuf::new(),
                display_name: String::new(),
                size: 0,
                file_type: crate::domain::file_system::FileType::File,
                is_virtual: false,
                reason: MetaReason::DecodeFailed,
            },
        };
        DedicatedRelease::post(AppMessage::PreviewReady(PreviewReadyPayload {
            job_id,
            target: layout.preview_generation,
            result: PreviewResult::Meta(meta),
        }))
    }

    /// When `info_in_flight == Some(job_id)`, builds "no value" (`None`) as the result of having
    /// finished reading.
    fn release_info_metadata(state: &WindowState, job_id: JobId) -> DedicatedRelease {
        let layout = &state.ui.layout_state;
        if layout.info_in_flight != Some(job_id) {
            return DedicatedRelease::nothing();
        }
        DedicatedRelease::post(AppMessage::InfoMetadataReady(InfoMetadataPayload {
            job_id,
            target: layout.info_generation,
            metadata: None,
            in_use: false,
        }))
    }

    /// When `info_links_in_flight == Some(job_id)`, builds "no link information" as the result of
    /// having finished reading.
    fn release_info_links(state: &WindowState, job_id: JobId) -> DedicatedRelease {
        let layout = &state.ui.layout_state;
        if layout.info_links_in_flight != Some(job_id) {
            return DedicatedRelease::nothing();
        }
        DedicatedRelease::post(AppMessage::InfoLinksReady(InfoLinksPayload {
            job_id,
            target: layout.info_links_generation,
            info: None,
            finished: true,
        }))
    }

    /// If the in-progress display belongs to `job_id`, makes it fold as an abort (`Cancelled`). The
    /// receiver only removes the whole display and shows nothing to the user, so the failure
    /// notification is shown on the completion side (`notify`).
    fn release_folder_size(state: &WindowState, job_id: JobId) -> DedicatedRelease {
        let Some(current) = state
            .ui
            .folder_size
            .as_ref()
            .filter(|f| f.job_id == job_id && f.running)
        else {
            return DedicatedRelease::nothing();
        };
        DedicatedRelease {
            post: Some(AppMessage::FolderSizeUpdate(FolderSizeUpdate {
                job_id,
                totals: current.totals,
                phase: FolderSizePhase::Cancelled,
            })),
            notify: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::setup_test_state;
    use super::*;
    use crate::application::job_manager::{JOB_PANICKED_KEY, is_job_panic};
    use crate::application::preview::PreviewTarget;
    use crate::domain::error::ErrorDetail;
    use crate::presentation::windows::file_operation_notifier::CompletePayload;
    use crate::presentation::windows::window_state::DirectoryListingController;
    use windows::Win32::Foundation::HWND;

    fn panic_err() -> AppError {
        AppError::InternalError(ErrorDetail::key_with(
            JOB_PANICKED_KEY,
            vec![("message", "boom".to_string())],
        ))
    }

    fn job(raw: u64) -> JobId {
        JobId::from_raw(raw)
    }

    fn window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    fn in_flight(state: &WindowState) -> Option<JobId> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
    }

    fn complete(op_type: usize, job_id: JobId, result: Result<(), AppError>) -> CompletePayload {
        CompletePayload {
            subjects: None,
            job_id,
            op_type,
            result,
            transfer_undo: None,
            transfer_report: None,
        }
    }

    #[test]
    fn is_job_panic_matches_only_the_panic_key() {
        assert!(is_job_panic(&panic_err()));
        assert!(!is_job_panic(&AppError::OperationCancelled));
        assert!(!is_job_panic(&AppError::InternalError(ErrorDetail::key(
            "error-detail-not-signed-in"
        ))));
        assert!(!is_job_panic(&AppError::InternalError(ErrorDetail::Raw(
            JOB_PANICKED_KEY.to_string()
        ))));
    }

    /// With a plain early return, `in_flight_listing` would remain.
    #[test]
    fn panic_releases_list_dir() {
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(11);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(id);

        let release = FileOperationController::release_dedicated_wait(
            &mut state,
            id,
            file_op::LIST_DIR,
            &panic_err(),
        )
        .expect("the arm exists");
        let Some(AppMessage::ListDirComplete(completion)) = release.post else {
            panic!("expected ListDirComplete to be built");
        };
        assert_eq!(completion.job_id, id);
        assert_eq!(completion.pane_index, 0);
        assert!(matches!(&completion.result, Err(e) if is_job_panic(e)));

        DirectoryListingController::handle_list_dir_complete(&mut state, window(), completion);
        assert_eq!(in_flight(&state), None, "the receiver clears the wait");
    }

    /// The preview's wait (`preview_in_flight`) passes the receiver's generation check and is
    /// cleared.
    #[test]
    fn panic_releases_preview() {
        use crate::presentation::windows::window_state::PreviewController;
        let (mut state, _d, fs) = setup_test_state();
        let id = job(12);
        state.ui.layout_state.preview_generation = PreviewTarget(5);
        state.ui.layout_state.preview_in_flight = Some(id);
        state.ui.layout_state.preview_request = Some(crate::application::preview::PreviewRequest {
            fs,
            path: std::path::PathBuf::from("C:\\a.bin"),
            display_name: "a.bin".to_string(),
            file_type: crate::domain::file_system::FileType::File,
            size: 42,
            is_virtual: false,
            text_limit: 10,
        });

        let release = FileOperationController::release_dedicated_wait(
            &mut state,
            id,
            file_op::PREVIEW,
            &panic_err(),
        )
        .expect("the arm exists");
        assert!(!release.notify);
        let Some(AppMessage::PreviewReady(payload)) = release.post else {
            panic!("expected PreviewReady to be built");
        };
        assert_eq!(payload.job_id, id);
        assert_eq!(payload.target, PreviewTarget(5));
        let PreviewResult::Meta(meta) = &payload.result else {
            panic!("expected it to be returned as Meta");
        };
        assert_eq!(meta.display_name, "a.bin");
        assert_eq!(meta.size, 42);
        assert_eq!(meta.reason, MetaReason::DecodeFailed);

        PreviewController::handle_preview_ready(&mut state, payload);
        assert_eq!(state.ui.layout_state.preview_in_flight, None);
    }

    #[test]
    fn panic_releases_info_metadata() {
        use crate::presentation::windows::window_state::PreviewController;
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(13);
        state.ui.layout_state.info_generation = PreviewTarget(7);
        state.ui.layout_state.info_in_flight = Some(id);

        let release = FileOperationController::release_dedicated_wait(
            &mut state,
            id,
            file_op::INFO_METADATA,
            &panic_err(),
        )
        .expect("the arm exists");
        let Some(AppMessage::InfoMetadataReady(payload)) = release.post else {
            panic!("expected InfoMetadataReady to be built");
        };
        assert_eq!(payload.job_id, id);
        assert_eq!(payload.target, PreviewTarget(7));
        assert!(payload.metadata.is_none());

        PreviewController::handle_info_metadata_ready(&mut state, payload);
        assert_eq!(state.ui.layout_state.info_in_flight, None);
    }

    #[test]
    fn panic_releases_info_links() {
        use crate::presentation::windows::window_state::PreviewController;
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(15);
        state.ui.layout_state.info_links_generation = PreviewTarget(7);
        state.ui.layout_state.info_links_in_flight = Some(id);

        let release = FileOperationController::release_dedicated_wait(
            &mut state,
            id,
            file_op::INFO_LINKS,
            &panic_err(),
        )
        .expect("the arm exists");
        let Some(AppMessage::InfoLinksReady(payload)) = release.post else {
            panic!("expected InfoLinksReady to be built");
        };
        assert!(payload.info.is_none() && payload.finished);

        PreviewController::handle_info_links_ready(&mut state, payload);
        assert_eq!(state.ui.layout_state.info_links_in_flight, None);
    }

    #[test]
    fn panic_releases_folder_size() {
        use crate::presentation::windows::window_state::{FolderSizeController, FolderSizeState};
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(14);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.folder_size = Some(FolderSizeState {
            job_id: id,
            pane_index: 0,
            view_id,
            collected: Default::default(),
            totals: Default::default(),
            running: true,
            mask: None,
            on_disk: false,
        });

        let release = FileOperationController::release_dedicated_wait(
            &mut state,
            id,
            file_op::FOLDER_SIZE,
            &panic_err(),
        )
        .expect("the arm exists");
        assert!(
            release.notify,
            "the receiver shows nothing, so the completion side notifies"
        );
        let Some(AppMessage::FolderSizeUpdate(update)) = release.post else {
            panic!("expected FolderSizeUpdate to be built");
        };
        assert_eq!(update.job_id, id);
        assert_eq!(update.phase, FolderSizePhase::Cancelled);

        FolderSizeController::handle_update(&mut state, update);
        assert!(state.ui.folder_size.is_none());
    }

    /// For each target it finds the owner and builds the right `ExpansionTarget`. A preview advance
    /// is a permanent stall with no release route when it is manually initiated, so this goes as
    /// far as handing it to the receiver and seeing it cleared.
    #[test]
    fn tree_expand_panic_targets_the_owner() {
        use crate::presentation::windows::window_state::layout_state::PendingAdvance;
        use crate::presentation::windows::window_state::ui_components::PathCompletionState;
        use crate::presentation::windows::window_state::{
            AdvanceDirection, AdvanceOrigin, PreviewAdvanceController,
        };

        let target_of = |state: &mut WindowState, id: JobId| {
            let release = FileOperationController::release_dedicated_wait(
                state,
                id,
                file_op::TREE_EXPAND,
                &panic_err(),
            )
            .expect("the arm exists");
            match release.post {
                Some(AppMessage::TreeExpandComplete(c)) => {
                    assert_eq!(c.job_id, id);
                    assert!(matches!(&c.result, Err(e) if is_job_panic(e)));
                    Some(c)
                }
                Some(_) => panic!("built something other than TreeExpandComplete"),
                None => None,
            }
        };

        let (mut state, _d, _fs) = setup_test_state();

        // TreeNode: reverse-look up in_flight_expansions by value.
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .insert(77, job(21));
        let c = target_of(&mut state, job(21)).expect("owner of TreeNode");
        assert_eq!(c.target, ExpansionTarget::TreeNode(77));

        // PathCompletion.
        state.ui.ui_components.path_completion = Some(PathCompletionState {
            parent_text: "C:\\".to_string(),
            listing: PathListing::Pending(job(22)),
            shown: Vec::new(),
        });
        let c = target_of(&mut state, job(22)).expect("owner of PathCompletion");
        assert_eq!(c.target, ExpansionTarget::PathCompletion);

        // BreadcrumbFlyout.
        let view_id0 = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.ui_components.breadcrumb_flyout = Some(
            crate::presentation::windows::window_state::ui_components::BreadcrumbFlyoutPending {
                job_id: job(24),
                view_id: view_id0,
                segment_index: 0,
                target: crate::domain::virtual_path::VirtualPath::from_physical(
                    std::path::PathBuf::from("C:\\"),
                ),
                anchor: (0, 0),
            },
        );
        let c = target_of(&mut state, job(24)).expect("owner of BreadcrumbFlyout");
        assert_eq!(c.target, ExpansionTarget::BreadcrumbFlyout);

        // DialogPathCompletion.
        state.ui.ui_components.dialog_path_completion = Some(
            crate::presentation::windows::window_state::ui_components::DialogPathCompletionSlot {
                dialog: window(),
                parent_text: "C:\\".to_string(),
                job_id: job(25),
            },
        );
        let c = target_of(&mut state, job(25)).expect("owner of DialogPathCompletion");
        assert_eq!(c.target, ExpansionTarget::DialogPathCompletion);

        // CascadeDestMenu: finds the target job even if another job was queued before it.
        state.ui.ui_components.cascade_dest = Some(
            crate::presentation::windows::window_state::cascade_dest_menu::CascadeDestSlot {
                inbox: std::rc::Rc::new(
                    crate::presentation::windows::window_state::cascade_dest_menu::CascadeInbox::new(
                        window(),
                    ),
                ),
                active_index: 0,
                pending: vec![(job(300), 1), (job(26), 2)],
            },
        );
        let c = target_of(&mut state, job(26)).expect("owner of CascadeDestMenu");
        assert_eq!(c.target, ExpansionTarget::CascadeDestMenu);

        // PreviewSibling: handing it to the receiver clears preview_advance.
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.layout_state.preview_advance = Some(PendingAdvance {
            job_id: job(23),
            view_id,
            dir: AdvanceDirection::Next,
            origin: AdvanceOrigin::User,
            parent: crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\work"),
            ),
            from_folder_name: "sub".to_string(),
            generation: state.ui.layout_state.preview_generation,
        });
        let c = target_of(&mut state, job(23)).expect("owner of PreviewSibling");
        assert_eq!(c.target, ExpansionTarget::PreviewSibling);
        PreviewAdvanceController::on_siblings_ready(&mut state, window(), c.job_id, c.result);
        assert!(
            state.ui.layout_state.preview_advance.is_none(),
            "the receiver clears the advance wait"
        );

        // No owner.
        assert!(target_of(&mut state, job(99)).is_none());
    }

    fn release(state: &mut WindowState, id: JobId, op: usize) -> DedicatedRelease {
        FileOperationController::release_dedicated_wait(state, id, op, &panic_err())
            .expect("the arm exists")
    }

    #[test]
    fn panic_releases_sort() {
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(51);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_sort = Some(id);
        let r = release(&mut state, job(52), file_op::SORT);
        assert!(r.post.is_none() && !r.notify);
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().in_flight_sort,
            Some(id),
            "left untouched when job_id differs"
        );
        let r = release(&mut state, id, file_op::SORT);
        assert!(r.post.is_none() && !r.notify);
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().in_flight_sort,
            None
        );
    }

    #[test]
    fn panic_releases_shortcut() {
        let (mut state, _d, _fs) = setup_test_state();
        state.ui.in_flight_shortcut = Some((0, job(61)));
        let r = release(&mut state, job(62), file_op::RESOLVE_SHORTCUT);
        assert!(r.post.is_none() && !r.notify);
        assert!(state.ui.in_flight_shortcut.is_some());
        let r = release(&mut state, job(61), file_op::RESOLVE_SHORTCUT);
        assert!(r.post.is_none() && r.notify);
        assert!(state.ui.in_flight_shortcut.is_none());
    }

    #[test]
    fn panic_releases_duplicate_name() {
        let (mut state, _d, _fs) = setup_test_state();
        state.ui.in_flight_duplicate_name = Some((0, job(71)));
        let r = release(&mut state, job(72), file_op::RESOLVE_DUPLICATE_NAME);
        assert!(r.post.is_none() && !r.notify);
        assert!(state.ui.in_flight_duplicate_name.is_some());
        let r = release(&mut state, job(71), file_op::RESOLVE_DUPLICATE_NAME);
        assert!(r.post.is_none() && r.notify);
        assert!(state.ui.in_flight_duplicate_name.is_none());
    }

    /// The pending mark is discarded without being applied, and the scan is not resubmitted. If
    /// left, idle_with_pending of a later `ensure_metadata_scan` would apply the mark with
    /// unscanned values.
    #[test]
    fn metadata_scan_panic_does_not_resubmit_or_mark() {
        use crate::presentation::windows::window_state::tab::PendingMetadataMark;
        let (mut state, _d, _fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let mark = |awaiting| PendingMetadataMark {
            pattern: "*.jpg".to_string(),
            toggle: false,
            location: String::new(),
            awaiting: Some(awaiting),
        };
        let id = job(81);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.metadata_scan = Some(id);
            tab.pending_metadata_mark = Some(mark(id));
        }
        let r = release(&mut state, id, file_op::METADATA_SCAN);
        assert!(r.post.is_none());
        assert!(r.notify, "there was a pending mark, so it notifies");
        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(tab.metadata_scan.is_none(), "not resubmitted");
        assert!(
            tab.pending_metadata_mark.is_none(),
            "discarded without being applied"
        );

        // Without a pending mark it does not notify.
        let id2 = job(82);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .metadata_scan = Some(id2);
        let r = release(&mut state, id2, file_op::METADATA_SCAN);
        assert!(!r.notify);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .metadata_scan
                .is_none()
        );

        // A mark waiting for another scan is not discarded.
        let id3 = job(83);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.metadata_scan = Some(id3);
            tab.pending_metadata_mark = Some(mark(job(999)));
        }
        let r = release(&mut state, id3, file_op::METADATA_SCAN);
        assert!(!r.notify);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_metadata_mark
                .is_some()
        );
    }

    #[test]
    fn role_resolve_panic_is_untouched() {
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(91);
        state.ui.tree_view_state.in_flight_role_jobs.insert(3, id);
        let r = release(&mut state, id, file_op::ROLE_RESOLVE);
        assert!(r.post.is_none() && !r.notify);
        assert_eq!(
            state.ui.tree_view_state.in_flight_role_jobs.get(&3),
            Some(&id)
        );
    }

    #[test]
    fn panic_releases_list_dir_carries_requested_path() {
        use crate::domain::virtual_path::VirtualPath;
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(15);
        let requested = VirtualPath::from_physical(std::path::PathBuf::from("C:\\other"));
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(id);
            tab.in_flight_listing_path = Some((id, requested.clone()));
        }
        let current = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();
        assert_ne!(
            current, requested,
            "precondition: the current location and the requested path differ"
        );

        let Some(AppMessage::ListDirComplete(completion)) =
            release(&mut state, id, file_op::LIST_DIR).post
        else {
            panic!("expected ListDirComplete to be built");
        };
        assert_eq!(completion.path, requested);
        DirectoryListingController::handle_list_dir_complete(&mut state, window(), completion);
        assert_eq!(in_flight(&state), None);

        // If the noted job_id differs, it falls to the current location (a stale value is not
        // misused for another job).
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(id);
            tab.in_flight_listing_path = Some((job(16), requested.clone()));
        }
        let Some(AppMessage::ListDirComplete(completion)) =
            release(&mut state, id, file_op::LIST_DIR).post
        else {
            panic!("expected ListDirComplete to be built");
        };
        assert_eq!(completion.path, current);
    }

    /// Every Dedicated kind has a panic handling. Fails when a new Dedicated kind is added and its
    /// arm is forgotten.
    #[test]
    fn every_dedicated_op_has_a_panic_release() {
        use crate::application::job_manager::file_op::CompletionRoute;
        let (mut state, _d, _fs) = setup_test_state();
        let mut count = 0;
        for op in 0..10_000usize {
            if file_op::completion_route(op) != CompletionRoute::Dedicated {
                continue;
            }
            count += 1;
            assert!(
                FileOperationController::release_dedicated_wait(
                    &mut state,
                    job(777),
                    op,
                    &panic_err()
                )
                .is_some(),
                "Dedicated op_type {op} has no panic arm (add it to release_dedicated_wait)"
            );
        }
        assert_eq!(
            count, 11,
            "The number of Dedicated kinds changed. Add the arm for the new kind, then update this number"
        );
    }

    /// A display that has finished calculating and is showing a result is not cleared by a panic
    /// completion with the same job_id.
    #[test]
    fn panic_does_not_clear_a_finished_folder_size() {
        use crate::presentation::windows::window_state::FolderSizeState;
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(17);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.folder_size = Some(FolderSizeState {
            job_id: id,
            pane_index: 0,
            view_id,
            collected: Default::default(),
            totals: Default::default(),
            running: false,
            mask: None,
            on_disk: false,
        });
        let r = release(&mut state, id, file_op::FOLDER_SIZE);
        assert!(r.post.is_none() && !r.notify);
    }

    #[test]
    fn release_without_owner_returns_none() {
        let (mut state, _d, _fs) = setup_test_state();
        for op in [
            file_op::LIST_DIR,
            file_op::TREE_EXPAND,
            file_op::PREVIEW,
            file_op::INFO_METADATA,
            file_op::INFO_LINKS,
            file_op::FOLDER_SIZE,
            file_op::SORT,
            file_op::RESOLVE_SHORTCUT,
            file_op::RESOLVE_DUPLICATE_NAME,
            file_op::METADATA_SCAN,
            file_op::ROLE_RESOLVE,
        ] {
            let release = FileOperationController::release_dedicated_wait(
                &mut state,
                job(404),
                op,
                &panic_err(),
            )
            .expect("the arm exists");
            assert!(release.post.is_none(), "op_type {op}");
            assert!(!release.notify, "op_type {op}");
        }
    }

    /// An `Err` other than a panic still does nothing, as before (widening this would release the
    /// wait on every cancel and flow a stale result to the receiver).
    #[test]
    fn dedicated_non_panic_err_is_still_ignored() {
        let (mut state, _d, _fs) = setup_test_state();
        let id = job(31);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(id);

        for err in [
            AppError::OperationCancelled,
            AppError::InternalError(ErrorDetail::key("error-detail-not-signed-in")),
        ] {
            FileOperationController::handle_file_op_complete(
                &mut state,
                window(),
                complete(file_op::LIST_DIR, id, Err(err)),
            );
            assert_eq!(in_flight(&state), Some(id));
        }
    }

    /// Even a panic completion is not put on the generic route (the processing count,
    /// re-enumerating all panes) (#477).
    #[test]
    fn dedicated_panic_does_not_take_generic_path() {
        let (mut state, _d, _fs) = setup_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        state.ui.processing_tasks_count = 2;
        let id = job(41);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(id);

        FileOperationController::handle_file_op_complete(
            &mut state,
            window(),
            complete(file_op::LIST_DIR, id, Err(panic_err())),
        );

        assert_eq!(state.ui.processing_tasks_count, 2);
        // Releasing the wait is the job of the posted message. Nothing here clears it directly or
        // starts another job by re-enumerating.
        assert_eq!(in_flight(&state), Some(id));
    }
}
