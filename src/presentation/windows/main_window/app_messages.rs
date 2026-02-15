use crate::application::file_service::WM_APP_FILE_OP_COMPLETE;
use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::windows::main_window::{
    WM_APP_CLOSE_TAB, WM_APP_KEY_EVENT, WM_APP_SYNC_TREE,
};
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

/// # Safety
///
/// This function is unsafe because it handles Win32 application messages and raw pointer operations.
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
        WM_APP_KEY_EVENT => {
            Some(unsafe { KeyboardHandler::handle_app_key_event(state, hwnd, wparam, lparam) })
        }
        WM_APP_SYNC_TREE => {
            state.sync_tree_with_current_path();
            Some(LRESULT(0))
        }
        WM_APP_FILE_OP_COMPLETE => {
            state.handle_file_op_complete(hwnd, wparam.0, lparam.0);
            Some(LRESULT(0))
        }
        WM_APP_CLOSE_TAB => {
            let pane_idx = wparam.0;
            let tab_idx = lparam.0 as usize;
            state.close_tab(hwnd, pane_idx, tab_idx);
            Some(LRESULT(0))
        }
        _ => None,
    }
}
