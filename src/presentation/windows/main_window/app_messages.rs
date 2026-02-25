use crate::application::file_service::WM_APP_FILE_OP_CANCEL;
use crate::application::file_service::WM_APP_FILE_OP_COMPLETE;
use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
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
    // The following use statement is redundant as these are already imported at the top level.
    // However, following the instruction to include it.
    use crate::presentation::windows::main_window::{WM_APP_CLOSE_TAB, WM_APP_SYNC_TREE};

    match msg {
        WM_APP_KEY_EVENT => {
            if state_ptr.is_null() {
                return None;
            }
            let state = unsafe { &mut *state_ptr };
            unsafe {
                KeyboardHandler::handle_app_key_event(state, hwnd, wparam, lparam);
            }
            return Some(LRESULT(0));
        }
        WM_APP_FILE_OP_COMPLETE => {
            if !state_ptr.is_null() {
                unsafe {
                    (*state_ptr).handle_file_op_complete(hwnd, wparam.0, lparam.0);
                }
            }
            return Some(LRESULT(0));
        }
        crate::application::file_service::WM_APP_FILE_OP_PROGRESS => {
            if !state_ptr.is_null() {
                unsafe {
                    (*state_ptr).handle_file_op_progress(hwnd, lparam.0);
                }
            }
            return Some(LRESULT(0));
        }
        WM_APP_FILE_OP_CANCEL => {
            if !state_ptr.is_null() {
                unsafe {
                    (*state_ptr).handle_file_op_cancel(hwnd);
                }
            }
            return Some(LRESULT(0));
        }
        _ => {}
    }

    if msg == WM_APP_SYNC_TREE {
        if !state_ptr.is_null() {
            unsafe {
                (*state_ptr).sync_tree_with_current_path();
            }
        }
        return Some(LRESULT(0));
    }

    if msg == WM_APP_CLOSE_TAB {
        if !state_ptr.is_null() {
            let pane_idx = wparam.0;
            let tab_idx = lparam.0 as usize;
            unsafe {
                (*state_ptr).close_tab(hwnd, pane_idx, tab_idx);
            }
        }
        return Some(LRESULT(0));
    }

    None
}
