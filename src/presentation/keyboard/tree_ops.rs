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

        if vkey == KEY_I {
            FilePropertiesController::handle_show_path_properties(state, path, window);
        } else if vkey == KEY_T {
            // TODO: Create a method in FilePropertiesController for this
            // FilePropertiesController::handle_update_path_timestamp_dialog(state, path, window);
        } else if vkey == VK_DELETE.0 || vkey == KEY_D {
            FileOperationController::handle_delete_paths(state, window);
        } else if vkey == KEY_R {
            FileOperationController::handle_rename_path(state, window);
        } else if vkey == KEY_A {
            FilePropertiesController::handle_show_path_attributes(state, path, window);
        } else if vkey == KEY_C {
            FileOperationController::handle_transfer_paths(state, window, false);
        } else if vkey == KEY_B {
            FileOperationController::handle_duplicate_file(state, active_pane_idx, window);
        } else if vkey == KEY_M {
            FileOperationController::handle_transfer_paths(state, window, true);
        } else {
            return None;
        }

        Some(LRESULT(0))
    }
}
