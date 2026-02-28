use super::KeyboardHandler;
use super::constants::*;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;

impl KeyboardHandler {
    pub fn handle_file_ops(state: &mut WindowState, window: HWND, vkey: u16) -> Option<LRESULT> {
        if vkey == KEY_K {
            state.handle_create_dir(window);
        } else if vkey == KEY_N {
            state.handle_create_file(state.ui.pane_manager.active_pane_index);
        } else if vkey == KEY_E {
            state.handle_edit_file(state.ui.pane_manager.active_pane_index, window);
        } else if vkey == KEY_I {
            state.handle_show_file_properties(state.ui.pane_manager.active_pane_index, window);
        } else if vkey == KEY_B {
            state.handle_duplicate_file(state.ui.pane_manager.active_pane_index, window);
        } else if vkey == KEY_X {
            state.handle_execute_file(state.ui.pane_manager.active_pane_index, window);
        } else if vkey == KEY_P {
            state.handle_compress_paths(window);
        } else if vkey == KEY_U {
            state.handle_extract_paths(window);
        } else if vkey == KEY_T {
            state.handle_update_timestamp(state.ui.pane_manager.active_pane_index, window);
        } else if vkey == VK_DELETE.0 || vkey == KEY_D {
            state.handle_batch_delete(window);
        } else if vkey == KEY_C {
            state.handle_transfer_paths(window, false);
        } else if vkey == KEY_M {
            state.handle_transfer_paths(window, true);
        } else if vkey == KEY_R {
            state.handle_rename_path(window);
        } else if vkey == KEY_A {
            state.handle_show_properties(state.ui.pane_manager.active_pane_index, window);
        } else {
            return None;
        }

        Some(LRESULT(0))
    }
}
