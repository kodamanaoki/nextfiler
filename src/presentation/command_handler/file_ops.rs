use crate::presentation::components::menu;
use crate::presentation::components::toolbar;
use crate::presentation::keyboard::constants::{KEY_C, KEY_K, KEY_M};
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::{
    WindowState, file_operation_controller::FileOperationController,
    file_ops_properties::FilePropertiesController, layout_controller::LayoutController,
    pane_controller::PaneController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

pub struct FileOpsHandler;

impl FileOpsHandler {
    pub fn handle(window: HWND, state: &mut WindowState, id: u32) -> Option<LRESULT> {
        let id_val = id as usize;

        if id_val == menu::IDM_DIR_NEW || id_val == toolbar::ID_BTN_MKDIR as usize {
            unsafe {
                SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(KEY_K as usize)),
                    Some(LPARAM(0)),
                );
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_COPY || id_val == toolbar::ID_BTN_COPY as usize {
            unsafe {
                SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(KEY_C as usize)),
                    Some(LPARAM(0)),
                );
            }
            return Some(LRESULT(0));
        }
        if id_val == menu::IDM_EDIT_MOVE
            || id_val == toolbar::ID_BTN_MOVE as usize
            || id_val == menu::IDM_EDIT_CUT
        {
            unsafe {
                SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(KEY_M as usize)),
                    Some(LPARAM(0)),
                );
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_DELETE || id_val == toolbar::ID_BTN_DELETE as usize {
            unsafe {
                SendMessageW(
                    window,
                    WM_APP_KEY_EVENT,
                    Some(WPARAM(VK_DELETE.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_RENAME || id_val == toolbar::ID_BTN_RENAME as usize {
            FileOperationController::handle_rename_path(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_UNDO {
            crate::presentation::windows::window_state::UndoController::perform_undo(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_REDO {
            crate::presentation::windows::window_state::UndoController::perform_redo(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_FILE_PROPERTIES {
            FilePropertiesController::handle_show_properties(
                state,
                state.ui.pane_manager.active_pane_index,
                window,
            );
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_TOGGLE_REGISTERED_FOLDER {
            FileOperationController::handle_toggle_registered_folder(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_TOGGLE_REGISTERED_FOLDER_ITEM {
            FileOperationController::handle_toggle_registered_folder_item(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_TOGGLE_PINNED_ITEM {
            FileOperationController::handle_toggle_pinned_item(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_UNPIN {
            FileOperationController::handle_unpin_tree_node(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_EDIT_RESTORE {
            FileOperationController::handle_restore_items(state, window);
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG {
            let manager = state.services.registered_folder_manager.clone();
            let h_font = state.ui.theme_state.h_font.unwrap_or_default();
            let (nav_path, changed) = state
                .services
                .dialog_service
                .show_registered_folder_dialog(window, manager, h_font, None);

            if changed {
                LayoutController::save_config(state, None);
            }

            if let Some(path_str) = nav_path {
                let path = crate::domain::virtual_path::VirtualPath::from_string(&path_str);
                let active_idx = state.ui.pane_manager.active_pane_index;
                PaneController::navigate_to_path(
                    state,
                    window,
                    active_idx,
                    path,
                    Some(String::new()),
                );
            }

            LayoutController::restore_active_pane_focus(state);
            return Some(LRESULT(0));
        }

        None
    }
}
