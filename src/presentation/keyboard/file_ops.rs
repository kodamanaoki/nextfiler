use super::KeyboardHandler;
use super::constants::*;
use crate::presentation::components::menu;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_COMMAND};

impl KeyboardHandler {
    pub fn handle_file_ops(state: &mut WindowState, window: HWND, vkey: u16) -> Option<LRESULT> {
        if vkey == KEY_K {
            state.handle_create_dir(state.pane_manager.active_pane_index, window);
        } else if vkey == KEY_N {
            state.handle_create_file(state.pane_manager.active_pane_index);
        } else if vkey == KEY_E {
            state.handle_edit_file(state.pane_manager.active_pane_index, window);
        } else if vkey == KEY_I {
            state.handle_show_file_properties(state.pane_manager.active_pane_index, window);
        } else if vkey == KEY_B {
            state.handle_duplicate_file(state.pane_manager.active_pane_index, window);
        } else if vkey == KEY_X {
            state.handle_execute_file(state.pane_manager.active_pane_index, window);
        } else if vkey == KEY_P {
            state.handle_compress(state.pane_manager.active_pane_index, window);
        } else if vkey == KEY_U {
            state.handle_extract(state.pane_manager.active_pane_index, window);
        } else if vkey == KEY_T {
            state.handle_update_timestamp(state.pane_manager.active_pane_index, window);
        } else if vkey == VK_DELETE.0 || vkey == KEY_D {
            state.handle_batch_delete(state.pane_manager.active_pane_index, window);
        } else if vkey == KEY_C {
            state.handle_batch_copy_move(state.pane_manager.active_pane_index, false, window);
        } else if vkey == KEY_M {
            state.handle_batch_copy_move(state.pane_manager.active_pane_index, true, window);
        } else if vkey == KEY_R {
            unsafe {
                let _ = SendMessageW(
                    window,
                    WM_COMMAND,
                    Some(WPARAM(menu::IDM_EDIT_RENAME)),
                    Some(LPARAM(0)),
                );
            }
        } else if vkey == KEY_A {
            state.handle_show_properties(state.pane_manager.active_pane_index, window);
        } else {
            return None;
        }

        Some(LRESULT(0))
    }
}
