use crate::application::history_manager::HistoryManager;
use crate::domain::FileSystem;
use crate::infrastructure::config_repository::ConfigRepository;
use crate::presentation::windows::window_state::WindowState;
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW,
    PostQuitMessage, RegisterClassW, SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE,
    WM_DESTROY, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

pub const WM_APP_KEY_EVENT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_KEY_EVENT;
pub const WM_APP_SYNC_TREE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_SYNC_TREE;
pub const WM_APP_CLOSE_TAB: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP
    + crate::presentation::constants::msg::WM_APP_OFFSET_CLOSE_TAB;

pub struct MainWindow {
    pub handle: HWND,
}

impl MainWindow {
    pub fn new(
        title: &str,
        fs: Arc<dyn FileSystem>,
        history_manager: Arc<HistoryManager>,
        config_repository: ConfigRepository,
        factory: Box<dyn crate::domain::archive_provider::ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn crate::domain::archive_provider::ArchiveProvider>>,
    ) -> Result<Self, windows::core::Error> {
        unsafe {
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

            let config = config_repository.load();
            let mut state = Box::new(WindowState::new(
                &config,
                fs,
                history_manager,
                factory,
                providers,
            ));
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
                Some(instance.into()),
                Some(Box::into_raw(state) as *mut _), // Pass state as lpParam
            )?;

            if config.window.is_maximized {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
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
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        Ok(())
    }

    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;

            if msg == windows::Win32::UI::WindowsAndMessaging::WM_NCCREATE {
                let createstruct =
                    lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
                if !createstruct.is_null() {
                    let state = (*createstruct).lpCreateParams as *mut WindowState;
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
                }
            }

            match msg {
                windows::Win32::UI::WindowsAndMessaging::WM_ACTIVATE => {
                    let active = (wparam.0 & 0xFFFF) as u32;
                    if active == windows::Win32::UI::WindowsAndMessaging::WA_ACTIVE
                        || active == windows::Win32::UI::WindowsAndMessaging::WA_CLICKACTIVE
                    {
                        if !state_ptr.is_null() {
                            let state = &mut *state_ptr;
                            state.restore_active_pane_focus();
                        }
                    }
                    LRESULT(0)
                }
                windows::Win32::UI::WindowsAndMessaging::WM_CREATE => {
                    use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        if let Err(e) = MainWindowInitializer::initialize(hwnd, state) {
                            log::error!("Initialization failed: {:?}", e);
                            return LRESULT(-1);
                        }
                    }
                    LRESULT(0)
                }
                windows::Win32::UI::WindowsAndMessaging::WM_SIZE => {
                    use crate::presentation::windows::main_window_layout::MainWindowLayout;
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        let width = (lparam.0 & 0xFFFF) as i32;
                        let height = ((lparam.0 >> 16) & 0xFFFF) as i32;
                        MainWindowLayout::layout(hwnd, state, width, height);
                    }
                    LRESULT(0)
                }
                windows::Win32::UI::WindowsAndMessaging::WM_PAINT => {
                    use windows::Win32::Graphics::Gdi::{
                        BeginPaint, COLOR_WINDOW, EndPaint, FillRect, HBRUSH, PAINTSTRUCT,
                    };
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);

                    // Fill background to clear artifacts
                    let brush = HBRUSH((COLOR_WINDOW.0 + 1) as isize as *mut _);
                    let _ = FillRect(hdc, &ps.rcPaint, brush);

                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                windows::Win32::UI::WindowsAndMessaging::WM_DRAWITEM => {
                    use crate::presentation::constants::id;
                    use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
                    let draw_item_struct = lparam.0 as *const DRAWITEMSTRUCT;
                    if !draw_item_struct.is_null() && !state_ptr.is_null() {
                        let ds = &*draw_item_struct;
                        let state = &mut *state_ptr;

                        let pane_idx = if ds.CtlID as i32 == id::TAB_CONTROL_1 {
                            0
                        } else if ds.CtlID as i32 == id::TAB_CONTROL_2 {
                            1
                        } else {
                            return LRESULT(0);
                        };

                        if pane_idx < state.panes.len() {
                            let pane = &mut state.panes[pane_idx];
                            if let Some(tc) = &pane.tab_control {
                                let tab_idx = ds.itemID as usize;
                                if tab_idx < pane.tabs.len() {
                                    let is_active = tab_idx == pane.active_tab_index;
                                    let text = pane.tabs[tab_idx].get_name();

                                    // Update close button rect for hit testing
                                    let rect = ds.rcItem;
                                    let close_size = 12;
                                    let close_rect = windows::Win32::Foundation::RECT {
                                        left: rect.right - 18,
                                        top: rect.top + (rect.bottom - rect.top - close_size) / 2,
                                        right: rect.right - 18 + close_size,
                                        bottom: rect.top
                                            + (rect.bottom - rect.top - close_size) / 2
                                            + close_size,
                                    };
                                    pane.tabs[tab_idx].close_btn_rect = close_rect;

                                    tc.draw_item(ds, &text, is_active);
                                    return LRESULT(1);
                                }
                            }
                        }
                    }
                    LRESULT(0)
                }
                windows::Win32::UI::WindowsAndMessaging::WM_NOTIFY => {
                    use crate::presentation::windows::main_window_actions::MainWindowActions;
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        MainWindowActions::handle_wm_notify(state, hwnd, lparam)
                    } else {
                        windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                            hwnd, msg, wparam, lparam,
                        )
                    }
                }
                windows::Win32::UI::WindowsAndMessaging::WM_COMMAND => {
                    use crate::presentation::command_handler::CommandHandler;
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        CommandHandler::handle(hwnd, state, wparam, lparam);
                    }
                    LRESULT(0)
                }
                windows::Win32::UI::WindowsAndMessaging::WM_CONTEXTMENU => {
                    use crate::presentation::windows::main_window_actions::MainWindowActions;
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        MainWindowActions::handle_wm_context_menu(state, hwnd, wparam)
                    } else {
                        windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                            hwnd, msg, wparam, lparam,
                        )
                    }
                }
                windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN => {
                    use crate::presentation::windows::main_window_layout::MainWindowLayout;
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        let x = (lparam.0 & 0xFFFF) as i32;
                        let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
                        if MainWindowLayout::handle_lbutton_down(hwnd, state, x, y) {
                            return LRESULT(0);
                        }
                    }
                    windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                        hwnd, msg, wparam, lparam,
                    )
                }
                windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP => {
                    use crate::presentation::windows::main_window_layout::MainWindowLayout;
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        MainWindowLayout::handle_lbutton_up(hwnd, state);
                    }
                    windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                        hwnd, msg, wparam, lparam,
                    )
                }
                windows::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE => {
                    use crate::presentation::windows::main_window_layout::MainWindowLayout;
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        let x = (lparam.0 & 0xFFFF) as i32;
                        let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
                        MainWindowLayout::handle_mouse_move(hwnd, state, x, y);
                    }
                    windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                        hwnd, msg, wparam, lparam,
                    )
                }
                windows::Win32::UI::WindowsAndMessaging::WM_MBUTTONUP => {
                    use crate::presentation::windows::main_window_actions::MainWindowActions;
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        MainWindowActions::handle_wm_mbutton_up(state, hwnd, lparam)
                    } else {
                        windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                            hwnd, msg, wparam, lparam,
                        )
                    }
                }
                windows::Win32::UI::WindowsAndMessaging::WM_GETMINMAXINFO => {
                    let minmax =
                        lparam.0 as *mut windows::Win32::UI::WindowsAndMessaging::MINMAXINFO;
                    if !minmax.is_null() {
                        use crate::presentation::constants::layout;
                        (*minmax).ptMinTrackSize.x = layout::MIN_WINDOW_WIDTH;
                        (*minmax).ptMinTrackSize.y = layout::MIN_WINDOW_HEIGHT;
                    }
                    LRESULT(0)
                }
                windows::Win32::UI::WindowsAndMessaging::WM_CLOSE => {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
                    LRESULT(0)
                }
                WM_DESTROY => Self::handle_wm_destroy(hwnd, state_ptr),
                windows::Win32::UI::WindowsAndMessaging::WM_NCDESTROY => {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    LRESULT(0)
                }
                windows::Win32::UI::WindowsAndMessaging::WM_QUERYENDSESSION => {
                    LRESULT(1) // TRUE to allow shutdown
                }
                windows::Win32::UI::WindowsAndMessaging::WM_ENDSESSION => LRESULT(0),
                WM_APP_KEY_EVENT => {
                    use crate::presentation::keyboard::KeyboardHandler;
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        KeyboardHandler::handle_app_key_event(state, hwnd, wparam, lparam)
                    } else {
                        LRESULT(0)
                    }
                }
                WM_APP_SYNC_TREE => {
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        state.sync_tree_with_current_path();
                    }
                    LRESULT(0)
                }
                crate::application::file_service::WM_APP_FILE_OP_COMPLETE => {
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        state.handle_file_op_complete(hwnd, wparam.0, lparam.0);
                    }
                    LRESULT(0)
                }
                WM_APP_CLOSE_TAB => {
                    if !state_ptr.is_null() {
                        let state = &mut *state_ptr;
                        let pane_idx = wparam.0;
                        let tab_idx = lparam.0 as usize;
                        state.close_tab(hwnd, pane_idx, tab_idx);
                    }
                    LRESULT(0)
                }
                _ => windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                    hwnd, msg, wparam, lparam,
                ),
            }
        }
    }

    unsafe fn handle_wm_destroy(window: HWND, state_ptr: *mut WindowState) -> LRESULT {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };

            // Save window state
            if let (Some(config_repo), handle) = (&state.config_repository, window) {
                let mut config = config_repo.load();
                let mut placement = windows::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT {
                    length: std::mem::size_of::<
                        windows::Win32::UI::WindowsAndMessaging::WINDOWPLACEMENT,
                    >() as u32,
                    ..Default::default()
                };
                if unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetWindowPlacement(
                        handle,
                        &mut placement,
                    )
                }
                .is_ok()
                {
                    config.window.x = placement.rcNormalPosition.left;
                    config.window.y = placement.rcNormalPosition.top;
                    config.window.width =
                        placement.rcNormalPosition.right - placement.rcNormalPosition.left;
                    config.window.height =
                        placement.rcNormalPosition.bottom - placement.rcNormalPosition.top;
                    config.window.is_maximized = placement.showCmd
                        == windows::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED.0 as u32;
                }
                config.window.splitter_pos = Some(state.splitter_pos);

                // Update config object locally for legacy compatibility or rely on save_config
                // calling save_config() is cleaner as it encapsulates the logic
                state.save_config(Some(window));
            }

            // Cleanup theme
            // state.theme.cleanup();

            // Drop WindowState
            let _ = unsafe { Box::from_raw(state_ptr) };
            unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
        }
        unsafe { PostQuitMessage(0) };
        LRESULT(0)
    }
}
