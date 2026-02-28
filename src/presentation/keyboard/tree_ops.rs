use super::KeyboardHandler;
use super::constants::*;
use crate::presentation::windows::window_state::WindowState;
use std::os::windows::fs::MetadataExt;
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;

impl KeyboardHandler {
    pub fn handle_tree_ops(state: &mut WindowState, window: HWND, vkey: u16) -> Option<LRESULT> {
        let path = state.get_tree_selected_path()?;

        if vkey == KEY_I {
            state.handle_show_path_properties(path, window);
        } else if vkey == KEY_T {
            state.handle_update_path_timestamp(path, window);
        } else if vkey == VK_DELETE.0 || vkey == KEY_D {
            state.handle_batch_delete(window);
        } else if vkey == KEY_R {
            state.handle_rename_path(window);
        } else if vkey == KEY_A {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let attributes = std::fs::metadata(&path)
                .map(|m| m.file_attributes())
                .unwrap_or(0);
            state.handle_show_path_attributes(path, name, attributes, window);
        } else if vkey == KEY_C {
            state.handle_transfer_paths(window, false);
        } else if vkey == KEY_B {
            state.handle_duplicate_file(state.ui.pane_manager.active_pane_index, window);
        } else if vkey == KEY_M {
            state.handle_transfer_paths(window, true);
        } else {
            return None;
        }

        Some(LRESULT(0))
    }
}
