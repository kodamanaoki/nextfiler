use crate::presentation::components::menu;
use crate::presentation::components::toolbar;
use crate::presentation::keyboard::constants::{KEY_C, KEY_K, KEY_M};
use crate::presentation::windows::main_window::WM_APP_KEY_EVENT;
use crate::presentation::windows::window_state::WindowState;
use log;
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
            let active_idx = state.ui.pane_manager.active_pane_index;
            let active_pane = &state.ui.pane_manager.panes[active_idx];
            if let Some(lv) = &active_pane.active_tab().list_view
                && let Some(index) = lv.get_focused_item_index()
                && let Some(item) = active_pane.active_tab().current_items.get(index as usize)
            {
                let current_name = item.name.clone();
                let dialog =
                    crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
                        window,
                        state.services.history_manager.clone(),
                    );
                if let Some(new_name) = dialog
                    .show(
                        &crate::fl!("toolbar-rename"),
                        &current_name,
                        state.services.history_manager.get_history(),
                        state.ui.theme_state.ui_font.unwrap_or_default(),
                    )
                    .unwrap_or_else(|e| {
                        log::error!("FileOperationDialog::show failed: {}", e);
                        None
                    })
                    && new_name != current_name
                    && let Some(fs) = &state.services.file_service
                {
                    fs.request_rename(item.path.clone(), new_name, Some(window));
                }
            }
            state.restore_active_pane_focus();
            return Some(LRESULT(0));
        }

        if id_val == menu::IDM_FILE_PROPERTIES {
            state.handle_show_properties(state.ui.pane_manager.active_pane_index, window);
            return Some(LRESULT(0));
        }

        None
    }
}
