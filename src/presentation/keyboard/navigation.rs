use super::KeyboardHandler;
use super::constants::*;
use crate::presentation::windows::window_state::WindowState;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, SetFocus, VK_ESCAPE, VK_HOME, VK_RETURN, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetParent, IDYES, MB_ICONQUESTION, MB_YESNO, MessageBoxW, PostQuitMessage,
};
use windows::core::w;

impl KeyboardHandler {
    pub fn handle_navigation(state: &mut WindowState, window: HWND, vkey: u16) -> Option<LRESULT> {
        if vkey == VK_RETURN.0 {
            let mut path_to_navigate = None;

            if let Some(ab) = &state.address_bar {
                let ab_hwnd = ab.get_handle();
                let (focus_hwnd, focus_parent) = unsafe {
                    let f = GetFocus();
                    (f, GetParent(f).unwrap_or_default())
                };

                if ab_hwnd == focus_hwnd || focus_parent == ab_hwnd {
                    path_to_navigate = Some(ab.get_path());
                }
            }

            if let Some(path_str) = path_to_navigate {
                let path = PathBuf::from(&path_str);
                let active_idx = state.active_pane_index;
                let virtual_path = crate::domain::virtual_path::VirtualPath::from_physical(path);
                if state.panes[active_idx]
                    .navigator
                    .set_path(virtual_path)
                    .is_ok()
                {
                    if let Some(ab) = &state.address_bar {
                        ab.add_history(&path_str);
                    }
                    state.history_manager.add_history(path_str);

                    let _ = state.refresh_active_pane(None);
                    if let Some(lv) = &state.panes[active_idx].list_view {
                        let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                    }
                }
                return Some(LRESULT(0));
            }
        } else if vkey == VK_SPACE.0 {
            let active_idx = state.active_pane_index;
            if let Some(lv) = &state.panes[active_idx].list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    lv.toggle_selection(index);

                    let next_index = index + 1;
                    if next_index < lv.get_item_count() {
                        lv.remove_selection_and_focus(index);
                        lv.set_selected_item(next_index);
                        lv.ensure_visible(next_index);
                    }
                }
            }
            return Some(LRESULT(0));
        } else if vkey == VK_HOME.0 {
            let active_idx = state.active_pane_index;
            if let Some(lv) = &state.panes[active_idx].list_view {
                let count = lv.get_item_count();
                if count > 0 {
                    let any_checked = lv.has_any_checked();
                    lv.select_all(!any_checked);
                }
            }
            return Some(LRESULT(0));
        } else if vkey == KEY_L {
            let active_idx = state.active_pane_index;
            let current_path_str = state.panes[active_idx]
                .navigator
                .get_current_path()
                .to_string_lossy();
            let dialog =
                crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
                    window,
                    state.history_manager.clone(),
                );
            if let Some(target_path) = dialog.show(
                "Go to Location",
                &current_path_str,
                state.ui_font.unwrap_or_default(),
            ) {
                state.history_manager.add_history(target_path.clone());
                if let Some(ab) = &state.address_bar {
                    ab.add_history(&target_path);
                }

                let path = PathBuf::from(target_path);
                let virtual_path = crate::domain::virtual_path::VirtualPath::from_physical(path);
                if state.panes[active_idx]
                    .navigator
                    .set_path(virtual_path)
                    .is_ok()
                {
                    let _ = state.refresh_active_pane(None);
                    if let Some(lv) = &state.panes[active_idx].list_view {
                        let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                    }
                }
            }
            state.restore_active_pane_focus();
            return Some(LRESULT(0));
        } else if vkey == KEY_BACKSLASH {
            let active_idx = state.active_pane_index;
            let current_path = state.panes[active_idx].navigator.get_current_path();
            if let Some(p) = current_path.as_physical_path() {
                if let Some(root_path) = p.ancestors().last() {
                    let root_buf = root_path.to_path_buf();
                    let virtual_root =
                        crate::domain::virtual_path::VirtualPath::from_physical(root_buf);
                    if state.panes[active_idx]
                        .navigator
                        .set_path(virtual_root)
                        .is_ok()
                    {
                        let _ = state.refresh_active_pane(Some(""));
                        if let Some(lv) = &state.panes[active_idx].list_view {
                            let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                        }
                    }
                }
            }
            return Some(LRESULT(0));
        } else if vkey == VK_TAB.0 {
            let old_index = state.active_pane_index;
            let count = state.panes.len();
            if count > 1 {
                let new_index = (old_index + 1) % count;
                state.active_pane_index = new_index;
                state.update_ui_state();

                if let Some(lv) = &state.panes[new_index].list_view {
                    let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                }
            }
            return Some(LRESULT(0));
        } else if vkey == VK_ESCAPE.0 {
            let text = w!("終了しますか？");
            let title = w!("確認");
            let result =
                unsafe { MessageBoxW(Some(window), text, title, MB_YESNO | MB_ICONQUESTION) };
            if result == IDYES {
                unsafe {
                    PostQuitMessage(0);
                }
            }
            return Some(LRESULT(0));
        }

        None
    }
}
