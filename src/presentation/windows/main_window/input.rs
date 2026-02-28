use crate::presentation::windows::main_window_actions::MainWindowActions;
use crate::presentation::windows::main_window_layout::MainWindowLayout;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    WM_CONTEXTMENU, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE,
};

/// # Safety
///
/// This function is unsafe because it handles Win32 input messages and raw pointer operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    if state_ptr.is_null() {
        return None;
    }
    let state = unsafe { &mut *state_ptr };

    match msg {
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
            if unsafe { MainWindowLayout::handle_lbutton_down(hwnd, state, x, y) } {
                if let Some(lv) = &state.ui.pane_manager.panes
                    [state.ui.pane_manager.active_pane_index]
                    .active_tab()
                    .list_view
                {
                    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                    let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                }
                Some(LRESULT(0))
            } else {
                None
            }
        }
        WM_LBUTTONUP => {
            unsafe { MainWindowLayout::handle_lbutton_up(hwnd, state) };
            None
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
            unsafe { MainWindowLayout::handle_mouse_move(hwnd, state, x, y) };
            None
        }
        WM_MBUTTONUP => {
            Some(unsafe { MainWindowActions::handle_wm_mbutton_up(state, hwnd, lparam) })
        }
        WM_CONTEXTMENU => {
            Some(unsafe { MainWindowActions::handle_wm_context_menu(state, hwnd, wparam) })
        }
        _ => None,
    }
}
