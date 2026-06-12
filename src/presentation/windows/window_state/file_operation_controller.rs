mod context;
mod folder_registration;
mod operations;

use super::file_operation_logic::FileOperationLogic;
use super::undo_controller::UndoController;
use super::{WindowState, layout_controller::LayoutController, pane_controller::PaneController};
use crate::domain::error::AppError;
use crate::presentation::windows::file_operation_notifier::{CompletePayload, ProgressPayload};
use windows::Win32::Foundation::HWND;

pub struct FileOperationController;

impl FileOperationController {
    pub fn handle_file_op_complete(state: &mut WindowState, window: HWND, payload_ptr: isize) {
        if payload_ptr == 0 {
            return;
        }

        // SAFETY: `payload_ptr` は非ゼロであること（直上の if 文で保証）。
        // このポインタは `FileOperationWindowsNotifier::notify_complete` 内の
        // `Box::into_raw(Box::new(CompletePayload))` で生成された。
        // `WM_APP_FILE_OP_COMPLETE` は単一ウィンドウに配送されるため、所有権の移転はちょうど一度だけ行われる。
        let payload = unsafe { recover_boxed_ptr::<CompletePayload>(payload_ptr) };
        let CompletePayload {
            job_id,
            op_type,
            result,
            transfer_undo,
        } = *payload;

        // `ListDirectoryJob` / `TreeExpansionJob` / `RoleResolveJob` (Concurrent レーン) は
        // 専用経路 `WM_APP_LIST_DIR_COMPLETE` / `WM_APP_TREE_EXPAND_COMPLETE` /
        // `WM_APP_ROLE_RESOLVED` で結果データを運ぶため、汎用の進捗ダイアログ・processing
        // カウント・`refresh_ui_after_op` (= refresh_all_panes + sync_tree) には載せない。
        // (run_job が必ず notify_complete を呼ぶための無視ガード)。ここを抜くと、各読み取り系
        // ジョブの完了で全ペイン再列挙が走り、その結果さらに読み取り系ジョブが投入される
        // 無限ループに陥る (#477 で `ROLE_RESOLVE` の漏れにより発生したフリッカの原因)。
        if op_type == crate::presentation::constants::file_op::LIST_DIR
            || op_type == crate::presentation::constants::file_op::TREE_EXPAND
            || op_type == crate::presentation::constants::file_op::ROLE_RESOLVE
        {
            return;
        }

        // Undo 履歴の解決（#541, #560）。前向き/Undo/Redo のスタック移動に加え、copy/move は
        // `transfer_undo`（実際に作られた宛先）から可逆なら Copy/Move レコードを、不可逆なら
        // Opaque を記録し、全操作の厳密逆順を保つ。
        UndoController::handle_completion(state, job_id, op_type, result.is_ok(), transfer_undo);

        state.ui.processing_tasks_count = state.ui.processing_tasks_count.saturating_sub(1);
        state.ui.pending_op_labels.remove(&job_id);
        PaneController::update_status_bar(state);

        if let Err(error) = &result
            && !matches!(error, AppError::OperationCancelled)
        {
            Self::handle_error(state, window, op_type, error);
        }

        // このジョブが保持していたダイアログのみを閉じる。
        // 別ジョブのダイアログが表示中なら、残り件数が減ったのでラベルを更新する。
        if state.ui.progress_dialog_job == Some(job_id) {
            Self::close_progress_dialog(state);
        } else {
            Self::refresh_active_dialog_label(state);
        }
        Self::refresh_ui_after_op(state, window);
    }

    /// 表示中の進捗ダイアログがあれば、現在の残り件数に合わせて操作ラベルを再構成する。
    ///
    /// Exclusive キューへのジョブ投入時・他ジョブ完了時に呼び、残り件数の表示を最新化する。
    pub(super) fn refresh_active_dialog_label(state: &WindowState) {
        if let Some(job_id) = state.ui.progress_dialog_job
            && let Some(dialog) = &state.ui.progress_dialog
        {
            let label = Self::build_operation_label(state, job_id);
            dialog.set_operation_label(&label);
        }
    }

    fn handle_error(state: &mut WindowState, window: HWND, op_type: usize, error: &AppError) {
        let op_name = FileOperationLogic::get_operation_name(op_type);
        let title = crate::fl!("error-title-with-op", opname = op_name);

        crate::presentation::error_notification::ErrorPresenter::show_error(
            state.services.dialog_service.as_ref(),
            Some(window),
            &title,
            error,
        );
    }

    fn close_progress_dialog(state: &mut WindowState) {
        if let Some(mut dialog) = state.ui.progress_dialog.take() {
            dialog.close();
        }
        state.ui.progress_dialog_shown = false;
        state.ui.progress_dialog_job = None;
    }

    pub(self) fn refresh_ui_after_op(state: &mut WindowState, hwnd: HWND) {
        let _ = PaneController::refresh_all_panes(state);
        // ファイル操作後はパス不変でもツリー内容が変わり得るため、強制再同期する。
        crate::presentation::panels::PanelHost::reload(state, hwnd);
        LayoutController::restore_focus(state);
    }

    pub fn handle_file_op_progress(state: &mut WindowState, window: HWND, payload_ptr: isize) {
        if payload_ptr == 0 {
            return;
        }

        // SAFETY: `payload_ptr` は非ゼロであること（直上の if 文で保証）。
        // このポインタは `FileOperationWindowsNotifier::notify_progress` 内の
        // `Box::into_raw(Box::new(ProgressPayload))` で生成された。
        // `WM_APP_FILE_OP_PROGRESS` は単一ウィンドウに配送されるため、所有権の移転はちょうど一度だけ行われる。
        let payload = unsafe { recover_boxed_ptr::<ProgressPayload>(payload_ptr) };
        let job_id = payload.job_id;
        let info = payload.info;

        // 既存ダイアログが別ジョブのものなら無視する。
        // Exclusive レーンは直列実行のため通常は発生しないが、ルーティングの安全策。
        if let Some(existing) = state.ui.progress_dialog_job
            && existing != job_id
        {
            return;
        }

        // total_items == 0 は IFileOperation の初期化通知（スキャン前）なので無視する
        if state.ui.progress_dialog.is_none() && info.total_items > 0 {
            let op = Self::build_operation_label(state, job_id);
            let mut dialog = state.services.dialog_service.create_progress_dialog(
                window,
                info.total_items,
                job_id,
            );
            let title = crate::fl!("progress-dialog-title-default");
            let _ = dialog.show(&title, &op, state.ui.theme_state.h_font.unwrap_or_default());
            state.ui.progress_dialog = Some(dialog);
            state.ui.progress_dialog_job = Some(job_id);
        }

        // 実際の処理が始まったとき（processed > 0 またはファイルサイズが判明）に初めてダイアログを表示する。
        // これにより、上書き確認ダイアログが先に出ている間は進捗ダイアログを非表示にできる。
        // total_bytes > 0 はファイル転送開始時点で true になるため、バッファ経由 FS でも即座に表示できる。
        if (info.processed_items > 0 || info.total_bytes > 0)
            && !state.ui.progress_dialog_shown
            && state.ui.progress_dialog.is_some()
        {
            if let Some(dialog) = &state.ui.progress_dialog {
                dialog.reveal();
            }
            state.ui.progress_dialog_shown = true;
        }

        if let Some(dialog) = &state.ui.progress_dialog {
            dialog.set_progress(&info);
        }
    }

    /// ダイアログに表示する操作ラベルを組み立てる。
    ///
    /// 投入時に保存した操作ラベルへ、Exclusive キューに溜まっている残りジョブ数を付記する
    /// （`進捗の集約` の最小実装）。残り件数 = 処理中ジョブ数 - 1（表示中の自ジョブ）。
    fn build_operation_label(
        state: &WindowState,
        job_id: crate::application::job_manager::JobId,
    ) -> String {
        let base = state
            .ui
            .pending_op_labels
            .get(&job_id)
            .cloned()
            .unwrap_or_default();
        let remaining = state.ui.processing_tasks_count.saturating_sub(1);
        if remaining > 0 {
            format!(
                "{}{}",
                base,
                crate::fl!("progress-remaining-jobs", count = remaining)
            )
        } else {
            base
        }
    }
}

/// Win32 メッセージ（LPARAM）経由で転送されたボックスポインタを所有権付きで回収する。
///
/// # Safety
/// - `ptr` は `Box::into_raw(Box::new(T))` で生成された非ヌルポインタでなければならない。
/// - 型パラメータ `T` は元の `Box` の型と一致しなければならない。
/// - この関数を呼び出した後、`ptr` を再使用してはならない（所有権がムーブされる）。
unsafe fn recover_boxed_ptr<T>(ptr: isize) -> Box<T> {
    // SAFETY: 呼び出し元が上記 Safety 節の前提条件を満たすことを保証する。
    unsafe { Box::from_raw(ptr as *mut T) }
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
    use crate::tests::mocks::service_mock::MockDialogService;
    use crate::tests::mocks::ui_mock::MockViewFactory;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn setup_test_state() -> (WindowState, Arc<MockDialogService>, Arc<MockFileSystem>) {
        let dialog_service = Arc::new(MockDialogService::new());
        let file_system = Arc::new(MockFileSystem::new(vec![]));
        let history_manager = Arc::new(HistoryManager::new());
        let view_factory = Arc::new(MockViewFactory);

        let cloud_fs = Arc::new(crate::application::navigator::CloudFileSystems::new());
        let services = WindowServices {
            job_manager: None,
            auth_service: None,
            onedrive_business_auth_service: None,
            onedrive_personal_auth_service: None,
            google_drive_auth_service: None,
            history_manager: history_manager.clone(),
            registered_folder_manager: Arc::new(
                crate::application::registered_folder_manager::RegisteredFolderManager::new(),
            ),
            config_repository: None,
            file_system: file_system.clone(),
            shell_fs: file_system.clone(),
            cloud_fs: cloud_fs.clone(),
            dropbox_auth_service: None,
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
            role_resolver: Arc::new(crate::application::roles_updater::DefaultRoleResolver),
            archive_factory: Box::new(
                crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl,
            ),
            archive_providers: vec![],
            dialog_service: dialog_service.clone(),
            view_factory,
        };

        let initial_pane = crate::presentation::components::pane::Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            file_system.clone(),
            file_system.clone(),
            cloud_fs.clone(),
            None,
            None,
            None,
            None,
            None, // dropbox_auth_service
            Box::new(crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl),
            vec![],
        );

        let ui = UIState {
            pane_manager: PaneManager::new(initial_pane),
            tree_view_state: TreeViewState::default(),
            layout_state: LayoutState::default(),
            ui_components: UIComponents::default(),
            theme_state: ThemeState::new(crate::presentation::theme::Theme::new(&None)),
            search_state: SearchState::default(),
            processing_tasks_count: 0,
            progress_dialog: None,
            progress_dialog_job: None,
            progress_dialog_shown: false,
            current_op_label: None,
            pending_op_labels: Default::default(),
            last_focused_hwnd: None,
            toast_manager: None,
            roles_updater: crate::application::roles_updater::ViewportRolesUpdater::new(),
            panels: Vec::new(),
            dir_watchers: Vec::new(),
            tree_watch: Default::default(),
            undo: Default::default(),
        };

        (WindowState { ui, services }, dialog_service, file_system)
    }

    #[test]
    fn test_handle_delete_cancel() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Set up selection
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Mock selection empty -> should return early
        FileOperationController::handle_delete_paths(&mut state, window);

        // No dialog should be shown if no paths selected
        assert!(
            dialog_service
                .delete_confirm_results
                .lock()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn test_handle_rename_no_selection() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        FileOperationController::handle_rename_path(&mut state, window);

        // Should return early and not crash
    }

    #[test]
    fn test_handle_delete_cancel_with_selection() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Set up selection
        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "test.txt".to_string(),
            PathBuf::from("C:\\test.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Inject dialog result: false (Cancel)
        dialog_service.push_delete_confirm_result(false);

        FileOperationController::handle_delete_paths(&mut state, window);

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

    /// #463: 削除確認ダイアログには、パス由来の `file_name()` ではなく `FileItem.name`
    /// （実名）が渡る。Google Drive のように path が `gdrive://{id}` で表示名と一致しない
    /// FS でも、不透明な file_id ではなく実ファイル名が表示されることを保証する。
    #[test]
    fn test_handle_delete_uses_display_name_not_path() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Set up selection: 表示名と path が一致しない（GD 相当）アイテム
        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "real_name.txt".to_string(),
            PathBuf::from("gdrive://opaqueid123"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // キャンセルしてもダイアログ呼び出し時の名前は記録される
        dialog_service.push_delete_confirm_result(false);

        FileOperationController::handle_delete_paths(&mut state, window);

        let names = dialog_service.delete_confirm_names.lock().unwrap().clone();
        assert_eq!(names, vec!["real_name.txt".to_string()]);
    }

    #[test]
    fn test_handle_rename_success() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // Set up selection (Exactly 1)
        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "test.txt".to_string(),
            PathBuf::from("C:\\test.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // Mock JobManager to check if request is sent
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        // Inject rename result: Some("new.txt")
        dialog_service.push_rename_result(Some("new.txt".to_string()));

        FileOperationController::handle_rename_path(&mut state, window);

        // Verify task started
        assert_eq!(state.ui.processing_tasks_count, 1);
        assert!(dialog_service.rename_results.lock().unwrap().is_empty());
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
            None,
            None,
            None,
            None,
            None, // dropbox_auth_service
            Box::new(crate::infrastructure::archive_filesystem::ArchiveFileSystemFactoryImpl),
            vec![],
        );
        state.ui.pane_manager.panes.push(pane2);

        // Set up selection in active pane (0)
        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "test.txt".to_string(),
            PathBuf::from("C:\\test.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        state.ui.pane_manager.active_pane_index = 0;

        // Mock JobManager
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        // Attempt Move (transfer) to pane 1 (which also has "C:\")
        FileOperationController::handle_transfer_paths(&mut state, window, true);

        // Verify NO tasks started (early exit)
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_no_selection() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        FileOperationController::handle_transfer_to_registered_folder(&mut state, window, false);

        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_no_folders() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "file.txt".to_string(),
            PathBuf::from("C:\\src\\file.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // 登録フォルダーが空のまま呼び出す
        FileOperationController::handle_transfer_to_registered_folder(&mut state, window, false);

        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_cancel() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        state
            .services
            .registered_folder_manager
            .add("D:\\dest".to_string());

        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "file.txt".to_string(),
            PathBuf::from("C:\\src\\file.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        // ダイアログでキャンセル（None を返す）
        dialog_service.push_registered_folder_result((None, false));

        FileOperationController::handle_transfer_to_registered_folder(&mut state, window, false);

        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    #[test]
    fn test_transfer_to_registered_folder_copy_success() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        state
            .services
            .registered_folder_manager
            .add("D:\\dest".to_string());

        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "file.txt".to_string(),
            PathBuf::from("C:\\src\\file.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        dialog_service.push_registered_folder_result((Some("D:\\dest".to_string()), false));

        FileOperationController::handle_transfer_to_registered_folder(&mut state, window, false);

        assert_eq!(state.ui.processing_tasks_count, 1);
    }

    #[test]
    fn test_transfer_to_registered_folder_move_success() {
        let (mut state, dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        state
            .services
            .registered_folder_manager
            .add("D:\\dest".to_string());

        let pane = &mut state.ui.pane_manager.panes[0];
        let mock_lv = Box::new(crate::tests::mocks::ui_mock::MockListView::new());
        *mock_lv.item_count.lock().unwrap() = 1;
        mock_lv.checked_indices.lock().unwrap().push(0);
        pane.active_tab_mut().list_view = Some(mock_lv);
        pane.active_tab_mut().current_items = vec![crate::domain::file_system::FileItem::new(
            "file.txt".to_string(),
            PathBuf::from("C:\\src\\file.txt"),
            crate::domain::file_system::FileType::File,
            0,
            None,
            0,
        )];
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;

        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));

        dialog_service.push_registered_folder_result((Some("D:\\dest".to_string()), false));

        FileOperationController::handle_transfer_to_registered_folder(&mut state, window, true);

        assert_eq!(state.ui.processing_tasks_count, 1);
    }

    #[test]
    fn test_handle_toggle_registered_folder_add() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // 初期状態: 登録なし
        assert!(state.services.registered_folder_manager.get().is_empty());

        // Q キーでカレントフォルダー（C:\）を登録
        FileOperationController::handle_toggle_registered_folder(&mut state, window);

        let folders = state.services.registered_folder_manager.get();
        assert_eq!(folders.len(), 1);
        // 登録フォルダーは canonical URL 形式で保存される
        assert_eq!(folders[0].path, "file:///C:/");
    }

    #[test]
    fn test_handle_toggle_registered_folder_remove() {
        let (mut state, _dialog_service, _fs) = setup_test_state();
        let window = HWND(std::ptr::null_mut());

        // 事前に C:\ を canonical URL 形式で登録しておく
        state
            .services
            .registered_folder_manager
            .add("file:///C:/".to_string());
        assert_eq!(state.services.registered_folder_manager.get().len(), 1);

        // 再度 Q キーで登録解除
        FileOperationController::handle_toggle_registered_folder(&mut state, window);

        assert!(state.services.registered_folder_manager.get().is_empty());
    }
}
