use crate::presentation::components::menu;
use crate::presentation::components::toolbar;
use crate::presentation::keyboard::constants::{KEY_C, KEY_K, KEY_M};
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::WindowState;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_BACK, VK_DELETE};
use windows::Win32::UI::WindowsAndMessaging::{
    CB_GETCURSEL, CB_GETLBTEXT, CB_GETLBTEXTLEN, CBN_SELCHANGE, SW_SHOW, SendMessageW,
};
use windows::core::{PCWSTR, w};

const ID_DRIVEBAR: u32 = 3;

pub struct CommandHandler;

impl CommandHandler {
    pub unsafe fn handle(
        window: HWND,
        state: &mut WindowState,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> LRESULT {
        state.save_focus();
        let id = (wparam.0 as u32) & 0xFFFF;
        let code = ((wparam.0 >> 16) as u32) & 0xFFFF;

        if let Some(res) = Self::handle_navigation(window, state, id) {
            return res;
        }

        if let Some(res) = Self::handle_view_settings(window, state, id) {
            return res;
        }

        if let Some(res) = Self::handle_file_ops(window, state, id) {
            return res;
        }

        if let Some(res) = Self::handle_control_events(window, state, id, code) {
            return res;
        }

        LRESULT(0)
    }

    fn handle_navigation(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;
        if id_val == menu::IDM_FILE_EXIT {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(window);
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_FILE_OPEN {
            let active_idx = state.active_pane_index;
            let mut target_virtual_path = None;
            let active_pane = &state.panes[active_idx];
            if let Some(lv) = &active_pane.active_tab().list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    if let Some(item) = active_pane.active_tab().current_items.get(index as usize) {
                        match item.file_type {
                            crate::domain::FileType::Directory => {
                                let current = active_pane.active_tab().navigator.get_current_path();
                                target_virtual_path = Some(current.join(&item.name));
                            }
                            crate::domain::FileType::Archive => {
                                let path = item.path.clone();
                                target_virtual_path =
                                    Some(crate::domain::virtual_path::VirtualPath::Archive {
                                        archive_path: path,
                                        internal_path: std::path::PathBuf::from(""),
                                    });
                            }
                            _ => {
                                use windows::Win32::UI::Shell::ShellExecuteW;
                                let path_hstring = windows::core::HSTRING::from(
                                    &item.path.to_string_lossy().to_string(),
                                );
                                let operation = w!("open");
                                unsafe {
                                    let _ = ShellExecuteW(
                                        Some(window),
                                        operation,
                                        PCWSTR(path_hstring.as_ptr()),
                                        PCWSTR::null(),
                                        PCWSTR::null(),
                                        SW_SHOW,
                                    );
                                }
                            }
                        }
                    }
                }
            }

            if let Some(path) = target_virtual_path {
                if state.panes[active_idx]
                    .active_tab_mut()
                    .navigator
                    .set_path(path)
                    .is_ok()
                {
                    let _ = state.refresh_active_pane(Some(""));
                }
            }
            return Some(LRESULT(0));
        }

        None
    }

    fn handle_view_settings(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;

        if id_val == menu::IDM_VIEW_REFRESH {
            let _ = state.refresh_active_pane(None);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_VIEW_TREE {
            state.show_tree_view = !state.show_tree_view;
            use crate::presentation::windows::main_window_layout::MainWindowLayout;
            unsafe {
                let mut rect = windows::Win32::Foundation::RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
                MainWindowLayout::layout(
                    window,
                    state,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                );
            }
            if state.show_tree_view {
                state.sync_tree_with_current_path();
            } else {
                state.last_focused_pane =
                    crate::presentation::windows::window_state::FocusedPane::ListView;
                state.restore_active_pane_focus();
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_SETTINGS_THEME_SYSTEM
            || id_val == menu::IDM_SETTINGS_THEME_LIGHT
            || id_val == menu::IDM_SETTINGS_THEME_DARK
        {
            let mode = if id_val == menu::IDM_SETTINGS_THEME_SYSTEM {
                "system"
            } else if id_val == menu::IDM_SETTINGS_THEME_LIGHT {
                "light"
            } else {
                "dark"
            };

            state.theme =
                crate::presentation::theme::Theme::new(&Some(crate::domain::config::ThemeConfig {
                    mode: mode.to_string(),
                    font_family: state.theme.font_family.clone(),
                    font_size: state.theme.font_size,
                }));

            state.apply_theme_all(window);

            if let Some(repo) = &state.config_repository {
                let mut config = repo.load();
                config.theme = Some(crate::domain::config::ThemeConfig {
                    mode: mode.to_string(),
                    font_family: state.theme.font_family.clone(),
                    font_size: state.theme.font_size,
                });
                let _ = repo.save(&config);
            }
            return Some(LRESULT(0));
        }

        if id_val == toolbar::ID_BTN_UP as usize {
            unsafe {
                SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(VK_BACK.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            return Some(LRESULT(0));
        }

        None
    }

    fn handle_file_ops(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;

        if id_val == menu::IDM_DIR_NEW || id_val == toolbar::ID_BTN_MKDIR as usize {
            unsafe {
                SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(KEY_K as usize)),
                    Some(LPARAM(0)),
                );
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_COPY || id_val == toolbar::ID_BTN_COPY as usize {
            unsafe {
                SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(KEY_C as usize)),
                    Some(LPARAM(0)),
                );
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_MOVE
            || id_val == toolbar::ID_BTN_MOVE as usize
            || id_val == menu::IDM_EDIT_CUT
        {
            unsafe {
                SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(KEY_M as usize)),
                    Some(LPARAM(0)),
                );
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_DELETE || id_val == toolbar::ID_BTN_DELETE as usize {
            unsafe {
                SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(VK_DELETE.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_RENAME || id_val == toolbar::ID_BTN_RENAME as usize {
            let active_idx = state.active_pane_index;
            let active_pane = &state.panes[active_idx];
            if let Some(lv) = &active_pane.active_tab().list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    if let Some(item) = active_pane.active_tab().current_items.get(index as usize) {
                        let current_name = item.name.clone();
                        let dialog =
                            crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
                                window,
                                state.history_manager.clone(),
                            );
                        if let Some(new_name) = dialog
                            .show(
                                &crate::fl!("toolbar-rename"),
                                &current_name,
                                state.history_manager.get_history(),
                                state.ui_font.unwrap_or_default(),
                            )
                            .unwrap_or_else(|e| {
                                log::error!("FileOperationDialog::show failed: {}", e);
                                None
                            })
                        {
                            if new_name != current_name {
                                if let Some(fs) = &state.file_service {
                                    fs.request_rename(item.path.clone(), new_name);
                                }
                            }
                        }
                    }
                }
            }
            state.restore_active_pane_focus();
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_FILE_PROPERTIES {
            state.handle_show_properties(state.active_pane_index, window);
            return Some(LRESULT(0));
        }

        None
    }

    fn handle_control_events(
        _window: HWND,
        state: &mut WindowState,
        id: u32,
        code: u32,
    ) -> Option<LRESULT> {
        // AddressBar ID (2)
        const ID_ADDRESSBAR: u32 = 2;

        if id == ID_DRIVEBAR {
            if code == CBN_SELCHANGE {
                if let Some(tb) = &state.toolbar {
                    if let Some(db) = tb.get_drive_bar() {
                        if let Some(drive_str) = db.get_selected_drive() {
                            let path = PathBuf::from(&drive_str);
                            let active_idx = state.active_pane_index;
                            let vpath =
                                crate::domain::virtual_path::VirtualPath::from_physical(path);
                            if state.panes[active_idx]
                                .active_tab_mut()
                                .navigator
                                .set_path(vpath)
                                .is_ok()
                            {
                                state.history_manager.add_history(drive_str.clone());
                                if let Some(ab) = &state.address_bar {
                                    ab.add_history(&drive_str);
                                }
                                let _ = state.refresh_active_pane(Some(""));
                                if let Some(lv) = &state.panes[active_idx].active_tab().list_view {
                                    let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                                }
                            }
                        }
                    }
                }
            }
            return Some(LRESULT(0));
        }

        if id == ID_ADDRESSBAR && code == CBN_SELCHANGE {
            if let Some(ab) = &state.address_bar {
                let index = unsafe {
                    SendMessageW(
                        ab.get_handle(),
                        CB_GETCURSEL,
                        Some(WPARAM(0)),
                        Some(LPARAM(0)),
                    )
                    .0
                };

                if index >= 0 {
                    let len = unsafe {
                        SendMessageW(
                            ab.get_handle(),
                            CB_GETLBTEXTLEN,
                            Some(WPARAM(index as usize)),
                            Some(LPARAM(0)),
                        )
                        .0
                    };

                    if len > 0 {
                        let mut buffer = vec![0u16; (len + 1) as usize];
                        unsafe {
                            SendMessageW(
                                ab.get_handle(),
                                CB_GETLBTEXT,
                                Some(WPARAM(index as usize)),
                                Some(LPARAM(buffer.as_mut_ptr() as isize)),
                            );
                        }
                        let path_str = String::from_utf16_lossy(&buffer[..len as usize]);
                        let path = PathBuf::from(&path_str);
                        let active_idx = state.active_pane_index;
                        let vpath = crate::domain::virtual_path::VirtualPath::from_physical(path);
                        if state.panes[active_idx]
                            .active_tab_mut()
                            .navigator
                            .set_path(vpath)
                            .is_ok()
                        {
                            let _ = state.refresh_active_pane(None);
                            if let Some(lv) = &state.panes[active_idx].active_tab().list_view {
                                let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                            }
                        }
                    }
                }
            }
            return Some(LRESULT(0));
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::AppConfig;
    use crate::presentation::windows::window_state::WindowState;
    use crate::test_mocks::{MockFactory, MockFileSystem};
    use std::sync::Arc;

    struct TestSetup {
        state: WindowState,
        fs: Arc<MockFileSystem>,
    }

    impl TestSetup {
        fn new() -> Self {
            let fs = Arc::new(MockFileSystem::new(vec![
                "C:\\test_dir",
                "C:\\test_file.txt",
            ]));
            let config = AppConfig::default();
            let history_manager =
                Arc::new(crate::application::history_manager::HistoryManager::new());
            let factory = Box::new(MockFactory);
            let providers = vec![];

            let state = WindowState::new(&config, fs.clone(), history_manager, factory, providers);

            Self { state, fs }
        }
    }

    #[test]
    fn test_handle_view_settings_theme() {
        let mut setup = TestSetup::new();
        let window = HWND(std::ptr::null_mut());

        // Test Theme Switch to Light
        let res = CommandHandler::handle_view_settings(
            window,
            &mut setup.state,
            menu::IDM_SETTINGS_THEME_LIGHT as u32,
        );
        assert!(res.is_some());
        assert_eq!(
            setup.state.theme.mode,
            crate::presentation::theme::ThemeMode::Light
        );

        // Test Theme Switch to Dark
        let res = CommandHandler::handle_view_settings(
            window,
            &mut setup.state,
            menu::IDM_SETTINGS_THEME_DARK as u32,
        );
        assert!(res.is_some());
        assert_eq!(
            setup.state.theme.mode,
            crate::presentation::theme::ThemeMode::Dark
        );
    }

    #[test]
    fn test_handle_view_settings_tree_toggle() {
        let mut setup = TestSetup::new();
        let window = HWND(std::ptr::null_mut());

        let initial_tree_view = setup.state.show_tree_view;

        let res = CommandHandler::handle_view_settings(
            window,
            &mut setup.state,
            menu::IDM_VIEW_TREE as u32,
        );
        assert!(res.is_some());
        assert_ne!(setup.state.show_tree_view, initial_tree_view);

        // Toggle back
        let res = CommandHandler::handle_view_settings(
            window,
            &mut setup.state,
            menu::IDM_VIEW_TREE as u32,
        );
        assert!(res.is_some());
        assert_eq!(setup.state.show_tree_view, initial_tree_view);
    }

    #[test]
    fn test_handle_navigation_exit() {
        let mut setup = TestSetup::new();
        let window = HWND(std::ptr::null_mut());
        let res =
            CommandHandler::handle_navigation(window, &mut setup.state, menu::IDM_FILE_EXIT as u32);
        assert!(res.is_some());
        assert_eq!(res.unwrap(), LRESULT(0));
    }

    #[test]
    fn test_handle_view_settings_refresh() {
        let mut setup = TestSetup::new();
        let window = HWND(std::ptr::null_mut());

        let res = CommandHandler::handle_view_settings(
            window,
            &mut setup.state,
            menu::IDM_VIEW_REFRESH as u32,
        );
        assert!(res.is_some());
        assert_eq!(res.unwrap(), LRESULT(0));
    }

    #[test]
    fn test_handle_navigation_open_directory_basic() {
        let mut setup = TestSetup::new();
        let window = HWND(std::ptr::null_mut());

        // HWND(null)の場合、ListViewのアイテム取得に失敗するため、
        // 処理自体は中断、或者は何も起きずにLRESULT(0)を返すことを確認
        let res =
            CommandHandler::handle_navigation(window, &mut setup.state, menu::IDM_FILE_OPEN as u32);
        assert!(res.is_some());
        assert_eq!(res.unwrap(), LRESULT(0));
    }

    #[test]
    fn test_handle_control_events_drive_bar() {
        let mut setup = TestSetup::new();
        let window = HWND(std::ptr::null_mut());

        // ID_DRIVEBAR (3) with CBN_SELCHANGE
        let res = CommandHandler::handle_control_events(
            window,
            &mut setup.state,
            3,
            windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE,
        );
        assert!(res.is_some());
        assert_eq!(res.unwrap(), LRESULT(0));
    }

    #[test]
    fn test_handle_control_events_address_bar() {
        let mut setup = TestSetup::new();
        let window = HWND(std::ptr::null_mut());

        // ID_ADDRESSBAR (2) with CBN_SELCHANGE
        let res = CommandHandler::handle_control_events(
            window,
            &mut setup.state,
            2,
            windows::Win32::UI::WindowsAndMessaging::CBN_SELCHANGE,
        );
        assert!(res.is_some());
        assert_eq!(res.unwrap(), LRESULT(0));
    }
}
