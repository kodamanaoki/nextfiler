use crate::application::file_service::WM_APP_FILE_OP_COMPLETE;
use crate::application::history_manager::HistoryManager;
use crate::domain::FileSystem;
use crate::domain::config::AppConfig;
use crate::infrastructure::config_repository::ConfigRepository;
use crate::presentation::command_handler::CommandHandler;
use crate::presentation::keyboard_handler::KeyboardHandler;
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CheckMenuItem, GetMenu, MF_BYCOMMAND, MF_CHECKED, MF_UNCHECKED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowLongPtrW, PostQuitMessage, SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE,
    WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_CREATE, WM_DESTROY, WM_INITMENUPOPUP, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_NOTIFY, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

pub const WM_APP_KEY_EVENT: u32 = WM_APP + 1;
pub const WM_APP_SYNC_TREE: u32 = WM_APP + 3;

use crate::presentation::windows::main_window_actions::MainWindowActions;
use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
use crate::presentation::windows::main_window_layout::MainWindowLayout;
use crate::presentation::windows::window_state::WindowState;

pub struct MainWindow {
    handle: HWND,
}

impl MainWindow {
    pub fn new(
        title: &str,
        config: AppConfig,
        config_repository: ConfigRepository,
        fs: Arc<dyn FileSystem>,
        history_manager: Arc<HistoryManager>,
    ) -> Result<Self, windows::core::Error> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class_name = w!("NextFilerWindow");

            // Delegate registration to Initializer
            MainWindowInitializer::register_window_class(instance, Self::wnd_proc)?;

            // Create initial state
            let mut state = Box::new(WindowState::new(&config, fs, history_manager));
            state.config_repository = Some(config_repository);

            // Convert Rust string to UTF-16 null-terminated vector for Windows API
            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let title_pcwstr = PCWSTR(title_wide.as_ptr());

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                title_pcwstr,
                WS_OVERLAPPEDWINDOW | WS_VISIBLE | WS_CLIPCHILDREN,
                config.window.x,
                config.window.y,
                config.window.width,
                config.window.height,
                None,
                None,
                instance,
                Some(Box::into_raw(state) as *mut _), // Pass state as lpParam
            );

            if handle.0 == 0 {
                return Err(windows::core::Error::from_win32());
            }

            if config.window.is_maximized {
                windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    handle,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED,
                );
            }

            Ok(Self { handle })
        }
    }

    pub fn run(&self) -> Result<(), windows::core::Error> {
        use crate::presentation::key_event_filter::KeyEventFilter;

        let filter = KeyEventFilter::new(self.handle);
        unsafe {
            let mut message = windows::Win32::UI::WindowsAndMessaging::MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                // キーイベントをフィルタリング（ListView のデフォルト挙動を抑制）
                if filter.process_keydown(&message) {
                    continue;
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        Ok(())
    }

    unsafe fn handle_file_op_complete(state: &mut WindowState, wparam: WPARAM) -> LRESULT {
        let op_type = wparam.0;

        // op_type: 1 = CreateDir, 2 = CreateFile, 4 = Rename, etc.
        let target_name = if op_type == 1 {
            Some("New Folder")
        } else if op_type == 2 {
            Some("New File")
        } else {
            None
        };

        // デクリメント処理
        if state.processing_tasks_count > 0 {
            state.processing_tasks_count -= 1;
        }

        // 全ペインを更新
        // アクティブなペインは target_name (新規作成時など) を指定して更新
        // 非アクティブなペインは通常更新
        for i in 0..state.panes.len() {
            let target = if i == state.active_pane_index {
                target_name
            } else {
                None
            };
            let _ = state.refresh_pane(i, target);
        }

        // ステータスバー更新
        state.update_status_bar();

        let active_idx = state.active_pane_index;
        if let Some(lv) = &state.panes[active_idx].list_view {
            unsafe {
                let hwnd = lv.get_handle();
                let prev = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(hwnd);
                if prev.0 == 0 {
                    let _err = windows::Win32::Foundation::GetLastError();
                }
            }
        } else {
            log::warn!("ListView not found for active pane {}", active_idx);
        }
        LRESULT(0)
    }

    unsafe fn handle_wm_destroy(window: HWND, state_ptr: *mut WindowState) -> LRESULT {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };

            // Save config before exit
            if let Some(repo) = &state.config_repository {
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetWindowPlacement, SW_SHOWMAXIMIZED, WINDOWPLACEMENT,
                };

                let mut wp = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };

                if unsafe { GetWindowPlacement(window, &mut wp).is_ok() } {
                    let rect = wp.rcNormalPosition;
                    let width = rect.right - rect.left;
                    let height = rect.bottom - rect.top;
                    let is_maximized = wp.showCmd == SW_SHOWMAXIMIZED.0 as u32;

                    let config = AppConfig {
                        window: crate::domain::config::WindowConfig {
                            x: rect.left,
                            y: rect.top,
                            width,
                            height,
                            is_maximized,
                            is_dual_pane: state.panes.len() == 2,
                            splitter_pos: state.splitter_pos,
                        },
                        language: state.language.clone(),
                        theme: Some(crate::domain::config::ThemeConfig {
                            mode: match state.theme.mode {
                                crate::presentation::theme::ThemeMode::System => {
                                    "system".to_string()
                                }
                                crate::presentation::theme::ThemeMode::Light => "light".to_string(),
                                crate::presentation::theme::ThemeMode::Dark => "dark".to_string(),
                            },
                            font_family: None,
                            font_size: None,
                        }),
                    };

                    let _ = repo.save(&config);
                }
            }

            // Cleanup state
            unsafe {
                // First clear the pointer so subsequent messages don't use it
                SetWindowLongPtrW(window, GWLP_USERDATA, 0);
                let _ = Box::from_raw(state_ptr);
            }
        }
        unsafe {
            PostQuitMessage(0);
        }
        LRESULT(0)
    }

    unsafe fn handle_wm_command(
        state: &mut WindowState,
        window: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { CommandHandler::handle_wm_command(state, window, wparam, lparam) }
    }

    pub unsafe fn handle_wm_init_menu_popup(state: &mut WindowState, window: HWND) -> LRESULT {
        // メニューハンドルの取得
        let h_menu = unsafe { GetMenu(window) };
        if h_menu.0 == 0 {
            return LRESULT(0);
        }

        // フォルダツリー表示項目のチェック状態更新
        let check_state = if state.show_tree_view {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };

        use crate::presentation::components::menu::{
            IDM_SETTINGS_THEME_DARK, IDM_SETTINGS_THEME_LIGHT, IDM_SETTINGS_THEME_SYSTEM,
            IDM_VIEW_TREE,
        };
        unsafe {
            let _ = CheckMenuItem(h_menu, IDM_VIEW_TREE as u32, (MF_BYCOMMAND | check_state).0);

            // テーマのチェック状態更新
            let (sys, light, dark) = match state.theme.mode {
                crate::presentation::theme::ThemeMode::System => {
                    (MF_CHECKED, MF_UNCHECKED, MF_UNCHECKED)
                }
                crate::presentation::theme::ThemeMode::Light => {
                    (MF_UNCHECKED, MF_CHECKED, MF_UNCHECKED)
                }
                crate::presentation::theme::ThemeMode::Dark => {
                    (MF_UNCHECKED, MF_UNCHECKED, MF_CHECKED)
                }
            };
            let _ = CheckMenuItem(
                h_menu,
                IDM_SETTINGS_THEME_SYSTEM as u32,
                (MF_BYCOMMAND | sys).0,
            );
            let _ = CheckMenuItem(
                h_menu,
                IDM_SETTINGS_THEME_LIGHT as u32,
                (MF_BYCOMMAND | light).0,
            );
            let _ = CheckMenuItem(
                h_menu,
                IDM_SETTINGS_THEME_DARK as u32,
                (MF_BYCOMMAND | dark).0,
            );
        }

        LRESULT(0)
    }

    unsafe fn handle_app_key_event(
        state: &mut WindowState,
        window: HWND,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { KeyboardHandler::handle_app_key_event(state, window, wparam, lparam) }
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_CREATE {
            use windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
            let create_struct: *mut CREATESTRUCTW = lparam.0 as *mut _;
            unsafe {
                if !create_struct.is_null() {
                    let state_ptr = (*create_struct).lpCreateParams as *mut WindowState;
                    SetWindowLongPtrW(window, GWLP_USERDATA, state_ptr as isize);
                }
            }
        }

        let state_ptr = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *mut WindowState };
        // We will interact with state_ptr inside the match block carefully or wrap specific accesses

        match message {
            WM_APP_FILE_OP_COMPLETE => unsafe {
                if !state_ptr.is_null() {
                    return Self::handle_file_op_complete(&mut *state_ptr, wparam);
                }
                LRESULT(0)
            },
            WM_APP_SYNC_TREE => unsafe {
                if !state_ptr.is_null() {
                    (*state_ptr).sync_tree_with_current_path();
                }
                LRESULT(0)
            },

            WM_DESTROY => unsafe { Self::handle_wm_destroy(window, state_ptr) },

            WM_COMMAND => unsafe {
                if !state_ptr.is_null() {
                    return Self::handle_wm_command(&mut *state_ptr, window, wparam, lparam);
                }
                LRESULT(0)
            },
            WM_INITMENUPOPUP => unsafe {
                if !state_ptr.is_null() {
                    return Self::handle_wm_init_menu_popup(&mut *state_ptr, window);
                }
                LRESULT(0)
            },
            WM_APP_KEY_EVENT => unsafe {
                if !state_ptr.is_null() {
                    return Self::handle_app_key_event(&mut *state_ptr, window, wparam, lparam);
                }
                LRESULT(0)
            },
            windows::Win32::UI::WindowsAndMessaging::WM_SETFOCUS => {
                // Forward focus to ListView if it exists
                unsafe {
                    if !state_ptr.is_null() {
                        let active_idx = (*state_ptr).active_pane_index;
                        if let Some(lv) = &(&(*state_ptr).panes)[active_idx].list_view {
                            windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(lv.get_handle());
                        }
                    }
                }
                LRESULT(0)
            }
            windows::Win32::UI::WindowsAndMessaging::WM_CREATE => unsafe {
                if !state_ptr.is_null() {
                    return MainWindowInitializer::handle_wm_create(&mut *state_ptr, window);
                }
                LRESULT(0)
            },
            windows::Win32::UI::WindowsAndMessaging::WM_SIZE => unsafe {
                if !state_ptr.is_null() {
                    return MainWindowLayout::handle_wm_size(&mut *state_ptr, window);
                }
                LRESULT(0)
            },

            WM_CONTEXTMENU => unsafe {
                if !state_ptr.is_null() {
                    return MainWindowActions::handle_wm_context_menu(
                        &mut *state_ptr,
                        window,
                        wparam,
                    );
                }
                LRESULT(0)
            },
            WM_NOTIFY => unsafe {
                if !state_ptr.is_null() {
                    return MainWindowActions::handle_wm_notify(&mut *state_ptr, window, lparam);
                }
                LRESULT(0)
            },

            WM_LBUTTONDOWN => unsafe {
                if !state_ptr.is_null() {
                    MainWindowLayout::handle_splitter_lbuttondown(&mut *state_ptr, window, lparam);
                }
                LRESULT(0)
            },

            WM_LBUTTONUP => unsafe {
                if !state_ptr.is_null() {
                    MainWindowLayout::handle_splitter_lbuttonup(&mut *state_ptr);
                }
                LRESULT(0)
            },

            WM_MOUSEMOVE => unsafe {
                if !state_ptr.is_null() {
                    MainWindowLayout::handle_splitter_mousemove(&mut *state_ptr, window, lparam);
                }
                LRESULT(0)
            },

            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }
}
