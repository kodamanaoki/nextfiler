use super::KeyboardHandler;
use super::constants::*;
use crate::presentation::windows::window_state::{
    FileOperationController, FilePropertiesController, TreeController, WindowState,
};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;

impl KeyboardHandler {
    pub fn handle_tree_ops(state: &mut WindowState, window: HWND, vkey: u16) -> Option<LRESULT> {
        let path = TreeController::get_tree_selected_path(state)?;
        let active_pane_idx = state.ui.pane_manager.active_pane_index;
        match vkey {
            KEY_I => FilePropertiesController::handle_show_path_properties(state, path, window),
            KEY_T => {
                // TODO: FilePropertiesController::handle_update_path_timestamp_dialog(state, path, window)
            }
            v if v == KEY_D || v == VK_DELETE.0 => {
                FileOperationController::handle_delete_paths(state, window);
            }
            KEY_R => FileOperationController::handle_rename_path(state, window),
            KEY_A => FilePropertiesController::handle_show_path_attributes(state, path, window),
            KEY_C => FileOperationController::handle_transfer_paths(state, window, false),
            KEY_B => FileOperationController::handle_duplicate_file(state, active_pane_idx, window),
            KEY_M => FileOperationController::handle_transfer_paths(state, window, true),
            _ => return None,
        }
        Some(LRESULT(0))
    }
}
