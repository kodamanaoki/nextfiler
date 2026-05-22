mod context;
mod folder_registration;
mod operations;

use super::file_operation_logic::FileOperationLogic;
use super::{WindowState, layout_controller::LayoutController, pane_controller::PaneController};
use windows::Win32::Foundation::HWND;

pub struct FileOperationController;

impl FileOperationController {
    pub fn handle_file_op_complete(
        state: &mut WindowState,
        window: HWND,
        op_type: usize,
        error_ptr: isize,
    ) {
        state.ui.processing_tasks_count = state.ui.processing_tasks_count.saturating_sub(1);
        PaneController::update_status_bar(state);

        if error_ptr != 0 {
            Self::handle_error(state, window, op_type, error_ptr);
        }

        Self::close_progress_dialog(state);
        Self::refresh_ui_after_op(state, window);
    }

    fn handle_error(state: &mut WindowState, window: HWND, op_type: usize, error_ptr: isize) {
        // SAFETY: `error_ptr` は非ゼロであること（呼び出し元 handle_file_op_complete の if 文で保証）。
        // このポインタは `FileOperationWindowsNotifier::notify_complete` 内の
        // `Box::into_raw(Box::new(AppError))` で生成された。
        // `WM_APP_FILE_OP_COMPLETE` は単一ウィンドウに配送されるため、所有権の移転はちょうど一度だけ行われる。
        let error = unsafe { recover_boxed_ptr::<crate::domain::error::AppError>(error_ptr) };
        let op_name = FileOperationLogic::get_operation_name(op_type);
        let title = crate::fl!("error-title-with-op", opname = op_name);

        crate::presentation::error_notification::ErrorPresenter::show_error(
            state.services.dialog_service.as_ref(),
            Some(window),
            &title,
            &error,
        );
    }

    fn close_progress_dialog(state: &mut WindowState) {
        if let Some(mut dialog) = state.ui.progress_dialog.take() {
            dialog.close();
        }
        state.ui.progress_dialog_shown = false;
        state.ui.current_op_label = None;
    }

    pub(self) fn refresh_ui_after_op(state: &mut WindowState, hwnd: HWND) {
        let _ = PaneController::refresh_all_panes(state);
        super::tree_controller::TreeController::sync_tree_with_current_path(state, hwnd);
        LayoutController::restore_focus(state);
    }

    pub fn handle_file_op_progress(state: &mut WindowState, window: HWND, info_ptr: isize) {
        if info_ptr == 0 {
            return;
        }

        // SAFETY: `info_ptr` は非ゼロであること（直上の if 文で保証）。
        // このポインタは `FileOperationWindowsNotifier::notify_progress` 内の
        // `Box::into_raw(Box::new(ProgressInfo))` で生成された。
        // `WM_APP_FILE_OP_PROGRESS` は単一ウィンドウに配送されるため、所有権の移転はちょうど一度だけ行われる。
        let info =
            unsafe { recover_boxed_ptr::<crate::domain::file_system::ProgressInfo>(info_ptr) };

        // total_items == 0 は IFileOperation の初期化通知（スキャン前）なので無視する
        if state.ui.progress_dialog.is_none() && info.total_items > 0 {
            let mut dialog = state
                .services
                .dialog_service
                .create_progress_dialog(window, info.total_items);
            let title = crate::fl!("progress-dialog-title-default");
            let op = state.ui.current_op_label.as_deref().unwrap_or("");
            let _ = dialog.show(&title, op, state.ui.theme_state.h_font.unwrap_or_default());
            state.ui.progress_dialog = Some(dialog);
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

        let services = WindowServices {
            file_service: None,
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
            sharepoint_fs: None,
            onedrive_business_fs: None,
            onedrive_personal_fs: None,
            google_drive_fs: None,
            dropbox_auth_service: None,
            dropbox_fs: None,
            file_operation_notifier: Arc::new(
                crate::tests::mocks::service_mock::CapturingFileOperationNotifier::new(),
            ),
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
            None,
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
            progress_dialog_shown: false,
            current_op_label: None,
            last_focused_hwnd: None,
            toast_manager: None,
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

        // Mock FileService to check if request is sent
        state.services.file_service = Some(crate::application::file_service::FileService::new(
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
            None,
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

        // Mock FileService
        state.services.file_service = Some(crate::application::file_service::FileService::new(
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

        state.services.file_service = Some(crate::application::file_service::FileService::new(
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

        state.services.file_service = Some(crate::application::file_service::FileService::new(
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
