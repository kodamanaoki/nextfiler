use super::control::ControlEventHandler;
use super::navigation::NavigationHandler;
use super::view::ViewHandler;
use crate::domain::config::AppConfig;
use crate::presentation::components::menu;

use crate::presentation::windows::window_state::WindowState;
use crate::tests::mocks::{MockFactory, MockFileSystem};

use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LRESULT};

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
            None, // auth_service
            None, // onedrive_business_auth_service
            None, // onedrive_personal_auth_service
            None, // onedrive_business_fs
            None, // onedrive_personal_fs
        );

        Self {
            state,
            _config_file: config_file,
        }
    }
}

#[test]
fn test_handle_view_settings_theme() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    // Test Theme Switch to Light
    let res = ViewHandler::handle(
        window,
        &mut setup.state,
        menu::IDM_SETTINGS_THEME_LIGHT as u32,
    );
    assert!(res.is_some());
    assert_eq!(
        setup.state.ui.theme_state.theme.mode,
        crate::presentation::theme::ThemeMode::Light
    );

    // Test Theme Switch to Dark
    let res = ViewHandler::handle(
        window,
        &mut setup.state,
        menu::IDM_SETTINGS_THEME_DARK as u32,
    );
    assert!(res.is_some());
    assert_eq!(
        setup.state.ui.theme_state.theme.mode,
        crate::presentation::theme::ThemeMode::Dark
    );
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

#[test]
fn test_handle_control_events_drive_bar() {
    let mut setup = TestSetup::new();
    let window = HWND(std::ptr::null_mut());

    // ID_DRIVEBAR (2) with CBN_SELCHANGE
    let res = ControlEventHandler::handle(
        window,
        &mut setup.state,
        crate::presentation::constants::id::DRIVE_BAR as u32,
        windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE,
    );
    assert!(res.is_some());
    assert_eq!(res.unwrap(), LRESULT(0));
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
