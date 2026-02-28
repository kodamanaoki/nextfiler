use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::constants::id;
use crate::presentation::keyboard::constants::KEY_R;
use crate::presentation::windows::window_state::WindowState;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::{
    LVN_ITEMCHANGING, LVN_KEYDOWN, NM_CLICK, NM_DBLCLK, NM_RETURN, NM_SETFOCUS, NMHDR,
    NMITEMACTIVATE, NMLISTVIEW, NMLVKEYDOWN,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_BACK, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNORMAL, SendMessageW, WM_COMMAND};
use windows::core::PCWSTR;

/// # Safety
///
/// This function is unsafe because it handles Win32 notifications and raw pointer operations.
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    lparam: LPARAM,
    _nmhdr: *const NMHDR,
    code: u32,
) -> Option<LRESULT> {
    if code == LVN_KEYDOWN {
        let key_info = lparam.0 as *const NMLVKEYDOWN;
        if !key_info.is_null() {
            let vkey = unsafe { (*key_info).wVKey };
            if vkey == KEY_R {
                // 'R' key
                // Trigger Rename
                unsafe {
                    SendMessageW(
                        window,
                        WM_COMMAND,
                        Some(WPARAM(menu::IDM_EDIT_RENAME)),
                        Some(LPARAM(0)),
                    );
                }
            } else if vkey == VK_BACK.0 {
                // Backspace - Go up
                let active_idx = state.ui.pane_manager.active_pane_index;
                let current_path = state.ui.pane_manager.panes[active_idx]
                    .active_tab()
                    .navigator
                    .get_current_path()
                    .clone();
                // 遷移前のフォルダ名を取得（フォーカス復帰用）
                let target_name = current_path.file_name();

                if state.ui.pane_manager.panes[active_idx]
                    .active_tab_mut()
                    .navigator
                    .go_up()
                    .is_ok()
                {
                    let _ = state.refresh_active_pane(target_name.as_deref());
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == NM_DBLCLK || code == NM_RETURN {
        let nmhdr = lparam.0 as *const NMHDR;
        let id_from = unsafe { (*nmhdr).idFrom } as i32;
        if id_from == id::LIST_VIEW || id_from == id::LIST_VIEW_2 {
            let active_idx = state.ui.pane_manager.active_pane_index;
            let mut target_select_name = Some("".to_string()); // Default to reset to top

            if let Some(lv) = &state.ui.pane_manager.panes[active_idx]
                .active_tab()
                .list_view
                && let Some(index) = lv.get_focused_item_index()
                && let Some(item) = state.ui.pane_manager.panes[active_idx]
                    .active_tab()
                    .current_items
                    .get(index as usize)
            {
                match item.file_type {
                    crate::domain::FileType::ParentDir => {
                        // 遷移前のフォルダ名（現在のカレント）を取得
                        let current_path = state.ui.pane_manager.panes[active_idx]
                            .active_tab()
                            .navigator
                            .get_current_path()
                            .clone();
                        if let Some(name) = current_path.file_name() {
                            target_select_name = Some(name);
                        }

                        if state.ui.pane_manager.panes[active_idx]
                            .active_tab_mut()
                            .navigator
                            .go_up()
                            .is_ok()
                        {
                            let _ = state.refresh_active_pane(target_select_name.as_deref());
                        }
                    }
                    crate::domain::FileType::Directory => {
                        let target_path = if item.path.to_string_lossy().starts_with("::{")
                            || item.path.is_absolute()
                        {
                            // すでに絶対パスまたはシェルパスの場合はそれを使用
                            VirtualPath::from_string(&item.path.to_string_lossy())
                        } else {
                            // 相対的な場合は結合
                            let current = state.ui.pane_manager.panes[active_idx]
                                .active_tab()
                                .navigator
                                .get_current_path();
                            current.join(&item.name)
                        };

                        if state.ui.pane_manager.panes[active_idx]
                            .active_tab_mut()
                            .navigator
                            .set_path(target_path)
                            .is_ok()
                        {
                            let _ = state.refresh_active_pane(Some(""));
                        }
                    }
                    crate::domain::FileType::Archive => {
                        // アーカイブに入る（現在は物理パスからの遷移のみ想定）
                        let path = item.path.clone();
                        let new_path = VirtualPath::Archive {
                            archive_path: path,
                            internal_path: PathBuf::from(""),
                        };
                        if state.ui.pane_manager.panes[active_idx]
                            .active_tab_mut()
                            .navigator
                            .set_path(new_path)
                            .is_ok()
                        {
                            let _ = state.refresh_active_pane(Some(""));
                        }
                    }
                    _ => {
                        // Handle file execution
                        let path_hstring =
                            windows::core::HSTRING::from(&item.path.to_string_lossy().to_string());
                        let operation = windows::core::w!("open");

                        unsafe {
                            let _ = ShellExecuteW(
                                Some(window),
                                operation,
                                PCWSTR(path_hstring.as_ptr()),
                                PCWSTR::null(),
                                PCWSTR::null(),
                                SW_SHOWNORMAL,
                            );
                        }
                    }
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == NM_SETFOCUS {
        let nmhdr = lparam.0 as *const NMHDR;
        if !nmhdr.is_null() {
            let hwnd_from = unsafe { (*nmhdr).hwndFrom };
            let id_from = unsafe { (*nmhdr).idFrom } as i32;

            // 更新 active_pane_index
            if id_from == crate::presentation::constants::id::LIST_VIEW {
                state.ui.pane_manager.active_pane_index = 0;
            } else if id_from == crate::presentation::constants::id::LIST_VIEW_2 {
                state.ui.pane_manager.active_pane_index = 1;
            }

            state.ui.layout_state.last_focused_pane =
                crate::presentation::windows::window_state::FocusedPane::ListView;
            state.ui.last_focused_hwnd = Some(hwnd_from);
        }
        return Some(LRESULT(0));
    } else if code == NM_CLICK {
        // Handle mouse click
        let nmhdr = lparam.0 as *const NMHDR;
        let item_activate = lparam.0 as *const NMITEMACTIVATE;
        let mut suppress_default = false;
        let mut new_pane_index = None;

        if !item_activate.is_null() {
            let id_from = unsafe { (*nmhdr).idFrom } as i32;
            if id_from == id::LIST_VIEW {
                new_pane_index = Some(0);
            } else if id_from == id::LIST_VIEW_2 {
                new_pane_index = Some(1);
            }

            if unsafe { (*item_activate).iItem } == -1 {
                // Clicked on whitespace
                if let Some(idx) = new_pane_index {
                    state.ui.pane_manager.active_pane_index = idx;
                    if let Some(lv) = &state.ui.pane_manager.panes[idx].active_tab().list_view {
                        lv.set_focus();
                        lv.select_all(false);
                    }
                    // Call update_ui_state to refresh status bar
                    state.update_ui_state();
                }
                suppress_default = true;
            } else if let Some(idx) = new_pane_index {
                state.ui.pane_manager.active_pane_index = idx;

                // Check if modifiers are pressed
                let _ctrl_pressed = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                let _shift_pressed = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };

                state.update_ui_state();
            }
        }
        if suppress_default {
            return Some(LRESULT(1));
        }
        return Some(LRESULT(0));
    } else if code == LVN_ITEMCHANGING {
        let nmlv = lparam.0 as *const NMLISTVIEW;
        if !nmlv.is_null() {
            let nmlv = unsafe { &*nmlv };
            if nmlv.iItem == 0
                && (nmlv.uChanged.0 & windows::Win32::UI::Controls::LVIF_STATE.0) != 0
            {
                // 状態イメージの変更を検出し、インデックス 0 が ".." の場合は拒否する
                let old_state_image =
                    (nmlv.uOldState & windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0) >> 12;
                let new_state_image =
                    (nmlv.uNewState & windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0) >> 12;

                let active_idx = state.ui.pane_manager.active_pane_index;
                if old_state_image != new_state_image
                    && let Some(pane) = state.ui.pane_manager.panes.get(active_idx)
                    && let Some(item) = pane.active_tab().current_items.first()
                    && item.name == ".."
                {
                    return Some(LRESULT(1)); // 変更をブロック
                }
            }
        }
    }
    None
}
