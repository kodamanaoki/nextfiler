use nextfiler::application::history_manager::HistoryManager;
use nextfiler::application::job_manager::file_op;
use nextfiler::application::job_manager::{JobId, JobManager};
use nextfiler::application::registered_folder_manager::RegisteredFolderManager;
use nextfiler::domain::archive_provider::ArchiveFileSystemFactory;
use nextfiler::domain::config::AppConfig;
use nextfiler::presentation::windows::file_operation_notifier::{CompletePayload, ProgressPayload};
use nextfiler::presentation::windows::window_state::{
    FileOperationController, PaneLifecycleController, WindowState,
};
use nextfiler::tests::mocks::{
    CapturingFileOperationNotifier, MockDialogService, MockFactory, MockFileSystem,
};
use nextfiler::tests::modal_pump::with_modal_pump;
use nextfiler::tests::temp_files::TempConfig;
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM};

/// Also returns the container of the settings file. **The caller must keep holding it until the
/// end of the test** — dropping it removes the write destination of `ConfigRepository` along with
/// it (#1708).
fn setup_window_state() -> (
    WindowState,
    Arc<MockFileSystem>,
    Arc<MockDialogService>,
    TempConfig,
) {
    let (state, fs, dialog_service, _notifier, temp_config) = setup_window_state_with_notifier();
    (state, fs, dialog_service, temp_config)
}

/// A `setup_window_state` that also returns the job-completion notifier. Tests that wait for the
/// completion of the JobManager's asynchronous execution
/// (`CapturingFileOperationNotifier::wait_for_completion`) use this one.
fn setup_window_state_with_notifier() -> (
    WindowState,
    Arc<MockFileSystem>,
    Arc<MockDialogService>,
    Arc<CapturingFileOperationNotifier>,
    TempConfig,
) {
    nextfiler::tests::i18n::init_i18n();
    let config = AppConfig::default();
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
    let history_manager = Arc::new(HistoryManager::new());
    let registered_folder_manager = Arc::new(RegisteredFolderManager::new());
    let factory = Box::new(MockFactory);
    let providers = vec![];
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let dialog_service = Arc::new(MockDialogService::new());
    // Passing a relative name would drop `test_config.toml` and its siblings (`.bak`, etc.) into
    // the test process's current directory = the repository root. Own the temporary directory
    // itself (#1708).
    let temp_config = TempConfig::new();
    let config_store = temp_config.shared();

    let mut state = WindowState::new(
        &config,
        fs.clone(),
        fs.clone(), // shell_fs
        None,       // sharepoint_fs
        history_manager,
        registered_folder_manager,
        config_store,
        factory,
        providers,
        Arc::new(nextfiler::application::archive_encoding::ArchiveEncoding::default()),
        Arc::new(nextfiler::application::archive_password::ArchivePassword::new()),
        notifier.clone(),
        Arc::new(nextfiler::application::job_manager::NoopListDirectoryNotifier),
        Arc::new(nextfiler::application::job_manager::NoopTreeExpansionNotifier),
        Arc::new(nextfiler::application::job_manager::NoopRoleResolvedNotifier),
        Arc::new(nextfiler::application::job_manager::NoopSortDoneNotifier),
        Arc::new(nextfiler::application::job_manager::NoopPreviewReadyNotifier),
        Arc::new(nextfiler::application::job_manager::NoopShortcutResolvedNotifier),
        Arc::new(nextfiler::application::job_manager::NoopDuplicateNameResolvedNotifier),
        Arc::new(nextfiler::application::job_manager::NoopFolderSizeNotifier),
        std::sync::Arc::new(nextfiler::application::auth_services::AuthServices::new()),
        nextfiler::domain::google_export::ExportFormatCell::default(),
        None, // onedrive_business_fs
        None, // onedrive_personal_fs
        None, // google_drive_fs
        None, // dropbox_fs
        None, // box_fs
    );
    state.services.dialog_service = dialog_service.clone();

    // Setup JobManager with mock
    let job_manager = JobManager::new(notifier.clone());
    state.services.job_manager = Some(job_manager);

    (state, fs, dialog_service, notifier, temp_config)
}

#[test]
fn test_handle_file_op_complete_success() {
    let (mut state, _, _, _config) = setup_window_state();
    state.ui.processing_tasks_count = 1;

    // Simulate completion with success
    let payload = CompletePayload {
        subjects: None,
        job_id: JobId::from_raw(1),
        op_type: file_op::DELETE_ITEMS,
        result: Ok(()),
        transfer_undo: None,
        transfer_report: None,
    };
    FileOperationController::handle_file_op_complete(
        &mut state,
        HWND(std::ptr::null_mut()),
        payload,
    );

    assert_eq!(state.ui.processing_tasks_count, 0);
    assert!(state.ui.progress_dialogs.is_empty());
}

#[test]
fn test_handle_file_op_complete_error() {
    let (mut state, _, dialog_service, _config) = setup_window_state();
    state.ui.processing_tasks_count = 1;

    // Simulate completion with error (AppError::Io)
    let error =
        nextfiler::domain::error::AppError::Io(std::io::Error::other("Something went wrong"));
    let payload = CompletePayload {
        subjects: None,
        job_id: JobId::from_raw(1),
        op_type: file_op::DELETE_ITEMS,
        result: Err(error),
        transfer_undo: None,
        transfer_report: None,
    };

    // The notification became a post of `AppMessage::NotifyUser` (#1957), so run it through to
    // delivery and observe.
    nextfiler::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
        FileOperationController::handle_file_op_complete(s, w, payload);
    });

    assert_eq!(state.ui.processing_tasks_count, 0);

    // Check if error dialog was shown
    let calls = dialog_service.error_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let op_name = nextfiler::fl!("toolbar-delete");
    let expected_title = nextfiler::fl!("error-title-with-op", opname = op_name);
    assert!(calls[0].0.contains(&expected_title));

    // ErrorPresenter constructed message: error-io has message={$message}
    let expected_msg = nextfiler::fl!("error-io", message = "Something went wrong");
    assert_eq!(calls[0].1, expected_msg);
}

/// A completed job is pushed into the in-session history (#2020), and the summary of the target is
/// carried over from the label.
#[test]
fn a_completed_job_is_recorded_into_the_history() {
    let (mut state, _, _, _config) = setup_window_state();
    state.ui.pending_op_labels.insert(
        JobId::from_raw(1),
        nextfiler::presentation::windows::window_state::OpLabel::new("コピー".to_string())
            .with_target("a.txt → D:\\x".to_string()),
    );

    let payload = CompletePayload {
        subjects: None,
        job_id: JobId::from_raw(1),
        op_type: file_op::DELETE_ITEMS,
        result: Ok(()),
        transfer_undo: None,
        transfer_report: None,
    };
    FileOperationController::handle_file_op_complete(
        &mut state,
        HWND(std::ptr::null_mut()),
        payload,
    );

    assert_eq!(state.ui.job_history.len(), 1);
    let record = state.ui.job_history.newest_first().next().unwrap();
    // The kind is the noun from `op_type`, not the progressive form of the label ("Copying...").
    // Only the target comes from the label.
    assert_eq!(record.operation, nextfiler::fl!("toolbar-delete"));
    assert_eq!(record.target, "a.txt → D:\\x");
    assert_eq!(
        record.outcome,
        nextfiler::presentation::components::job_history::JobOutcome::Succeeded
    );
    assert_eq!(record.detail, "");
    assert!(state.ui.pending_op_labels.is_empty());
}

/// A failed job keeps in the history the same error message that was shown in the notification.
#[test]
fn a_failed_job_keeps_its_error_message_in_the_history() {
    let (mut state, _, _, _config) = setup_window_state();

    let error =
        nextfiler::domain::error::AppError::Io(std::io::Error::other("Something went wrong"));
    let payload = CompletePayload {
        subjects: None,
        job_id: JobId::from_raw(1),
        op_type: file_op::DELETE_ITEMS,
        result: Err(error),
        transfer_undo: None,
        transfer_report: None,
    };

    // The error notification is a post of `AppMessage::NotifyUser` (#1957), so run it through to
    // delivery.
    nextfiler::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
        FileOperationController::handle_file_op_complete(s, w, payload);
    });

    assert_eq!(state.ui.job_history.len(), 1);
    let record = state.ui.job_history.newest_first().next().unwrap();
    assert_eq!(
        record.outcome,
        nextfiler::presentation::components::job_history::JobOutcome::Failed
    );
    let expected = nextfiler::fl!("error-io", message = "Something went wrong");
    assert_eq!(record.detail, expected);
}

/// A canceled job is recorded as Cancelled, and no error message is kept.
#[test]
fn a_cancelled_job_is_recorded_as_cancelled() {
    let (mut state, _, _, _config) = setup_window_state();

    let payload = CompletePayload {
        subjects: None,
        job_id: JobId::from_raw(1),
        op_type: file_op::DELETE_ITEMS,
        result: Err(nextfiler::domain::error::AppError::OperationCancelled),
        transfer_undo: None,
        transfer_report: None,
    };
    FileOperationController::handle_file_op_complete(
        &mut state,
        HWND(std::ptr::null_mut()),
        payload,
    );

    assert_eq!(state.ui.job_history.len(), 1);
    let record = state.ui.job_history.newest_first().next().unwrap();
    assert_eq!(
        record.outcome,
        nextfiler::presentation::components::job_history::JobOutcome::Cancelled
    );
    assert_eq!(record.detail, "");
}

/// A transfer that succeeded with a report of items left uncarried is recorded as Incomplete, and
/// the item names appear in the details.
#[test]
fn a_transfer_with_unfinished_items_is_recorded_as_incomplete() {
    let (mut state, _, _, _config) = setup_window_state();

    let payload = CompletePayload {
        subjects: None,
        job_id: JobId::from_raw(1),
        op_type: file_op::COPY_ITEMS,
        result: Ok(()),
        transfer_undo: None,
        transfer_report: Some(nextfiler::application::job_manager::TransferReport {
            unfinished: vec![nextfiler::domain::file_system::UnfinishedItem::from_path(
                PathBuf::from("C:\\test\\a.txt"),
                nextfiler::domain::file_system::UnfinishedKind::Skipped,
            )],
            unfinished_src_fs: vec![],
            sources: vec![],
            nothing_matched: false,
        }),
    };
    FileOperationController::handle_file_op_complete(
        &mut state,
        HWND(std::ptr::null_mut()),
        payload,
    );

    assert_eq!(state.ui.job_history.len(), 1);
    let record = state.ui.job_history.newest_first().next().unwrap();
    assert_eq!(
        record.outcome,
        nextfiler::presentation::components::job_history::JobOutcome::Incomplete
    );
    assert!(
        record.detail.contains("a.txt"),
        "the item name does not appear in the details: {:?}",
        record.detail
    );
}

/// Even if a canceled transfer reports items left uncarried, the outcome stays "Canceled" (it does
/// not turn into "Incomplete"). It was the user who stopped it, and the report is merely a
/// by-product. The items are kept in the details.
#[test]
fn a_cancelled_transfer_with_a_report_is_still_recorded_as_cancelled() {
    let (mut state, _, _, _config) = setup_window_state();
    let payload = CompletePayload {
        subjects: None,
        job_id: JobId::from_raw(1),
        op_type: file_op::COPY_ITEMS,
        result: Err(nextfiler::domain::error::AppError::OperationCancelled),
        transfer_undo: None,
        transfer_report: Some(nextfiler::application::job_manager::TransferReport {
            unfinished: vec![nextfiler::domain::file_system::UnfinishedItem::from_path(
                std::path::PathBuf::from("C:\\test\\a.txt"),
                nextfiler::domain::file_system::UnfinishedKind::Skipped,
            )],
            unfinished_src_fs: vec![],
            sources: vec![],
            nothing_matched: false,
        }),
    };
    FileOperationController::handle_file_op_complete(
        &mut state,
        HWND(std::ptr::null_mut()),
        payload,
    );

    let record = state.ui.job_history.newest_first().next().unwrap();
    assert_eq!(
        record.outcome,
        nextfiler::presentation::components::job_history::JobOutcome::Cancelled
    );
    assert!(
        record.detail.contains("a.txt"),
        "items reported even on cancellation are kept in the details: {:?}",
        record.detail
    );
}

/// Applying view settings to a subtree (#485) can fail on the UI side at saving even when the scan
/// job is `Ok`. That failure is also kept in the history as "Failed", with the same message as the
/// failure dialog (PR#2065 review P2).
#[test]
fn a_view_props_save_failure_is_recorded_as_failed_not_succeeded() {
    use nextfiler::domain::config::{AppConfig, ConfigStore};

    struct FailingConfigStore;
    impl ConfigStore for FailingConfigStore {
        fn load(&self) -> AppConfig {
            AppConfig::default()
        }
        fn save(&self, _config: &AppConfig) -> Result<(), Box<dyn std::error::Error>> {
            Err("disk full".into())
        }
    }

    let (mut state, _, dialog_service, _config) = setup_window_state();
    state.services.config_repository = Some(Arc::new(FailingConfigStore));
    state.ui.pending_apply_view_props.insert(
        JobId::from_raw(1),
        (
            Arc::new(std::sync::Mutex::new(vec![
                "file:///C:/test/sub".to_string(),
            ])),
            nextfiler::domain::config::ViewProperties::default(),
        ),
    );

    let payload = CompletePayload {
        subjects: None,
        job_id: JobId::from_raw(1),
        op_type: file_op::APPLY_VIEW_PROPS,
        result: Ok(()),
        transfer_undo: None,
        transfer_report: None,
    };
    nextfiler::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
        FileOperationController::handle_file_op_complete(s, w, payload);
    });

    // The failure dialog is shown (existing behavior).
    let calls = dialog_service.error_calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "the save-failure dialog was not shown");
    let shown = calls[0].1.clone();
    drop(calls);

    let record = state.ui.job_history.newest_first().next().unwrap();
    assert_eq!(
        record.outcome,
        nextfiler::presentation::components::job_history::JobOutcome::Failed,
        "nothing was saved, yet the history says \"Succeeded\""
    );
    assert_eq!(
        record.detail, shown,
        "the message in the history differs from the message in the failure dialog"
    );
}

/// The `Dedicated` completion route (internal read jobs) does not go into the history.
#[test]
fn dedicated_jobs_are_not_recorded() {
    let (mut state, _, _, _config) = setup_window_state();

    let payload = CompletePayload {
        subjects: None,
        job_id: JobId::from_raw(1),
        op_type: file_op::LIST_DIR,
        result: Ok(()),
        transfer_undo: None,
        transfer_report: None,
    };
    FileOperationController::handle_file_op_complete(
        &mut state,
        HWND(std::ptr::null_mut()),
        payload,
    );

    assert_eq!(state.ui.job_history.len(), 0);
}

/// Even a job without a label is kept in the history under the default name looked up from
/// `op_type`.
#[test]
fn a_job_without_a_label_is_recorded_with_the_op_name() {
    let (mut state, _, _, _config) = setup_window_state();

    let payload = CompletePayload {
        subjects: None,
        job_id: JobId::from_raw(1),
        op_type: file_op::DELETE_ITEMS,
        result: Ok(()),
        transfer_undo: None,
        transfer_report: None,
    };
    FileOperationController::handle_file_op_complete(
        &mut state,
        HWND(std::ptr::null_mut()),
        payload,
    );

    assert_eq!(state.ui.job_history.len(), 1);
    let record = state.ui.job_history.newest_first().next().unwrap();
    assert_eq!(record.operation, nextfiler::fl!("toolbar-delete"));
}

#[test]
fn test_handle_delete_paths_triggers_service() {
    let (mut state, fs, dialog_service, notifier, _config) = setup_window_state_with_notifier();
    let items = vec![(
        PathBuf::from("C:\\test\\file1.txt"),
        "file1.txt".to_string(),
    )];

    // Confirm dialog should be accepted
    dialog_service.push_delete_confirm_result(true);

    with_modal_pump(&mut state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(s, items.clone(), fs.clone(), w, false)
    });

    assert_eq!(state.ui.processing_tasks_count, 1);

    // Wait for the JobManager's asynchronous execution to complete
    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    // Confirm that the delete request was recorded in the MockFileSystem
    let calls = fs.get_calls();
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, nextfiler::tests::mocks::CallLog::DeleteItems(_)))
    );
}

/// Permanent deletion (#862) tells the confirmation dialog it is permanent, and calls
/// `delete_items_permanently`.
#[test]
fn test_handle_delete_paths_permanent_uses_permanent_delete() {
    let (mut state, fs, dialog_service, notifier, _config) = setup_window_state_with_notifier();
    let items = vec![(
        PathBuf::from("C:\\test\\file1.txt"),
        "file1.txt".to_string(),
    )];

    dialog_service.push_delete_confirm_result(true);

    with_modal_pump(&mut state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(s, items.clone(), fs.clone(), w, true)
    });

    // A confirmation dialog with different wording from ordinary deletion is shown
    assert_eq!(
        *dialog_service.delete_confirm_permanent.lock().unwrap(),
        Some(true)
    );

    // Wait for the JobManager's asynchronous execution to complete (the op_type of permanent
    // deletion is also DELETE_ITEMS)
    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let calls = fs.get_calls();
    assert!(
        calls.iter().any(|c| matches!(
            c,
            nextfiler::tests::mocks::CallLog::DeleteItemsPermanently(_)
        )),
        "permanent deletion should call delete_items_permanently"
    );
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, nextfiler::tests::mocks::CallLog::DeleteItems(_))),
        "permanent deletion must not call delete_items, which sends to the Recycle Bin"
    );
}

/// On a file system that cannot guarantee permanent deletion (where deletion goes to the
/// server-side Recycle Bin, as with OneDrive/SharePoint/Box/Dropbox), Shift+Delete falls to
/// ordinary deletion (#862). It does not lie with "cannot be undone".
#[test]
fn test_permanent_delete_falls_back_on_unsupported_fs() {
    let (mut state, fs, dialog_service, notifier, _config) = setup_window_state_with_notifier();
    fs.set_permanent_delete_support(false);
    let items = vec![(
        PathBuf::from("C:\\test\\file1.txt"),
        "file1.txt".to_string(),
    )];

    dialog_service.push_delete_confirm_result(true);

    with_modal_pump(&mut state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(s, items, fs.clone(), w, true)
    });

    // The confirmation dialog is shown with the wording of ordinary deletion.
    assert_eq!(
        *dialog_service.delete_confirm_permanent.lock().unwrap(),
        Some(false)
    );
    // The Undo context is also registered as an ordinary deletion (however, the `Delete` record
    // finalized on completion cannot capture the path inside the Recycle Bin on these file
    // systems, so `trash_paths` is empty = not undoable).
    assert_eq!(state.ui.undo.pending.len(), 1);

    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let calls = fs.get_calls();
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, nextfiler::tests::mocks::CallLog::DeleteItems(_))),
        "on an unsupported file system the ordinary delete_items is called"
    );
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            nextfiler::tests::mocks::CallLog::DeleteItemsPermanently(_)
        )),
        "delete_items_permanently must not be thrown at an unsupported file system"
    );
}

/// `..` (which points to the parent folder itself) is dropped from the deletion targets. It is
/// especially fatal because with permanent deletion it does not even remain in the Recycle Bin
/// (#862 / the hole has the same origin as #935, the fallback of `get_selected_items`).
#[test]
fn test_delete_skips_parent_dir_entry() {
    let (mut state, fs, dialog_service, _config) = setup_window_state();
    // The FileItem of `..` has a path that is the parent folder itself.
    let items = vec![(PathBuf::from("C:\\test"), "..".to_string())];

    dialog_service.push_delete_confirm_result(true);

    with_modal_pump(&mut state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(s, items, fs.clone(), w, true)
    });

    // Not even the confirmation dialog is shown, and no job is submitted.
    assert!(
        dialog_service
            .delete_confirm_permanent
            .lock()
            .unwrap()
            .is_none(),
        "the confirmation dialog must not be shown for a selection of only `..`"
    );
    assert_eq!(state.ui.processing_tasks_count, 0);

    // Job submission (`request_*` → `JobManager::submit`) is a synchronous call, so if there is
    // no job by the time it returns from the deletion entry point, the file system is never
    // touched afterward. No waiting is needed (= this verification needs no wait time).
    assert!(
        fs.get_calls().is_empty(),
        "`..` must not be handed to the file system"
    );
}

/// Permanent deletion cannot be restored, so it registers no `ForwardDelete` context (= not an
/// Undo target. #862).
#[test]
fn test_permanent_delete_registers_no_undo_context() {
    let (mut state, fs, dialog_service, _config) = setup_window_state();
    let items = vec![(
        PathBuf::from("C:\\test\\file1.txt"),
        "file1.txt".to_string(),
    )];

    dialog_service.push_delete_confirm_result(true);
    dialog_service.push_delete_confirm_result(true);

    // First confirm that ordinary deletion pushes an Undo context, as the baseline for contrast.
    with_modal_pump(&mut state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(s, items.clone(), fs.clone(), w, false)
    });
    assert_eq!(state.ui.undo.pending.len(), 1);
    state.ui.undo.pending.clear();

    with_modal_pump(&mut state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(s, items, fs.clone(), w, true)
    });

    assert!(
        state.ui.undo.pending.is_empty(),
        "permanent deletion should not register an Undo context"
    );
    assert!(state.ui.undo.undo_stack.is_empty());
}

#[test]
fn test_handle_file_op_progress_creates_dialog() {
    let (mut state, _, _, _config) = setup_window_state();
    assert!(state.ui.progress_dialogs.is_empty());

    let payload = ProgressPayload {
        job_id: JobId::from_raw(1),
        info: nextfiler::domain::file_system::ProgressInfo {
            total_items: 10,
            processed_items: 2,
            total_bytes: 1000,
            processed_bytes: 200,
            current_item_name: "file.txt".to_string(),
            byte_scope: nextfiler::domain::file_system::ByteProgressScope::Item,
        },
    };

    FileOperationController::handle_file_op_progress(
        &mut state,
        HWND(std::ptr::null_mut()),
        payload,
    );

    assert!(state.ui.progress_dialogs.contains_key(&JobId::from_raw(1)));
}

/// Every time progress arrives, it is wired to the speed / remaining-time line (#904).
///
/// Whether an estimate is possible (= whether the contents are empty) depends on the time, so it
/// is not asked. What is pinned here is that **`set_rate` is called every time**. If it stops
/// being called, an old speed stays on a stalled transfer (this call is the only route that
/// clears the line).
#[test]
fn test_handle_file_op_progress_updates_the_rate_line() {
    let (mut state, _, dialog_service, _config) = setup_window_state();

    for processed in [200u64, 400] {
        FileOperationController::handle_file_op_progress(
            &mut state,
            HWND(std::ptr::null_mut()),
            ProgressPayload {
                job_id: JobId::from_raw(1),
                info: nextfiler::domain::file_system::ProgressInfo {
                    total_items: 1,
                    processed_items: 0,
                    total_bytes: 1000,
                    processed_bytes: processed,
                    current_item_name: "file.txt".to_string(),
                    byte_scope: nextfiler::domain::file_system::ByteProgressScope::Job,
                },
            },
        );
    }

    let texts = dialog_service.progress_rate_texts.lock().unwrap().clone();
    assert_eq!(
        texts.len(),
        2,
        "the line is not updated at every progress: {texts:?}"
    );
}

#[test]
fn test_close_last_tab_dual_pane_left() {
    let (mut state, fs, _dialog_service, _config) = setup_window_state();

    // Manually setup dual-pane state to avoid real Win32 calls failing
    let factory = Box::new(MockFactory);
    let providers = vec![];
    let pane2 = nextfiler::presentation::components::pane::Pane::new(
        nextfiler::domain::virtual_path::VirtualPath::Physical(PathBuf::from("D:\\")),
        fs.clone(),
        fs.clone(),
        std::sync::Arc::new(nextfiler::application::navigator::CloudFileSystems::new()),
        std::sync::Arc::new(nextfiler::application::auth_services::AuthServices::new()),
        std::sync::Arc::new(nextfiler::infrastructure::sftp_filesystem::SftpConnections::new()),
        std::sync::Arc::new(nextfiler::infrastructure::ftp_filesystem::FtpConnections::new()),
        std::sync::Arc::new(nextfiler::infrastructure::webdav_filesystem::WebDavConnections::new()),
        std::sync::Arc::new(nextfiler::infrastructure::s3_filesystem::S3Connections::new()),
        std::sync::Arc::new(
            nextfiler::infrastructure::seafile_filesystem::SeafileConnections::new(),
        ),
        std::sync::Arc::new(nextfiler::infrastructure::mega_filesystem::MegaConnections::new()),
        std::sync::Arc::new(nextfiler::infrastructure::wpd_filesystem::WpdDevices::new()),
        factory.clone_box(),
        providers.clone(),
        state.services.tab_decoration_manager.clone(),
    );
    state.ui.pane_manager.panes.push(pane2);
    assert_eq!(state.ui.pane_manager.panes.len(), 2);
    assert_eq!(
        state.ui.pane_manager.panes[1].tabs[0]
            .navigator
            .get_current_path()
            .address_bar_path(),
        "D:\\"
    );

    // Close the last tab of Pane 0 (Left)
    PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 0, LPARAM(0));

    // Verify
    assert_eq!(state.ui.pane_manager.panes.len(), 1);
    // The remaining pane should be the one that was at index 1 (D:\)
    assert_eq!(
        state.ui.pane_manager.panes[0].tabs[0]
            .navigator
            .get_current_path()
            .address_bar_path(),
        "D:\\"
    );
}

#[test]
fn test_close_last_tab_dual_pane_right() {
    let (mut state, fs, _dialog_service, _config) = setup_window_state();

    let factory = Box::new(MockFactory);
    let providers = vec![];
    let pane2 = nextfiler::presentation::components::pane::Pane::new(
        nextfiler::domain::virtual_path::VirtualPath::Physical(PathBuf::from("D:\\")),
        fs.clone(),
        fs.clone(),
        std::sync::Arc::new(nextfiler::application::navigator::CloudFileSystems::new()),
        std::sync::Arc::new(nextfiler::application::auth_services::AuthServices::new()),
        std::sync::Arc::new(nextfiler::infrastructure::sftp_filesystem::SftpConnections::new()),
        std::sync::Arc::new(nextfiler::infrastructure::ftp_filesystem::FtpConnections::new()),
        std::sync::Arc::new(nextfiler::infrastructure::webdav_filesystem::WebDavConnections::new()),
        std::sync::Arc::new(nextfiler::infrastructure::s3_filesystem::S3Connections::new()),
        std::sync::Arc::new(
            nextfiler::infrastructure::seafile_filesystem::SeafileConnections::new(),
        ),
        std::sync::Arc::new(nextfiler::infrastructure::mega_filesystem::MegaConnections::new()),
        std::sync::Arc::new(nextfiler::infrastructure::wpd_filesystem::WpdDevices::new()),
        factory.clone_box(),
        providers.clone(),
        state.services.tab_decoration_manager.clone(),
    );
    state.ui.pane_manager.panes.push(pane2);
    assert_eq!(state.ui.pane_manager.panes.len(), 2);

    // Close the last tab of Pane 1 (Right)
    PaneLifecycleController::close_tab(&mut state, HWND(std::ptr::null_mut()), 1, LPARAM(0));

    // Verify
    assert_eq!(state.ui.pane_manager.panes.len(), 1);
    // The remaining pane should be the one that was at index 0 (C:\test)
    assert_eq!(
        state.ui.pane_manager.panes[0].tabs[0]
            .navigator
            .get_current_path()
            .address_bar_path(),
        "C:\\"
    );
}

// ===== Multiple windows (#798): the shared services and where to open =====

/// The material for building the `WindowState` of 2 windows. It builds one `SharedServices`, and
/// makes the notifiers separate entities per window (the product also has a separate
/// `FileOperationWindowsNotifier` per HWND).
fn setup_shared() -> (
    Arc<nextfiler::presentation::windows::shared_services::SharedServices>,
    AppConfig,
    TempConfig,
) {
    nextfiler::tests::i18n::init_i18n();
    let config = AppConfig::default();
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
    let temp_config = TempConfig::new();
    let shared = Arc::new(
        nextfiler::presentation::windows::shared_services::SharedServices::new(
            &config,
            fs.clone(),
            fs,
            Arc::new(HistoryManager::new()),
            Arc::new(RegisteredFolderManager::new()),
            temp_config.shared(),
            Box::new(MockFactory),
            vec![],
            Arc::new(nextfiler::application::archive_encoding::ArchiveEncoding::default()),
            Arc::new(nextfiler::application::archive_password::ArchivePassword::new()),
            Arc::new(nextfiler::application::auth_services::AuthServices::new()),
            nextfiler::domain::google_export::ExportFormatCell::default(),
            nextfiler::presentation::windows::shared_services::CloudSeeds::default(),
        ),
    );
    (shared, config, temp_config)
}

fn window_notifiers() -> nextfiler::presentation::windows::window_state::WindowNotifiers {
    use nextfiler::application::job_manager::*;
    nextfiler::presentation::windows::window_state::WindowNotifiers {
        file_operation: Arc::new(CapturingFileOperationNotifier::new()),
        list_directory: Arc::new(NoopListDirectoryNotifier),
        tree_expansion: Arc::new(NoopTreeExpansionNotifier),
        role_resolved: Arc::new(NoopRoleResolvedNotifier),
        sort_done: Arc::new(NoopSortDoneNotifier),
        preview_ready: Arc::new(NoopPreviewReadyNotifier),
        shortcut_resolved: Arc::new(NoopShortcutResolvedNotifier),
        duplicate_name_resolved: Arc::new(NoopDuplicateNameResolvedNotifier),
        folder_size: Arc::new(NoopFolderSizeNotifier),
        metadata_scan: Arc::new(NoopMetadataScanNotifier),
        info_metadata: Arc::new(NoopInfoMetadataNotifier),
        info_links: Arc::new(NoopInfoLinksNotifier),
    }
}

/// Two windows built from the same `SharedServices` hold the cloud FS store, the tag table and the
/// connection store as **the same entity**. It fails when the shared holder is duplicated per
/// window — for tags, each window reads `tags.toml`, and the window that saved last erases the
/// other's attach/detach.
#[test]
fn two_windows_share_one_tag_manager_and_cloud_fs() {
    use nextfiler::presentation::windows::window_state::WindowOpen;
    let (shared, config, _temp_config) = setup_shared();
    let a = WindowState::with_shared(
        &config,
        shared.clone(),
        window_notifiers(),
        WindowOpen::Startup,
    );
    let b = WindowState::with_shared(
        &config,
        shared.clone(),
        window_notifiers(),
        WindowOpen::Startup,
    );

    assert!(Arc::ptr_eq(&a.services.cloud_fs, &b.services.cloud_fs));
    assert!(Arc::ptr_eq(&a.services.cloud_fs, &shared.cloud_fs));
    let tag_a = a
        .services
        .cloud_fs
        .tag_manager()
        .expect("tag manager seeded");
    let tag_b = b
        .services
        .cloud_fs
        .tag_manager()
        .expect("tag manager seeded");
    assert!(Arc::ptr_eq(&tag_a, &tag_b));
    assert!(Arc::ptr_eq(
        &a.services.sftp_connections,
        &b.services.sftp_connections
    ));
    assert!(Arc::ptr_eq(
        &a.services.history_manager,
        &b.services.history_manager
    ));
    // What belongs to a window is separate per window. A notifier holds an HWND, so it must not be
    // shared.
    assert!(!Arc::ptr_eq(
        &a.services.file_operation_notifier,
        &b.services.file_operation_notifier
    ));
}

/// A window built with `WindowOpen::Tabs` starts with the given tab list itself in the left pane.
/// It fails when it goes through the config's startup decision (restore / fixed / home) — the
/// "new window" would open with the previous session's tabs instead of the current location.
#[test]
fn window_open_tabs_seeds_left_pane_with_given_paths() {
    use nextfiler::domain::virtual_path::VirtualPath;
    use nextfiler::presentation::windows::window_state::WindowOpen;
    use nextfiler::presentation::windows::window_state::startup_tabs::{StartupTab, StartupTabs};
    let (shared, config, _temp_config) = setup_shared();
    let tabs = StartupTabs {
        tabs: vec![
            StartupTab::unlocked(VirtualPath::from_physical(PathBuf::from("C:\\test"))),
            StartupTab::unlocked(VirtualPath::from_physical(PathBuf::from("C:\\"))),
        ],
        active_index: 1,
    };
    let state =
        WindowState::with_shared(&config, shared, window_notifiers(), WindowOpen::Tabs(tabs));

    let pane = &state.ui.pane_manager.panes[0];
    let paths: Vec<String> = pane
        .tabs
        .iter()
        .map(|t| t.navigator.get_current_path().address_bar_path())
        .collect();
    assert_eq!(paths, vec!["C:\\test".to_string(), "C:\\".to_string()]);
    assert_eq!(pane.active_tab_index(), 1);
    // The right pane follows the config (the default is a single pane).
    assert_eq!(state.ui.pane_manager.panes.len(), 1);
}
