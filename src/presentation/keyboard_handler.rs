use crate::presentation::components::menu;

use crate::presentation::windows::window_state::WindowState;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_HOME, VK_RETURN,
    VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetParent, IDYES, MB_ICONQUESTION, MB_YESNO, MessageBoxW, PostQuitMessage, SendMessageW,
    WM_COMMAND, WM_SIZE,
};
use windows::core::w;

// Constants for custom keys
pub const KEY_T: u16 = 0x54;
pub const KEY_C: u16 = 0x43;
pub const KEY_D: u16 = 0x44;
pub const KEY_K: u16 = 0x4B;
pub const KEY_L: u16 = 0x4C;
pub const KEY_M: u16 = 0x4D;
pub const KEY_N: u16 = 0x4E;
pub const KEY_E: u16 = 0x45;
pub const KEY_I: u16 = 0x49;
pub const KEY_B: u16 = 0x42;
pub const KEY_R: u16 = 0x52;
pub const KEY_A: u16 = 0x41;
pub const KEY_1: u16 = 0x31;
pub const KEY_2: u16 = 0x32;
pub const KEY_3: u16 = 0x33;
pub const KEY_X: u16 = 0x58;
pub const KEY_P: u16 = 0x50;
pub const KEY_U: u16 = 0x55;
pub const KEY_BACKSLASH: u16 = 0xDC;

pub struct KeyboardHandler;

impl KeyboardHandler {
    pub unsafe fn handle_app_key_event(
        state: &mut WindowState,
        window: HWND,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> LRESULT {
        let vkey = wparam.0 as u16;

        // Ctrlキーが押されているかチェック
        let ctrl_pressed = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };

        // タイムアウトチェック (移動しました)

        // A-Zキーの範囲チェック (0x41='A', 0x5A='Z')
        if (0x41..=0x5A).contains(&vkey) {
            let c = (vkey as u8) as char;

            // 検索モード開始/次へ: Ctrl+A-Z (最優先)
            if ctrl_pressed {
                let c_lower = c.to_ascii_lowercase();
                // 既に検索モードで、かつクエリが1文字で、かつその文字が同じ場合
                if state.is_searching
                    && state.search_query.len() == 1
                    && state.search_query.starts_with(c_lower)
                {
                    // タイムアウト延長
                    state.search_last_input = std::time::Instant::now();
                    // 同じ文字の次の候補を検索
                    Self::perform_search_and_jump(state, true);
                } else {
                    // 新規検索リセット
                    // 現在選択中のアイテムが同じ文字で始まっているか確認
                    let mut start_from_current = false;
                    let mut current_focused_index = None;

                    {
                        let active_pane = &state.panes[state.active_pane_index];
                        if let Some(lv) = &active_pane.list_view {
                            if let Some(idx) = lv.get_focused_item_index() {
                                if let Some(item) = active_pane.current_items.get(idx as usize) {
                                    if item.name.to_lowercase().starts_with(c_lower) {
                                        start_from_current = true;
                                        current_focused_index = Some(idx);
                                    }
                                }
                            }
                        }
                    }

                    state.start_search(c);

                    if start_from_current {
                        state.search_last_match_index = current_focused_index;
                        Self::perform_search_and_jump(state, true);
                    } else {
                        Self::perform_search_and_jump(state, false);
                    }
                }
                return LRESULT(0);
            }

            // ========== 単独キーコマンドの優先処理 ==========
            // 以下のキーはコマンドキーなので、検索モード中でも検索を終了してコマンド処理へ
            let is_command_key = matches!(
                vkey,
                KEY_K
                    | KEY_N
                    | KEY_C
                    | KEY_M
                    | KEY_D
                    | KEY_R
                    | KEY_A
                    | KEY_L
                    | KEY_1
                    | KEY_2
                    | KEY_3
                    | KEY_E
                    | KEY_I
                    | KEY_B
                    | KEY_T
                    | KEY_X
                    | KEY_P
                    | KEY_U
            );
            if is_command_key {
                // 検索モード中なら終了
                if state.is_searching {
                    state.end_search();
                    state.update_ui_state();
                }
                // A-Zブロックを抜けて、後続のコマンド処理へ
            } else {
                // コマンドキー以外の場合はインクリメンタルサーチ処理
                let timed_out = state.check_search_timeout();
                if timed_out {
                    state.update_ui_state();
                }

                // 検索モード中: A-Z (Ctrl無し) で続きを入力
                if state.is_searching {
                    Self::handle_search_input(state, c);
                    return LRESULT(0);
                }
            }
        }
        // ========== インクリメンタルサーチ処理終わり ==========

        // VK_RETURN for AddressBar
        if vkey == VK_RETURN.0 {
            let mut path_to_navigate = None;

            if let Some(ab) = &state.address_bar {
                // Check if focus is on AddressBar or its child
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
                    // Set focus back to ListView for UX
                    if let Some(lv) = &state.panes[active_idx].list_view {
                        let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                    }
                }
                return LRESULT(0);
            }
        } else if vkey == VK_SPACE.0 {
            let active_idx = state.active_pane_index;
            if let Some(lv) = &state.panes[active_idx].list_view {
                if let Some(index) = lv.get_focused_item_index() {
                    lv.toggle_selection(index);

                    // Auto-advance to next item
                    let next_index = index + 1;
                    if next_index < lv.get_item_count() {
                        // Remove focus and selection (highlight) from current
                        lv.remove_selection_and_focus(index);
                        // Set focus and selection to next
                        lv.set_selected_item(next_index);
                        lv.ensure_visible(next_index);
                    }
                }
            }
        } else if vkey == VK_HOME.0 {
            // Toggle select all
            let active_idx = state.active_pane_index;
            if let Some(lv) = &state.panes[active_idx].list_view {
                let count = lv.get_item_count();
                if count > 0 {
                    let any_checked = lv.has_any_checked();
                    lv.select_all(!any_checked);
                }
            }
        } else if vkey == KEY_K {
            state.handle_create_dir(state.active_pane_index);
        } else if vkey == KEY_N {
            state.handle_create_file(state.active_pane_index);
        } else if vkey == KEY_E {
            state.handle_edit_file(state.active_pane_index, window);
        } else if vkey == KEY_I {
            state.handle_show_file_properties(state.active_pane_index, window);
        } else if vkey == KEY_B {
            state.handle_duplicate_file(state.active_pane_index, window);
        } else if vkey == KEY_X {
            state.handle_execute_file(state.active_pane_index, window);
        } else if vkey == KEY_P {
            state.handle_compress(state.active_pane_index, window);
        } else if vkey == KEY_U {
            state.handle_extract(state.active_pane_index, window);
        } else if vkey == KEY_T {
            state.handle_update_timestamp(state.active_pane_index, window);
        } else if vkey == VK_DELETE.0 || vkey == KEY_D {
            state.handle_batch_delete(state.active_pane_index);
        } else if vkey == KEY_C {
            state.handle_batch_copy_move(state.active_pane_index, false, window);
        } else if vkey == KEY_M {
            state.handle_batch_copy_move(state.active_pane_index, true, window);
        } else if vkey == KEY_R {
            // 'R': Rename
            unsafe {
                SendMessageW(
                    window,
                    WM_COMMAND,
                    Some(WPARAM(menu::IDM_EDIT_RENAME)),
                    Some(LPARAM(0)),
                );
            }
        } else if vkey == KEY_L {
            // 'L': Go to Location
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
                // Add to history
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
        } else if vkey == KEY_BACKSLASH {
            // Backslash: Go to Root
            let active_idx = state.active_pane_index;
            let current_path = state.panes[active_idx].navigator.get_current_path();
            // Get root (e.g., "C:\") correctly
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
            } else {
                // For archive, maybe handle differently (go to archive file location?)
                // For now doing nothing or going to C:\
            }
        } else if vkey == KEY_A {
            // 'A': Attributes
            state.handle_show_properties(state.active_pane_index, window);
        } else if vkey == KEY_1 {
            // '1': Single Pane
            state.set_dual_mode(false, window);
            // Force resize/layout update
            let rect = RECT::default();
            unsafe {
                SendMessageW(
                    window,
                    WM_SIZE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (((rect.bottom - rect.top) as isize) << 16)
                            | ((rect.right - rect.left) as isize),
                    )),
                );
                let _ = InvalidateRect(Some(window), None, TRUE.into());
            }

            // Set focus
            if let Some(lv) = &state.panes[0].list_view {
                let _ = unsafe { SetFocus(Some(lv.get_handle())) };
            }
        } else if vkey == KEY_2 {
            // '2': Dual Pane
            state.set_dual_mode(true, window);
            // Force resize/layout update
            let rect = RECT::default();
            unsafe {
                SendMessageW(
                    window,
                    WM_SIZE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (((rect.bottom - rect.top) as isize) << 16)
                            | ((rect.right - rect.left) as isize),
                    )),
                );
                let _ = InvalidateRect(Some(window), None, TRUE.into());
            }
        } else if vkey == KEY_3 {
            // '3': Toggle Tree View
            unsafe {
                SendMessageW(
                    window,
                    WM_COMMAND,
                    Some(WPARAM(menu::IDM_VIEW_TREE)),
                    Some(LPARAM(0)),
                );
            }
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
        }

        LRESULT(0)
    }

    /// 検索を実行し、マッチしたアイテムにカーソルを移動
    fn perform_search_and_jump(state: &mut WindowState, find_next: bool) {
        // 検索開始位置を決定
        let start_from = if find_next {
            state.search_last_match_index
        } else {
            None
        };

        // マッチするアイテムを検索
        if let Some(index) = state.find_matching_item_from(start_from) {
            if let Some(lv) = &state.panes[state.active_pane_index].list_view {
                // 移動元のカーソル選択を解除
                lv.clear_all_selection_and_focus();

                // 新しいアイテムにフォーカスを移動
                lv.set_selected_item(index);
                lv.ensure_visible(index);
            }
            // マッチしたインデックスを記録
            state.search_last_match_index = Some(index);
        }

        // ステータスバーに検索文字列を表示
        if let Some(sb) = &state.status_bar {
            sb.set_text(&format!("Search: {}", state.search_query));
        }
    }

    /// 検索モード中の文字入力を処理
    /// 同じ文字なら次の候補へ、異なる文字なら検索文字列に追加（マッチしなければ新規検索）
    fn handle_search_input(state: &mut WindowState, c: char) {
        let c_lower = c.to_ascii_lowercase();
        let current_query = state.search_query.clone();

        // 検索文字列が1文字で、同じ文字が入力された場合は次の候補へ
        if current_query.len() == 1 && current_query.starts_with(c_lower) {
            // 同じ文字の次の候補を検索
            state.search_last_input = std::time::Instant::now();
            Self::perform_search_and_jump(state, true);
        } else {
            // 異なる文字: まず連結した文字列でマッチするか確認
            let combined_query = format!("{}{}", current_query, c_lower);

            // 一時的に検索文字列を連結した状態にしてマッチを確認
            state.search_query = combined_query.clone();

            if state.find_matching_item_from(None).is_some() {
                // マッチした場合: 連結した文字列で検索
                state.search_last_input = std::time::Instant::now();
                state.search_last_match_index = None; // 先頭から検索
                Self::perform_search_and_jump(state, false);
            } else {
                // マッチしなかった場合: 2回目の文字で新規検索開始
                state.search_query.clear();
                state.search_query.push(c_lower);
                state.search_last_input = std::time::Instant::now();
                state.search_last_match_index = None;
                Self::perform_search_and_jump(state, false);
            }
        }
    }
}
