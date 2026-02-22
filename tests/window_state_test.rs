use nextfiler::application::file_service::FileService;
use nextfiler::application::history_manager::HistoryManager;
use nextfiler::domain::config::AppConfig;
use nextfiler::presentation::constants::file_op;
use nextfiler::presentation::windows::window_state::WindowState;
use nextfiler::test_mocks::{
    CapturingFileOperationNotifier, MockDialogService, MockFactory, MockFileSystem,
};
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

use std::sync::Once;

static INIT: Once = Once::new();

fn setup_window_state() -> (WindowState, Arc<MockFileSystem>, Arc<MockDialogService>) {
    INIT.call_once(|| {
        nextfiler::infrastructure::i18n::init(None);
    });
    let config = AppConfig::default();
    let fs = Arc::new(MockFileSystem::new(vec!["C:\\test"]));
    let history_manager = Arc::new(HistoryManager::new());
    let factory = Box::new(MockFactory);
    let providers = vec![];
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let dialog_service = Arc::new(MockDialogService::new());

    let mut state = WindowState::new(
        &config,
        fs.clone(),
        history_manager,
        factory,
        providers,
        notifier.clone(),
    );
    state.dialog_service = dialog_service.clone();

    // Setup FileService with mock
    let file_service = FileService::new(notifier, fs.clone());
    state.file_service = Some(file_service);

    (state, fs, dialog_service)
}

#[test]
fn test_handle_file_op_complete_success() {
    let (mut state, _, _) = setup_window_state();
    state.processing_tasks_count = 1;

    // Simulate completion with success (error_ptr = 0)
    state.handle_file_op_complete(HWND(std::ptr::null_mut()), file_op::DELETE_ITEMS, 0);

    assert_eq!(state.processing_tasks_count, 0);
    assert!(state.progress_dialog.is_none());
}

#[test]
fn test_handle_file_op_complete_error() {
    let (mut state, _, dialog_service) = setup_window_state();
    state.processing_tasks_count = 1;

    // Simulate completion with error
    let error_msg = Box::new("Something went wrong".to_string());
    let error_ptr = Box::into_raw(error_msg) as isize;

    state.handle_file_op_complete(HWND(std::ptr::null_mut()), file_op::DELETE_ITEMS, error_ptr);

    assert_eq!(state.processing_tasks_count, 0);

    // Check if error dialog was shown
    let calls = dialog_service.error_calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.contains("削除")); // Operation name for DELETE_ITEMS
    assert_eq!(calls[0].1, "Something went wrong");
}

#[test]
fn test_handle_delete_paths_triggers_service() {
    let (mut state, fs, _) = setup_window_state();
    let paths = vec![PathBuf::from("C:\\test\\file1.txt")];

    state.handle_delete_paths(paths.clone(), HWND(std::ptr::null_mut()));

    assert_eq!(state.processing_tasks_count, 1);

    // FileService の非同期実行を待つ
    std::thread::sleep(std::time::Duration::from_millis(50));

    // MockFileSystem に削除リクエストが記録されていることを確認
    let calls = fs.get_calls();
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, nextfiler::test_mocks::CallLog::DeleteItems(_)))
    );
}

#[test]
fn test_handle_file_op_progress_creates_dialog() {
    let (mut state, _, _) = setup_window_state();
    assert!(state.progress_dialog.is_none());

    let info = Box::new(nextfiler::domain::file_system::ProgressInfo {
        total_items: 10,
        processed_items: 2,
        total_bytes: 1000,
        processed_bytes: 200,
        current_item_name: "file.txt".to_string(),
    });
    let info_ptr = Box::into_raw(info) as isize;

    state.handle_file_op_progress(HWND(std::ptr::null_mut()), info_ptr);

    assert!(state.progress_dialog.is_some());
}
