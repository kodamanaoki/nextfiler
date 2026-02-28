use crate::application::file_service::WM_APP_FILE_OP_CANCEL;
use crate::application::file_service::WM_APP_FILE_OP_COMPLETE;
use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::{
    WindowState, file_operation_controller::FileOperationController,
    pane_controller::PaneController, tree_controller::TreeController,
};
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
                    FileOperationController::handle_file_op_complete(
                        &mut *state_ptr,
                        hwnd,
                        wparam.0,
                        lparam.0,
                    );
                }
            }
            return Some(LRESULT(0));
        }
        crate::application::file_service::WM_APP_FILE_OP_PROGRESS => {
            if !state_ptr.is_null() {
                unsafe {
                    FileOperationController::handle_file_op_progress(
                        &mut *state_ptr,
                        hwnd,
                        lparam.0,
                    );
                }
            }
            return Some(LRESULT(0));
        }
        WM_APP_FILE_OP_CANCEL => {
            if !state_ptr.is_null() {
                unsafe {
                    if let Some(fs) = &(*state_ptr).services.file_service {
                        fs.request_cancel();
                    }
                }
            }
            return Some(LRESULT(0));
        }
        _ => {}
    }

    if msg == WM_APP_SYNC_TREE {
        if !state_ptr.is_null() {
            unsafe {
                TreeController::sync_tree_with_current_path(&mut *state_ptr);
            }
        }
        return Some(LRESULT(0));
    }

    if msg == WM_APP_CLOSE_TAB {
        if !state_ptr.is_null() {
            let pane_idx = wparam.0;
            let tab_identifier = lparam;
            unsafe {
                PaneController::close_tab(&mut *state_ptr, hwnd, pane_idx, tab_identifier);
            }
        }
        return Some(LRESULT(0));
    }

    None
}
