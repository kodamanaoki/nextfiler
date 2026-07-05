use super::KeyboardHandler;
use super::constants::*;
use crate::presentation::windows::window_state::{
    WindowState, file_execute_controller::FileExecuteController,
    file_operation_controller::FileOperationController,
    file_ops_properties::FilePropertiesController, undo_controller::UndoController,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;

impl KeyboardHandler {
    pub fn handle_shift_file_ops(
        state: &mut WindowState,
        window: HWND,
        vkey: u16,
    ) -> Option<LRESULT> {
        match vkey {
            KEY_C => {
                FileOperationController::handle_transfer_to_registered_folder(state, window, false)
            }
            KEY_M => {
                FileOperationController::handle_transfer_to_registered_folder(state, window, true)
            }
            // Shift+P: カレントフォルダーをピン留めにトグル（#657）。Q=登録フォルダーと対になる。
            // ここで捕捉しないと素の P（圧縮）へフォールスルーしてしまうため、明示的に処理する。
            KEY_P => FileOperationController::handle_toggle_pinned_folder(state, window),
            _ => return None,
        }
        Some(LRESULT(0))
    }

    pub fn handle_file_ops(state: &mut WindowState, window: HWND, vkey: u16) -> Option<LRESULT> {
        let active_idx = state.ui.pane_manager.active_pane_index;
        match vkey {
            KEY_K => FileOperationController::handle_create_dir(state, window),
            KEY_N => FileOperationController::handle_create_file(state, active_idx),
            KEY_E => FileExecuteController::handle_edit_file(state, active_idx, window),
            KEY_I => {
                FilePropertiesController::handle_show_file_properties(state, active_idx, window);
            }
            KEY_B => FileOperationController::handle_duplicate_file(state, active_idx, window),
            KEY_X => FileExecuteController::handle_execute_file(state, active_idx, window),
            KEY_P => FileOperationController::handle_compress_paths(state, window),
            KEY_U => FileOperationController::handle_extract_paths(state, window),
            KEY_T => FilePropertiesController::handle_update_timestamp(state, active_idx, window),
            v if v == KEY_D || v == VK_DELETE.0 => {
                FileOperationController::handle_delete_paths(state, window);
            }
            KEY_C => FileOperationController::handle_transfer_paths(state, window, false),
            KEY_M => FileOperationController::handle_transfer_paths(state, window, true),
            KEY_R => FileOperationController::handle_rename_path(state, window),
            KEY_A => FilePropertiesController::handle_show_properties(state, active_idx, window),
            KEY_Q => FileOperationController::handle_toggle_registered_folder(state, window),
            KEY_Z => UndoController::perform_undo(state, window),
            KEY_Y => UndoController::perform_redo(state, window),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}
