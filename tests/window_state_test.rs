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

/// 設定ファイルの入れ物も返す。**呼び出し側はテストの終わりまで持ち続けること**——
/// 落とすと `ConfigRepository` の書き込み先ごと消える（#1708）。
fn setup_window_state() -> (
    WindowState,
    Arc<MockFileSystem>,
    Arc<MockDialogService>,
    TempConfig,
) {
    let (state, fs, dialog_service, _notifier, temp_config) = setup_window_state_with_notifier();
    (state, fs, dialog_service, temp_config)
}

/// ジョブの完了通知先も返す `setup_window_state`。JobManager の非同期実行の完了を
/// 待ち合わせるテスト（`CapturingFileOperationNotifier::wait_for_completion`）はこちらを使う。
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
    // 相対名を渡すと `test_config.toml` とその兄弟（`.bak` など）がテストプロセスの
    // カレントディレクトリ＝リポジトリルートへ落ちる。一時ディレクトリごと所有する（#1708）。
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

    // 通知は `AppMessage::NotifyUser` の投函になった（#1957）ので、配送まで回して観測する。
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

/// 完了したジョブがセッション内履歴（#2020）へ積まれ、対象の要約はラベルから引き継がれる。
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
    // 種別はラベルの進行形（「コピー中...」）ではなく `op_type` の名詞。ラベルからは対象だけ。
    assert_eq!(record.operation, nextfiler::fl!("toolbar-delete"));
    assert_eq!(record.target, "a.txt → D:\\x");
    assert_eq!(
        record.outcome,
        nextfiler::presentation::components::job_history::JobOutcome::Succeeded
    );
    assert_eq!(record.detail, "");
    assert!(state.ui.pending_op_labels.is_empty());
}

/// 失敗したジョブは、通知に出したのと同じエラー本文を履歴にも残す。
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

    // エラー通知は `AppMessage::NotifyUser` の投函になる（#1957）ので配送まで回す。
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

/// キャンセルされたジョブは Cancelled として記録され、エラー本文は残らない。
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

/// 運ばれなかった項目の報告つきで成功した転送は Incomplete として記録され、詳細に項目名が載る。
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
        "詳細に項目名が載っていない: {:?}",
        record.detail
    );
}

/// 中止された転送が運ばれなかった項目を報せてきても、結末は「中止」のまま（「一部未転送」に
/// 化けない）。止めたのは利用者で、報告はその副産物にすぎない。詳細には項目を残す。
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
        "中止でも報告された項目は詳細に残す: {:?}",
        record.detail
    );
}

/// ビュー設定のサブツリー適用（#485）は、走査ジョブが `Ok` でも UI 側の保存が失敗しうる。
/// その失敗は履歴でも「失敗」として、失敗ダイアログと同じ本文つきで残る（PR#2065 レビュー P2）。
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

    // 失敗ダイアログは出ている（既存の挙動）。
    let calls = dialog_service.error_calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "保存失敗のダイアログが出ていない");
    let shown = calls[0].1.clone();
    drop(calls);

    let record = state.ui.job_history.newest_first().next().unwrap();
    assert_eq!(
        record.outcome,
        nextfiler::presentation::components::job_history::JobOutcome::Failed,
        "1 件も保存されていないのに履歴が「成功」になっている"
    );
    assert_eq!(
        record.detail, shown,
        "履歴の本文が失敗ダイアログの本文と違う"
    );
}

/// `Dedicated` 完了経路（内部の読み取りジョブ）は履歴に載らない。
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

/// ラベルの無いジョブでも、`op_type` から引いた既定名で履歴に残る。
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

    // JobManager の非同期実行の完了を待つ
    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    // MockFileSystem に削除リクエストが記録されていることを確認
    let calls = fs.get_calls();
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, nextfiler::tests::mocks::CallLog::DeleteItems(_)))
    );
}

/// 恒久削除（#862）は確認ダイアログへ permanent を伝え、`delete_items_permanently` を呼ぶ。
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

    // 通常削除とは別文言の確認ダイアログが出ていること
    assert_eq!(
        *dialog_service.delete_confirm_permanent.lock().unwrap(),
        Some(true)
    );

    // JobManager の非同期実行の完了を待つ（恒久削除も op_type は DELETE_ITEMS）
    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let calls = fs.get_calls();
    assert!(
        calls.iter().any(|c| matches!(
            c,
            nextfiler::tests::mocks::CallLog::DeleteItemsPermanently(_)
        )),
        "恒久削除は delete_items_permanently を呼ぶべき"
    );
    assert!(
        !calls
            .iter()
            .any(|c| matches!(c, nextfiler::tests::mocks::CallLog::DeleteItems(_))),
        "恒久削除でごみ箱送りの delete_items を呼んではいけない"
    );
}

/// 恒久削除を保証できない FS（OneDrive/SharePoint/Box/Dropbox のように削除がサーバー側の
/// ごみ箱行き）では、Shift+Delete を通常削除へ倒す（#862）。「元に戻せません」と嘘をつかない。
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

    // 確認ダイアログは通常削除の文言で出す。
    assert_eq!(
        *dialog_service.delete_confirm_permanent.lock().unwrap(),
        Some(false)
    );
    // Undo 文脈も通常削除として登録される（ただし完了時に確定する `Delete` レコードは
    // これらの FS ではごみ箱内パスを捕捉できず `trash_paths` 空＝Undo 不可になる）。
    assert_eq!(state.ui.undo.pending.len(), 1);

    notifier.wait_for_completion(file_op::DELETE_ITEMS);

    let calls = fs.get_calls();
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, nextfiler::tests::mocks::CallLog::DeleteItems(_))),
        "非対応 FS では通常の delete_items を呼ぶ"
    );
    assert!(
        !calls.iter().any(|c| matches!(
            c,
            nextfiler::tests::mocks::CallLog::DeleteItemsPermanently(_)
        )),
        "非対応 FS へ delete_items_permanently を投げてはいけない"
    );
}

/// `..`（親フォルダー自身を指す）は削除対象から落とす。恒久削除ではごみ箱にも残らないため
/// 特に致命的（#862 / 穴の出所は #935 と同じ `get_selected_items` のフォールバック）。
#[test]
fn test_delete_skips_parent_dir_entry() {
    let (mut state, fs, dialog_service, _config) = setup_window_state();
    // `..` の FileItem は path が親フォルダー自身になる。
    let items = vec![(PathBuf::from("C:\\test"), "..".to_string())];

    dialog_service.push_delete_confirm_result(true);

    with_modal_pump(&mut state, |s, w| {
        FileOperationController::handle_delete_paths_with_fs(s, items, fs.clone(), w, true)
    });

    // 確認ダイアログすら出さず、ジョブも投入しない。
    assert!(
        dialog_service
            .delete_confirm_permanent
            .lock()
            .unwrap()
            .is_none(),
        "`..` だけの選択では確認ダイアログを出さない"
    );
    assert_eq!(state.ui.processing_tasks_count, 0);

    // ジョブ投入（`request_*` → `JobManager::submit`）は同期呼び出しなので、
    // 削除の入口から戻った時点でジョブが無ければ、以後 FS が触られることはない。
    // 待ち合わせは不要（＝この検証に待ち時間は要らない）。
    assert!(fs.get_calls().is_empty(), "`..` を FS へ渡してはいけない");
}

/// 恒久削除は復元できないため `ForwardDelete` 文脈を登録しない（＝Undo 対象外。#862）。
#[test]
fn test_permanent_delete_registers_no_undo_context() {
    let (mut state, fs, dialog_service, _config) = setup_window_state();
    let items = vec![(
        PathBuf::from("C:\\test\\file1.txt"),
        "file1.txt".to_string(),
    )];

    dialog_service.push_delete_confirm_result(true);
    dialog_service.push_delete_confirm_result(true);

    // まず通常削除では Undo 文脈が積まれることを確かめ、対比の基準とする。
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
        "恒久削除は Undo 文脈を登録しないべき"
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

/// 進捗が届くたびに速度・残り時間の行へ配線されていること（#904）。
///
/// 推定できるかどうか（＝中身が空か）は時刻に依存するので問わない。ここで固定するのは
/// **毎回 `set_rate` が呼ばれる**こと。呼ばれなくなると、止まった転送に古い速度が
/// 残り続ける（行を消す唯一の経路がこの呼び出し）。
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
    assert_eq!(texts.len(), 2, "進捗のたびに行を更新していない: {texts:?}");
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

// ===== マルチウィンドウ（#798）: 共有サービス群と開く場所 =====

/// 2 枚の窓ぶんの `WindowState` を組む材料。`SharedServices` を 1 つ組み、通知先は窓ごとに
/// 別の実体にする（製品も HWND ごとに別の `FileOperationWindowsNotifier` を持つ）。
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
    }
}

/// 同じ `SharedServices` から組んだ 2 枚の窓は、クラウド FS 保管庫・タグ表・接続保管庫を
/// **同じ実体**として持つ。落ちるのは共有ホルダーが窓ごとに複製されたとき——タグなら
/// 窓ごとに `tags.toml` を読み、最後に保存した窓が他方の付け外しを消す。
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
    // 窓の物は窓ごとに別。通知先は HWND を握るので共有してはいけない。
    assert!(!Arc::ptr_eq(
        &a.services.file_operation_notifier,
        &b.services.file_operation_notifier
    ));
}

/// `WindowOpen::Tabs` で建てた窓は、左ペインを与えられたタブ列そのもので始める。
/// 落ちるのは config の起動時の判断（復元 / 固定 / ホーム）を通してしまったとき——
/// 「新しいウィンドウ」が現在地ではなく前回セッションのタブ列で開く。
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
    // 右ペインは config（既定は単一ペイン）に従う。
    assert_eq!(state.ui.pane_manager.panes.len(), 1);
}
