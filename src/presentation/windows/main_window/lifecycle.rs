use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, GWLP_USERDATA, GetWindowPlacement, PostQuitMessage, SW_SHOWMAXIMIZED,
    SetWindowLongPtrW, WA_ACTIVE, WA_CLICKACTIVE, WINDOWPLACEMENT, WM_ACTIVATE, WM_CLOSE,
    WM_CREATE, WM_DESTROY, WM_ENDSESSION, WM_NCCREATE, WM_NCDESTROY, WM_QUERYENDSESSION,
};

/// # Safety
///
/// This function is unsafe because it handles Win32 messages and performs raw pointer operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    match msg {
        WM_NCCREATE => {
            let createstruct = lparam.0 as *const CREATESTRUCTW;
            if !createstruct.is_null() {
                let state = unsafe { (*createstruct).lpCreateParams as *mut WindowState };
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };
            }
            None // Continue processing
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) as u32;
            if (active == WA_ACTIVE || active == WA_CLICKACTIVE) && !state_ptr.is_null() {
                unsafe { (*state_ptr).restore_active_pane_focus() };
            }
            Some(LRESULT(0))
        }
        WM_CREATE => {
            if !state_ptr.is_null()
                && let Err(e) = unsafe { MainWindowInitializer::initialize(hwnd, &mut *state_ptr) }
            {
                log::error!("Initialization failed: {:?}", e);
                return Some(LRESULT(-1));
            }
            Some(LRESULT(0))
        }
        WM_CLOSE => {
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd) };
            Some(LRESULT(0))
        }
        WM_DESTROY => {
            unsafe { handle_wm_destroy(hwnd, state_ptr) };
            Some(LRESULT(0))
        }
        WM_NCDESTROY => {
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            Some(LRESULT(0))
        }
        WM_QUERYENDSESSION => Some(LRESULT(1)),
        WM_ENDSESSION => Some(LRESULT(0)),
        _ => None,
    }
}

/// # Safety
///
/// This function is unsafe because it dereferences the window state pointer and cleans up raw pointers.
unsafe fn handle_wm_destroy(window: HWND, state_ptr: *mut WindowState) {
    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };

        if let Some(config_repo) = &state.config_repository {
            let mut config = config_repo.load();
            let mut placement = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if unsafe { GetWindowPlacement(window, &mut placement).is_ok() } {
                config.window.x = placement.rcNormalPosition.left;
                config.window.y = placement.rcNormalPosition.top;
                config.window.width =
                    placement.rcNormalPosition.right - placement.rcNormalPosition.left;
                config.window.height =
                    placement.rcNormalPosition.bottom - placement.rcNormalPosition.top;
                config.window.is_maximized = placement.showCmd == SW_SHOWMAXIMIZED.0 as u32;
            }
            config.window.splitter_pos = Some(state.layout_state.pane_splitter_pos);
            state.save_config(Some(window));
        }

        let _ = unsafe { Box::from_raw(state_ptr) };
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
    }
    unsafe { PostQuitMessage(0) };
}
