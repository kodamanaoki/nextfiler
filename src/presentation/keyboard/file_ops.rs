use super::KeyboardHandler;
use super::constants::*;
use crate::presentation::windows::window_state::{
    WindowState, file_execute_controller::FileExecuteController,
    file_operation_controller::FileOperationController,
    file_ops_properties::FilePropertiesController,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;

impl KeyboardHandler {
    pub fn handle_file_ops(state: &mut WindowState, window: HWND, vkey: u16) -> Option<LRESULT> {
        let active_idx = state.ui.pane_manager.active_pane_index;

        if vkey == KEY_K {
            FileOperationController::handle_create_dir(state, window);
        } else if vkey == KEY_N {
            FileOperationController::handle_create_file(state, active_idx);
        } else if vkey == KEY_E {
            FileExecuteController::handle_edit_file(state, active_idx, window);
        } else if vkey == KEY_I {
            FilePropertiesController::handle_show_file_properties(state, active_idx, window);
        } else if vkey == KEY_B {
            FileOperationController::handle_duplicate_file(state, active_idx, window);
        } else if vkey == KEY_X {
            FileExecuteController::handle_execute_file(state, active_idx, window);
        } else if vkey == KEY_P {
            FileOperationController::handle_compress_paths(state, window);
        } else if vkey == KEY_U {
            FileOperationController::handle_extract_paths(state, window);
        } else if vkey == KEY_T {
            FilePropertiesController::handle_update_timestamp(state, active_idx, window);
        } else if vkey == VK_DELETE.0 || vkey == KEY_D {
            FileOperationController::handle_delete_paths(state, window);
        } else if vkey == KEY_C {
            FileOperationController::handle_transfer_paths(state, window, false);
        } else if vkey == KEY_M {
            FileOperationController::handle_transfer_paths(state, window, true);
        } else if vkey == KEY_R {
            FileOperationController::handle_rename_path(state, window);
        } else if vkey == KEY_A {
            FilePropertiesController::handle_show_properties(state, active_idx, window);
        } else if vkey == KEY_Q {
            FileOperationController::handle_toggle_registered_folder(state, window);
        } else {
            return None;
        }

        Some(LRESULT(0))
    }
}
