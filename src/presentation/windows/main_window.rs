pub mod app_message;
pub mod app_messages;
pub mod input;
pub mod layout;
pub mod lifecycle;

use crate::application::history_manager::HistoryManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::FileSystem;
use crate::domain::config::ConfigStore;
use crate::presentation::windows::window_state::{
    LayoutController, PaneController, SearchController, WindowState,
};
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW,
    RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WM_COMMAND, WM_DRAWITEM, WM_NOTIFY,
    WM_TIMER, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

pub const WM_APP_KEY_EVENT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT;
pub const WM_APP_SYNC_TREE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_SYNC_TREE;
pub const WM_APP_CLOSE_TAB: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_CLOSE_TAB;
pub const WM_APP_TAB_SELECTED: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_TAB_SELECTED;
pub const WM_APP_TREE_EXPAND_COMPLETE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_TREE_EXPAND_COMPLETE;

pub struct MainWindow {
    pub handle: HWND,
    /// UI スレッドで `OleInitialize` に成功したか。終了時の `OleUninitialize` を
    /// このスレッドが OLE 初期化を所有している場合だけ呼ぶために保持する。
    ole_initialized: bool,
}

impl MainWindow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        title: &str,
        fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        history_manager: Arc<HistoryManager>,
        registered_folder_manager: Arc<RegisteredFolderManager>,
        config_store: Arc<dyn ConfigStore>,
        factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
        auth_service: Arc<crate::application::auth_service::AuthService>,
        sharepoint_fs: Option<Arc<dyn FileSystem>>,
        onedrive_business_auth_service: Arc<crate::application::auth_service::AuthService>,
        onedrive_personal_auth_service: Arc<crate::application::auth_service::AuthService>,
        google_drive_auth_service: Arc<crate::application::auth_service::AuthService>,
        dropbox_auth_service: Arc<crate::application::auth_service::AuthService>,
        box_auth_service: Arc<crate::application::auth_service::AuthService>,
        onedrive_business_fs: Option<Arc<dyn FileSystem>>,
        onedrive_personal_fs: Option<Arc<dyn FileSystem>>,
        google_drive_fs: Option<Arc<dyn FileSystem>>,
        dropbox_fs: Option<Arc<dyn FileSystem>>,
        box_fs: Option<Arc<dyn FileSystem>>,
    ) -> Result<Self, windows::core::Error> {
        unsafe {
            // UIスレッドで OLE を初期化する。OleInitialize は STA COM（CoInitializeEx）の
            // 上位互換であり、WM_CREATE 内の SHCreateItemFromParsingName 等のシェルAPIに加え、
            // 後続 Phase で必要となる RegisterDragDrop（OleInitialize が前提）も成立させる。
            let hr = windows::Win32::System::Ole::OleInitialize(None);
            let ole_initialized = hr.is_ok();
            if !ole_initialized {
                log::warn!("OleInitialize failed on UI thread: {:?}", hr);
            }

            let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            let class_name = w!("NextFilerMainWindow");

            let wnd_class = windows::Win32::UI::WindowsAndMessaging::WNDCLASSW {
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: instance.into(),
                lpszClassName: class_name,
                hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                    None,
                    windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
                )?,
                ..Default::default()
            };

            RegisterClassW(&wnd_class);

            let config = config_store.load();

            // Load history state
            if let Some(history_config) = &config.history {
                history_manager.load_state(history_config).ok();
            }

            // Load registered folders state
            if let Some(folders) = &config.registered_folders {
                registered_folder_manager.load_state(folders);
            }

            // Create JobManager using FileOperationWindowsNotifier with dummy handle
            let notifier = Arc::new(
                crate::presentation::windows::file_operation_notifier::FileOperationWindowsNotifier::new(
                    HWND(std::ptr::null_mut()),
                ),
            );

            let mut state = Box::new(WindowState::new(
                &config,
                fs.clone(),
                shell_fs,
                sharepoint_fs,
                history_manager,
                registered_folder_manager,
                config_store.clone(),
                factory,
                providers,
                notifier.clone(),
                notifier.clone(),
                notifier.clone(),
                notifier.clone(),
                notifier.clone(),
                Some(auth_service),
                Some(onedrive_business_auth_service),
                Some(onedrive_personal_auth_service),
                Some(google_drive_auth_service),
                Some(dropbox_auth_service),
                Some(box_auth_service),
                onedrive_business_fs,
                onedrive_personal_fs,
                google_drive_fs,
                dropbox_fs,
                box_fs,
            ));
            state.services.config_repository = Some(config_store);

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
                Some(instance.into()),
                Some(Box::into_raw(state) as *mut _),
            )?;

            // Detect DPI and initialize fonts *immediately* after window creation
            // Note: WM_CREATE has already been handled by this point,
            // but we need to ensure the detected DPI is applied before the first visible layout.
            let state_ptr = GetWindowLongPtrW(handle, GWLP_USERDATA) as *mut WindowState;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(handle);
                if dpi > 0 {
                    state.ui.theme_state.update_dpi(dpi);
                    state.ui.theme_state.h_font =
                        Some(state.ui.theme_state.theme.create_font().unwrap_or_default());
                    state.ui.theme_state.ui_font = Some(
                        state
                            .ui
                            .theme_state
                            .theme
                            .create_system_menu_font()
                            .unwrap_or_default(),
                    );
                    // Update Toolbar icons for detected DPI
                    if let Some(tb) = &mut state.ui.ui_components.toolbar {
                        let _ = tb.update_icons(dpi);
                    }
                    // Update cloud status icons for detected DPI
                    if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
                        icons.on_dpi_change(dpi);
                    }
                }
                LayoutController::apply_theme_all(state, handle);

                // Re-trigger layout with the correct DPI applied
                let mut client_rect = windows::Win32::Foundation::RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(
                    handle,
                    &mut client_rect,
                );
                crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                    handle,
                    state,
                    client_rect.right - client_rect.left,
                    client_rect.bottom - client_rect.top,
                );
                PaneController::update_status_bar(state);

                // トースト通知マネージャーを初期化（HWND が確定してから）
                state.ui.toast_manager = Some(
                    crate::presentation::components::toast_notification::ToastManager::new(
                        handle,
                        crate::presentation::constants::layout::STATUS_BAR_HEIGHT,
                    ),
                );
            }

            notifier.set_hwnd(handle);

            // 初期ビューのロール解決（アイコン）を HWND 確定後に再シードする。
            // 初期表示は WM_CREATE 内で同期構築されるが、その時点では ListView が未サイズで
            // viewport が空のためジョブが投入されない。続く WM_SIZE で投入されたジョブは
            // `set_hwnd` 前のため完了通知が HWND=0 で破棄され、かつ `in_flight` に残って
            // 以降の再投入もブロックされる（フォルダー移動するまでアイコンが直らない原因）。
            // ここで `set_items` 経由の再シードを行い、有効な HWND と viewport で投入し直す。
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                for pane_index in 0..state.ui.pane_manager.panes.len() {
                    PaneController::seed_roles_updater_for_pane(state, pane_index);
                }
                // 初期表示フォルダーの監視を装着する (#536)。WM_CREATE での初期列挙は
                // `handle_list_dir_complete` を通らないため、HWND 確定後にここで全ペインへ張る。
                PaneController::reattach_all_watchers(state, handle);
            }

            if config.window.is_maximized {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    handle,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED,
                );
            }

            // メッセージループ開始後に apply_theme_all を確実に実行する。
            // WM_CREATE 内では AllowDarkModeForWindow がまだ false のためダークテーマが
            // 適用されないケースがある。PostMessage でキューに積むことで、メッセージループ
            // 開始後の最初のディスパッチで apply_theme_all が呼ばれることを保証する。
            use crate::presentation::constants::msg::WM_APP_OFFSET_APPLY_THEME;
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
            let _ = PostMessageW(
                Some(handle),
                WM_APP + WM_APP_OFFSET_APPLY_THEME,
                WPARAM(0),
                LPARAM(0),
            );

            Ok(Self {
                handle,
                ole_initialized,
            })
        }
    }

    pub fn run(&self) -> Result<(), windows::core::Error> {
        use crate::presentation::key_event_filter::KeyEventFilter;
        let filter = KeyEventFilter::new(self.handle);
        unsafe {
            let mut message = windows::Win32::UI::WindowsAndMessaging::MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                if filter.process_keydown(&message) {
                    continue;
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            // 初期化と同一の UI スレッドで OLE を解放する（new() の OleInitialize と対称）。
            // OleInitialize が成功した（このスレッドが OLE 初期化を所有する）場合のみ呼ぶ。
            if self.ole_initialized {
                windows::Win32::System::Ole::OleUninitialize();
            }
        }
        Ok(())
    }

    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;

            // 1. Lifecycle messages
            if let Some(res) = lifecycle::handle(hwnd, msg, wparam, lparam, state_ptr) {
                res
            } else if let Some(res) = input::handle(hwnd, msg, wparam, lparam, state_ptr) {
                // 2. Input/Action messages
                res
            } else if let Some(res) = layout::handle(hwnd, msg, wparam, lparam, state_ptr) {
                // 3. Layout/Paint messages
                res
            } else if let Some(res) = app_messages::handle(hwnd, msg, wparam, lparam, state_ptr) {
                // 4. App specified messages
                res
            } else {
                // 5. Special common messages
                match msg {
                    WM_DRAWITEM => {
                        if !state_ptr.is_null() {
                            let state = &*state_ptr;
                            let dis = lparam.0 as *const DRAWITEMSTRUCT;
                            // CtlType ではなく hwndItem でステータスバーを判別する。
                            // Common Control のステータスバーは CtlType=0 を送るため ODT_STATUS(5) では一致しない。
                            let is_status_bar = !dis.is_null()
                                && state
                                    .ui
                                    .ui_components
                                    .status_bar
                                    .as_ref()
                                    .map(|sb| sb.get_handle() == (*dis).hwndItem)
                                    .unwrap_or(false);
                            if is_status_bar
                                && let Some(icons) = &state.ui.ui_components.cloud_status_icons
                            {
                                icons.draw(dis);
                                return LRESULT(1);
                            }
                        }
                        windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                            hwnd, msg, wparam, lparam,
                        )
                    }
                    WM_NOTIFY => {
                        use crate::presentation::windows::main_window_actions::MainWindowActions;
                        if !state_ptr.is_null() {
                            MainWindowActions::handle_wm_notify(&mut *state_ptr, hwnd, lparam)
                        } else {
                            windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                                hwnd, msg, wparam, lparam,
                            )
                        }
                    }
                    WM_TIMER => {
                        if !state_ptr.is_null() {
                            let timer_id = wparam.0;
                            if timer_id == crate::presentation::constants::timer::SEARCH_TIMER_ID {
                                let state = &mut *state_ptr;
                                SearchController::end_search(state, hwnd);
                                PaneController::update_ui_state(state);
                            } else if timer_id
                                == crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID
                            {
                                let state = &*state_ptr;
                                if let Some(auth_service) = state.services.auth_service.clone() {
                                    let hwnd_val = hwnd.0 as isize;
                                    std::thread::spawn(move || {
                                        let hwnd_clone = windows::Win32::Foundation::HWND(
                                            hwnd_val as *mut std::ffi::c_void,
                                        );
                                        match auth_service.try_background_refresh() {
                                            Ok(true) => {
                                                // リフレッシュ実行・成功
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_TOKEN_REFRESHED,
                                                    WPARAM(0),
                                                    LPARAM(0),
                                                );
                                            }
                                            Ok(false) => {
                                                // リフレッシュ不要
                                            }
                                            Err(e) => {
                                                // エラー発生時はエラー文字列のポインタをLPARAMで渡す（app_messagesで解放）
                                                let err_str = e.to_string();
                                                let err_box = Box::new(err_str);
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_TOKEN_REFRESH_FAILED,
                                                    WPARAM(0),
                                                    LPARAM(Box::into_raw(err_box) as isize),
                                                );
                                            }
                                        }
                                    });
                                }
                            } else if timer_id
                                == crate::presentation::constants::timer::ONEDRIVE_BUSINESS_TOKEN_REFRESH_TIMER_ID
                            {
                                let state = &*state_ptr;
                                if let Some(auth_service) = state.services.onedrive_business_auth_service.clone() {
                                    let hwnd_val = hwnd.0 as isize;
                                    std::thread::spawn(move || {
                                        let hwnd_clone = windows::Win32::Foundation::HWND(
                                            hwnd_val as *mut std::ffi::c_void,
                                        );
                                        match auth_service.try_background_refresh() {
                                            Ok(true) => {
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_ODB_TOKEN_REFRESHED,
                                                    WPARAM(0),
                                                    LPARAM(0),
                                                );
                                            }
                                            Ok(false) => {}
                                            Err(e) => {
                                                let err_str = e.to_string();
                                                let err_box = Box::new(err_str);
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_ODB_TOKEN_REFRESH_FAILED,
                                                    WPARAM(0),
                                                    LPARAM(Box::into_raw(err_box) as isize),
                                                );
                                            }
                                        }
                                    });
                                }
                            } else if timer_id
                                == crate::presentation::constants::timer::ONEDRIVE_PERSONAL_TOKEN_REFRESH_TIMER_ID
                            {
                                let state = &*state_ptr;
                                if let Some(auth_service) = state.services.onedrive_personal_auth_service.clone() {
                                    let hwnd_val = hwnd.0 as isize;
                                    std::thread::spawn(move || {
                                        let hwnd_clone = windows::Win32::Foundation::HWND(
                                            hwnd_val as *mut std::ffi::c_void,
                                        );
                                        match auth_service.try_background_refresh() {
                                            Ok(true) => {
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_ODP_TOKEN_REFRESHED,
                                                    WPARAM(0),
                                                    LPARAM(0),
                                                );
                                            }
                                            Ok(false) => {}
                                            Err(e) => {
                                                let err_str = e.to_string();
                                                let err_box = Box::new(err_str);
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_ODP_TOKEN_REFRESH_FAILED,
                                                    WPARAM(0),
                                                    LPARAM(Box::into_raw(err_box) as isize),
                                                );
                                            }
                                        }
                                    });
                                }
                            } else if timer_id
                                == crate::presentation::constants::timer::GOOGLE_DRIVE_TOKEN_REFRESH_TIMER_ID
                            {
                                let state = &*state_ptr;
                                if let Some(auth_service) = state.services.google_drive_auth_service.clone() {
                                    let hwnd_val = hwnd.0 as isize;
                                    std::thread::spawn(move || {
                                        let hwnd_clone = windows::Win32::Foundation::HWND(
                                            hwnd_val as *mut std::ffi::c_void,
                                        );
                                        match auth_service.try_background_refresh() {
                                            Ok(true) => {
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_GD_TOKEN_REFRESHED,
                                                    WPARAM(0),
                                                    LPARAM(0),
                                                );
                                            }
                                            Ok(false) => {}
                                            Err(e) => {
                                                let err_str = e.to_string();
                                                let err_box = Box::new(err_str);
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_GD_TOKEN_REFRESH_FAILED,
                                                    WPARAM(0),
                                                    LPARAM(Box::into_raw(err_box) as isize),
                                                );
                                            }
                                        }
                                    });
                                }
                            } else if timer_id
                                == crate::presentation::constants::timer::DROPBOX_TOKEN_REFRESH_TIMER_ID
                            {
                                let state = &*state_ptr;
                                if let Some(auth_service) = state.services.dropbox_auth_service.clone() {
                                    let hwnd_val = hwnd.0 as isize;
                                    std::thread::spawn(move || {
                                        let hwnd_clone = windows::Win32::Foundation::HWND(
                                            hwnd_val as *mut std::ffi::c_void,
                                        );
                                        match auth_service.try_background_refresh() {
                                            Ok(true) => {
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_DROPBOX_TOKEN_REFRESHED,
                                                    WPARAM(0),
                                                    LPARAM(0),
                                                );
                                            }
                                            Ok(false) => {}
                                            Err(e) => {
                                                let err_str = e.to_string();
                                                let err_box = Box::new(err_str);
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_DROPBOX_TOKEN_REFRESH_FAILED,
                                                    WPARAM(0),
                                                    LPARAM(Box::into_raw(err_box) as isize),
                                                );
                                            }
                                        }
                                    });
                                }
                            } else if timer_id
                                == crate::presentation::constants::timer::BOX_TOKEN_REFRESH_TIMER_ID
                            {
                                let state = &*state_ptr;
                                if let Some(auth_service) = state.services.box_auth_service.clone() {
                                    let hwnd_val = hwnd.0 as isize;
                                    std::thread::spawn(move || {
                                        let hwnd_clone = windows::Win32::Foundation::HWND(
                                            hwnd_val as *mut std::ffi::c_void,
                                        );
                                        match auth_service.try_background_refresh() {
                                            Ok(true) => {
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_BOX_TOKEN_REFRESHED,
                                                    WPARAM(0),
                                                    LPARAM(0),
                                                );
                                            }
                                            Ok(false) => {}
                                            Err(e) => {
                                                let err_str = e.to_string();
                                                let err_box = Box::new(err_str);
                                                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                                                    Some(hwnd_clone),
                                                    crate::presentation::windows::main_window::WM_APP_KEY_EVENT - crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT + crate::presentation::constants::msg::WM_APP_OFFSET_BOX_TOKEN_REFRESH_FAILED,
                                                    WPARAM(0),
                                                    LPARAM(Box::into_raw(err_box) as isize),
                                                );
                                            }
                                        }
                                    });
                                }
                            } else if timer_id
                                == crate::presentation::constants::timer::FOLDER_EXISTENCE_TIMER_ID
                            {
                                // 表示中ローカルフォルダーが外部削除（親より上の階層含む）で消えて
                                // いれば最寄りの祖先へフォールバックする (#552)。
                                PaneController::check_panes_self_deletion(&mut *state_ptr, hwnd);
                            }
                        }
                        LRESULT(0)
                    }
                    WM_COMMAND => {
                        use crate::presentation::command_handler::CommandHandler;
                        if !state_ptr.is_null() {
                            CommandHandler::handle(hwnd, &mut *state_ptr, wparam, lparam);
                        }
                        LRESULT(0)
                    }
                    _ => windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                        hwnd, msg, wparam, lparam,
                    ),
                }
            }
        }
    }
}
