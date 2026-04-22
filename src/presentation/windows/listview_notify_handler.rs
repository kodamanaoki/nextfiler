use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::constants::id;
use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::keyboard::constants::KEY_R;
use crate::presentation::windows::window_state::tree_controller::TreeController;
use crate::presentation::windows::window_state::{PaneController, SearchController, WindowState};
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::{
    LVIF_STATE, LVN_ITEMCHANGED, LVN_ITEMCHANGING, LVN_KEYDOWN, NM_CLICK, NM_DBLCLK, NM_RETURN,
    NM_SETFOCUS, NMHDR, NMITEMACTIVATE, NMLISTVIEW, NMLVKEYDOWN,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_BACK, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_COMMAND};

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
                if state.ui.search_state.is_searching {
                    // 検索中: クエリ末尾1文字削除、1文字なら検索終了
                    if state.ui.search_state.query.len() > 1 {
                        state.ui.search_state.query.pop();
                        state.ui.search_state.last_match_index = None;
                        KeyboardHandler::perform_search_and_jump(state, false);
                    } else {
                        SearchController::end_search(state, window);
                        PaneController::update_ui_state(state);
                    }
                } else {
                    // Backspace - Go up
                    let active_idx = state.ui.pane_manager.active_pane_index;
                    let current_path = state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .clone();
                    // 遷移前のフォルダ名を取得（フォーカス復帰用）
                    let target_name = current_path.file_name();

                    if let Ok(items) = PaneController::go_up(state, active_idx) {
                        let _ = PaneController::apply_items_to_active_pane(
                            state,
                            items,
                            target_name.as_deref(),
                        );
                        TreeController::sync_tree_with_current_path(state, window);
                    }
                }
            }
        }
        return Some(LRESULT(0));
    } else if code == NM_DBLCLK || code == NM_RETURN {
        let nmhdr = lparam.0 as *const NMHDR;
        let id_from = unsafe { (*nmhdr).idFrom } as i32;
        if id_from == id::LIST_VIEW || id_from == id::LIST_VIEW_2 {
            if state.ui.search_state.is_searching {
                SearchController::end_search(state, window);
                PaneController::update_ui_state(state);
            }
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

                        if let Ok(items) = PaneController::go_up(state, active_idx) {
                            let _ = PaneController::apply_items_to_active_pane(
                                state,
                                items,
                                target_select_name.as_deref(),
                            );
                            TreeController::sync_tree_with_current_path(state, window);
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

                        if let Ok(items) = PaneController::set_path(state, active_idx, target_path)
                        {
                            let _ =
                                PaneController::apply_items_to_active_pane(state, items, Some(""));
                            TreeController::sync_tree_with_current_path(state, window);
                        }
                    }
                    crate::domain::FileType::Archive => {
                        // アーカイブに入る（現在は物理パスからの遷移のみ想定）
                        let path = item.path.clone();
                        let new_path = VirtualPath::Archive {
                            archive_path: path,
                            internal_path: PathBuf::from(""),
                        };
                        if let Ok(items) = PaneController::set_path(state, active_idx, new_path) {
                            let _ =
                                PaneController::apply_items_to_active_pane(state, items, Some(""));
                        }
                    }
                    _ => {
                        // Handle file execution
                        if let Some(shell_fs) = state.services.file_system.as_shell_actionable() {
                            let _ = shell_fs.execute(&item.path, Some(window.0 as isize));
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
                    PaneController::update_ui_state(state);
                }
                suppress_default = true;
            } else if let Some(idx) = new_pane_index {
                state.ui.pane_manager.active_pane_index = idx;

                // Check if modifiers are pressed
                let _ctrl_pressed = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
                let _shift_pressed = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };

                PaneController::update_ui_state(state);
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
    } else if code == LVN_ITEMCHANGED {
        // マウスクリックで Win32 が経由する image_index=1（空の□）をスキップする。
        // 0（非表示）→ 1 の場合は 2（チェック済み）に、2 → 1 の場合は 0（非表示）に即補正する。
        let nmlv = lparam.0 as *const NMLISTVIEW;
        if !nmlv.is_null() {
            let nmlv_ref = unsafe { &*nmlv };
            if (nmlv_ref.uChanged.0 & LVIF_STATE.0) != 0 {
                let new_state_image =
                    (nmlv_ref.uNewState & windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0)
                        >> 12;
                if new_state_image == 1 {
                    let old_state_image = (nmlv_ref.uOldState
                        & windows::Win32::UI::Controls::LVIS_STATEIMAGEMASK.0)
                        >> 12;
                    let corrected = if old_state_image == 0 { 2 } else { 0 };
                    let item_index = nmlv_ref.iItem;
                    let hwnd_from = unsafe { (*(lparam.0 as *const NMHDR)).hwndFrom };
                    for pane in &state.ui.pane_manager.panes {
                        if let Some(lv) = &pane.active_tab().list_view
                            && lv.get_handle() == hwnd_from
                        {
                            lv.set_item_state_image(item_index, corrected);
                            break;
                        }
                    }
                }
            }
        }
    }
    None
}
