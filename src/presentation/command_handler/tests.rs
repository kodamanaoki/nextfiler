use super::control::ControlEventHandler;
use super::navigation::NavigationHandler;
use super::view::ViewHandler;
use crate::application::job_manager::{JobManager, ListDirCompletion, ListDirectoryNotifier};
use crate::domain::config::AppConfig;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::specs::DriveBarOperation;

use crate::presentation::windows::window_state::WindowState;
use crate::tests::mocks::{MockDialogService, MockFactory, MockFileSystem, MockToolbar};

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LRESULT};

/// 投入された列挙要求のパスをチャネルへ流す `ListDirectoryNotifier`（#977）。
///
/// `ListDirCompletion` は成功・失敗・キャンセルのいずれでも必ず 1 回届くので、
/// `MockFileSystem` に実体の無いドライブでも「どこへナビゲートしようとしたか」を観測できる。
struct CapturingListNotifier {
    tx: Mutex<mpsc::Sender<VirtualPath>>,
}

impl ListDirectoryNotifier for CapturingListNotifier {
    fn notify_list_complete(&self, completion: ListDirCompletion) {
        let _ = self.tx.lock().unwrap().send(completion.path);
    }
}

struct TestSetup {
    state: WindowState,
    _config_file: tempfile::NamedTempFile,
}

impl TestSetup {
    fn new() -> Self {
        let fs = Arc::new(MockFileSystem::new(vec![
            "C:\\test_dir",
            "C:\\test_file.txt",
        ]));
        let config = AppConfig::default();
        let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
        let registered_folder_manager =
            Arc::new(crate::application::registered_folder_manager::RegisteredFolderManager::new());
        let factory = Box::new(MockFactory);
        let providers = vec![];
        let notifier = Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new());
        let config_file = tempfile::NamedTempFile::new().unwrap();
        let config_store = Arc::new(
            crate::infrastructure::config_repository::ConfigRepository::new(
                config_file.path().to_str().unwrap(),
            ),
        );

        let state = WindowState::new(
            &config,
            fs.clone(),
            fs.clone(), // shell_fs
            None,       // sharepoint_fs
            history_manager,
            registered_folder_manager,
            config_store,
            factory,
            providers,
            notifier,
            Arc::new(crate::application::job_manager::NoopListDirectoryNotifier),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
            Arc::new(crate::application::auth_services::AuthServices::new()),
            None, // onedrive_business_fs
            None, // onedrive_personal_fs
            None, // google_drive_fs
            None, // dropbox_fs
            None, // box_fs
        );

        let mut setup = Self {
            state,
            _config_file: config_file,
        };
        // `WindowState::new` は本物の `WindowsDialogService` を据える。ナビゲーション失敗時の
        // `show_navigation_error` が MessageBox を開くとテストが復帰しなくなるため、モックへ差し替える。
        setup.state.services.dialog_service = Arc::new(MockDialogService::new());
        setup
    }

    /// DriveBar 入りの `MockToolbar` を差し込む（#977）。`drives` を項目に積み、`selected` を
    /// 選択状態にする。toolbar が無いと `ControlEventHandler` は DriveBar 分岐の本体へ入らない。
    ///
    /// 項目文字列は本番 `FileSystem::list_drives()` と同じ `"C:\"` 形式で渡す。
    fn attach_drive_bar(&mut self, drives: &[&str], selected: usize) {
        let toolbar = MockToolbar::new();
        for drive in drives {
            toolbar.drive_bar.add_drive(drive);
        }
        toolbar.drive_bar.set_cur_sel(selected);
        self.state.ui.ui_components.toolbar = Some(Box::new(toolbar));
    }

    /// 列挙ジョブを実行する `JobManager` を据え、投入パスの受信口を返す（#977）。
    ///
    /// `WindowState::new` は `job_manager: None` で始まるため、これが無いと
    /// `request_navigation` がジョブ投入前に return してしまい経路を観測できない。
    fn attach_job_manager(&mut self) -> mpsc::Receiver<VirtualPath> {
        let (tx, rx) = mpsc::channel();
        self.state.services.job_manager = Some(JobManager::new_with_ui_delegate(
            Arc::new(crate::tests::mocks::CapturingFileOperationNotifier::new()),
            Arc::new(crate::domain::job_ui::NoopJobUiDelegate),
            Arc::new(CapturingListNotifier { tx: Mutex::new(tx) }),
            Arc::new(crate::application::job_manager::NoopTreeExpansionNotifier),
            Arc::new(crate::application::job_manager::NoopRoleResolvedNotifier),
            Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
            Arc::new(crate::application::job_manager::NoopPreviewReadyNotifier),
        ));
        rx
    }
}

#[test]
fn test_handle_view_settings_tree_toggle() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    let initial_tree_view = setup.state.ui.layout_state.show_tree_view;

    let res = ViewHandler::handle(window, &mut setup.state, menu::IDM_VIEW_TREE as u32);
    assert!(res.is_some());
    assert_ne!(
        setup.state.ui.layout_state.show_tree_view,
        initial_tree_view
    );

    // Toggle back
    let res = ViewHandler::handle(window, &mut setup.state, menu::IDM_VIEW_TREE as u32);
    assert!(res.is_some());
    assert_eq!(
        setup.state.ui.layout_state.show_tree_view,
        initial_tree_view
    );
}

#[test]
fn test_handle_navigation_exit() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());
    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_FILE_EXIT as u32);
    assert!(res.is_some());
    assert_eq!(res.unwrap(), LRESULT(0));
}

#[test]
fn test_handle_view_settings_refresh() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    let res = ViewHandler::handle(window, &mut setup.state, menu::IDM_VIEW_REFRESH as u32);
    assert!(res.is_some());
    assert_eq!(res.unwrap(), LRESULT(0));
}

#[test]
fn test_handle_navigation_open_directory_basic() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    let res = NavigationHandler::handle(window, &mut setup.state, menu::IDM_FILE_OPEN as u32);
    assert!(res.is_some());
    assert_eq!(res.unwrap(), LRESULT(0));
}

/// DriveBar の選択（`CBN_SELCHANGE`）が、選択中ドライブのルートへのナビゲーションとして
/// アクティブペインに届くこと。`get_selected_drive()` → `VirtualPath::from_string` →
/// `navigate_to_path` の結線を、投入された列挙要求のパスで観測する。
///
/// カレント（`C:\`）とは**別のドライブ**を選ぶことで、「選択値が流れた」ことと「単に
/// カレントを再列挙しただけ」を区別する。
///
/// #977: 以前は `TestSetup` が toolbar を持たず `control.rs` の分岐が最初の
/// `let Some(tb)` で短絡していたため、無条件 `return Some(LRESULT(0))` の戻り値だけを
/// 見て常に緑になっていた。
#[test]
fn drive_bar_selection_navigates_active_pane_to_selected_drive() {
    let mut setup = TestSetup::new();
    let requested_paths = setup.attach_job_manager();
    setup.attach_drive_bar(&["C:\\", "D:\\"], 1);
    let window = HWND(std::ptr::null_mut());

    // ID_DRIVEBAR (2) with CBN_SELCHANGE
    let res = ControlEventHandler::handle(
        window,
        &mut setup.state,
        crate::presentation::constants::id::DRIVE_BAR as u32,
        windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE,
    );
    assert_eq!(
        res,
        Some(LRESULT(0)),
        "DriveBar 宛の通知はここで消費されるべき"
    );

    let active_idx = setup.state.ui.pane_manager.active_pane_index;
    assert!(
        setup.state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .in_flight_listing
            .is_some(),
        "アクティブタブに列挙ジョブが載るべき"
    );

    let requested = requested_paths
        .recv_timeout(Duration::from_secs(5))
        .expect("選択したドライブの列挙要求が投入されるべき");
    assert_eq!(
        requested,
        VirtualPath::from_string("D:\\"),
        "選択中ドライブのルートへナビゲートすべき"
    );
}

/// DriveBar 宛でも `CBN_SELCHANGE` 以外の通知ではナビゲートせず、通知だけを飲み込むこと。
/// `control.rs` の `code` 判定を固定する（フォーカス移動のたびに再列挙しない）。
#[test]
fn drive_bar_non_selchange_notification_does_not_navigate() {
    let mut setup = TestSetup::new();
    let _requested_paths = setup.attach_job_manager();
    setup.attach_drive_bar(&["C:\\", "D:\\"], 1);
    let window = HWND(std::ptr::null_mut());

    let res = ControlEventHandler::handle(
        window,
        &mut setup.state,
        crate::presentation::constants::id::DRIVE_BAR as u32,
        windows::Win32::UI::WindowsAndMessaging::CBN_SETFOCUS,
    );
    assert_eq!(
        res,
        Some(LRESULT(0)),
        "DriveBar 宛の通知はここで消費されるべき"
    );

    let active_idx = setup.state.ui.pane_manager.active_pane_index;
    assert!(
        setup.state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .in_flight_listing
            .is_none(),
        "CBN_SELCHANGE 以外では列挙ジョブを投入しないべき"
    );
}

#[test]
fn test_handle_control_events_address_bar() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    // ID_ADDRESSBAR (1) with CBN_SELCHANGE
    let res = ControlEventHandler::handle(
        window,
        &mut setup.state,
        crate::presentation::constants::id::ADDRESS_BAR as u32,
        windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE,
    );
    assert!(res.is_some());
    assert_eq!(res.unwrap(), LRESULT(0));
}
#[test]
fn test_handle_navigation_unknown_id() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    // Test with an unknown/unmapped command ID
    let unknown_id = 99999u32;
    let res = NavigationHandler::handle(window, &mut setup.state, unknown_id);

    assert!(res.is_none());
}
