use super::KeyboardHandler;
use super::constants::*;
use crate::presentation::components::specs::{AddressBarOperation, TreeViewOperation};
use crate::presentation::windows::window_state::WindowState;
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, VK_ESCAPE, VK_HOME, VK_RETURN, VK_SPACE, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetParent, IDYES, IsChild, MB_ICONQUESTION, MB_YESNO, MessageBoxW,
};
use windows::core::w;

impl KeyboardHandler {
    pub fn handle_navigation(state: &mut WindowState, window: HWND, vkey: u16) -> Option<LRESULT> {
        if vkey == VK_RETURN.0 {
            let mut path_to_navigate = None;

            if let Some(ab) = &state.ui_components.address_bar {
                let ab_hwnd = ab.get_handle();
                let (focus_hwnd, _focus_parent) = unsafe {
                    let f = GetFocus();
                    (f, GetParent(f).unwrap_or_default())
                };
                let is_ab_child = unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() };

                if ab_hwnd == focus_hwnd || is_ab_child {
                    path_to_navigate = Some(ab.get_path());
                }
            }

            if let Some(path_str) = path_to_navigate {
                let path = PathBuf::from(&path_str);
                let active_idx = state.pane_manager.active_pane_index;
                let virtual_path = crate::domain::virtual_path::VirtualPath::from_physical(path);
                match state.pane_manager.panes[active_idx]
                    .active_tab_mut()
                    .navigator
                    .set_path(virtual_path)
                {
                    Ok(_) => {
                        let normalized_path = state.pane_manager.panes[active_idx]
                            .active_tab()
                            .navigator
                            .get_current_path()
                            .display_path();

                        if let Some(ab) = &state.ui_components.address_bar {
                            ab.add_history(&normalized_path);
                        }
                        state.history_manager.add_history(normalized_path);

                        let _ = state.refresh_active_pane(None);
                        if let Some(lv) =
                            &state.pane_manager.panes[active_idx].active_tab().list_view
                        {
                            lv.set_focus();
                        }
                    }
                    Err(e) => {
                        crate::presentation::dialogs::dialog_helper::DialogHelper::show_error_message(
                            window,
                            &crate::fl!("error-path-not-found-title"),
                            &format!("{}", e),
                        );
                    }
                }
                return Some(LRESULT(0));
            }
        } else if vkey == VK_SPACE.0 {
            let active_idx = state.pane_manager.active_pane_index;
            if let Some(lv) = &state.pane_manager.panes[active_idx].active_tab().list_view
                && let Some(index) = lv.get_focused_item_index()
            {
                lv.toggle_selection(index);

                let next_index = index + 1;
                if next_index < lv.get_item_count() {
                    lv.remove_selection_and_focus(index);
                    lv.set_selected_item(next_index);
                    lv.ensure_visible(next_index);
                }
            }
            return Some(LRESULT(0));
        } else if vkey == VK_HOME.0 {
            let active_idx = state.pane_manager.active_pane_index;
            if let Some(lv) = &state.pane_manager.panes[active_idx].active_tab().list_view {
                let count = lv.get_item_count();
                if count > 0 {
                    let any_checked = lv.has_any_checked();
                    lv.select_all(!any_checked);
                }
            }
            return Some(LRESULT(0));
        } else if vkey == KEY_L {
            let active_idx = state.pane_manager.active_pane_index;
            let current_path_str = state.pane_manager.panes[active_idx]
                .active_tab()
                .navigator
                .get_current_path()
                .to_string_lossy();
            let dialog =
                crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
                    window,
                    state.history_manager.clone(),
                );
            if let Some(target_path) = dialog
                .show(
                    "Go to Location",
                    &current_path_str,
                    state.history_manager.get_history(),
                    state.theme_state.ui_font.unwrap_or_default(),
                )
                .unwrap_or_else(|e| {
                    log::error!("FileOperationDialog::show failed: {}", e);
                    None
                })
            {
                state.history_manager.add_history(target_path.clone());
                if let Some(ab) = &state.ui_components.address_bar {
                    ab.add_history(&target_path);
                }

                let path_buf = PathBuf::from(&target_path);
                let virtual_path = if path_buf.is_relative() {
                    state.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .join(&path_buf.to_string_lossy())
                } else {
                    crate::domain::virtual_path::VirtualPath::from_physical(path_buf)
                };

                match state.pane_manager.panes[active_idx]
                    .active_tab_mut()
                    .navigator
                    .set_path(virtual_path)
                {
                    Ok(_) => {
                        let normalized_path = state.pane_manager.panes[active_idx]
                            .active_tab()
                            .navigator
                            .get_current_path()
                            .display_path();

                        state.history_manager.add_history(normalized_path.clone());
                        if let Some(ab) = &state.ui_components.address_bar {
                            ab.add_history(&normalized_path);
                        }

                        let _ = state.refresh_active_pane(None);
                        if let Some(lv) =
                            &state.pane_manager.panes[active_idx].active_tab().list_view
                        {
                            lv.set_focus();
                        }
                    }
                    Err(e) => {
                        crate::presentation::dialogs::dialog_helper::DialogHelper::show_error_message(
                            window,
                            &crate::fl!("error-path-not-found-title"),
                            &format!("{}", e),
                        );
                    }
                }
            }
            state.restore_active_pane_focus();
            return Some(LRESULT(0));
        } else if vkey == KEY_BACKSLASH {
            let active_idx = state.pane_manager.active_pane_index;
            let current_path = state.pane_manager.panes[active_idx]
                .active_tab()
                .navigator
                .get_current_path();
            if let Some(p) = current_path.as_physical_path()
                && let Some(root_path) = p.ancestors().last()
            {
                let root_buf = root_path.to_path_buf();
                let virtual_root =
                    crate::domain::virtual_path::VirtualPath::from_physical(root_buf);
                match state.pane_manager.panes[active_idx]
                    .active_tab_mut()
                    .navigator
                    .set_path(virtual_root)
                {
                    Ok(_) => {
                        let _ = state.refresh_active_pane(Some(""));
                        if let Some(lv) =
                            &state.pane_manager.panes[active_idx].active_tab().list_view
                        {
                            lv.set_focus();
                        }
                    }
                    Err(e) => {
                        crate::presentation::dialogs::dialog_helper::DialogHelper::show_error_message(
                            window,
                            &crate::fl!("error-path-not-found-title"),
                            &format!("{}", e),
                        );
                    }
                }
            }
            return Some(LRESULT(0));
        } else if vkey == VK_TAB.0 {
            // アドレスバーにフォーカスがあるか確認
            let is_ab_focus = if let Some(ab) = &state.ui_components.address_bar {
                let focus_hwnd = unsafe { GetFocus() };
                let ab_hwnd = ab.get_handle();
                focus_hwnd == ab_hwnd || unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() }
            } else {
                false
            };

            if is_ab_focus {
                // アドレスバーからの Tab は「直前のビューへの復帰」
                if let Some(last_hwnd) = state.last_focused_hwnd {
                    unsafe {
                        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                        let _ = SetFocus(Some(last_hwnd));
                    }
                    return Some(LRESULT(0));
                }
            }

            // フォーカス位置の判定 (通常時のペイン切り替え)
            let focus_hwnd = unsafe { GetFocus() };
            let mut is_tree_focused = state
                .tree_view_state
                .view
                .as_ref()
                .map(|tv| focus_hwnd == tv.get_handle())
                .unwrap_or(false);
            // ... (既存のTab処理ロジックへ続く)

            // リストビューにフォーカスがあるか確認
            let mut current_pane_index = None;
            for (i, pane) in state.pane_manager.panes.iter().enumerate() {
                if let Some(lv) = &pane.active_tab().list_view
                    && focus_hwnd == lv.get_handle()
                {
                    current_pane_index = Some(i);
                    break;
                }
            }

            // 何もフォーカスされていない場合や、他のコントロール（アドレスバー等）の場合は
            // TreeViewが表示されていればTreeViewから、そうでなければPane 0から開始するとみなす
            if !is_tree_focused && current_pane_index.is_none() {
                if state.layout_state.show_tree_view && state.tree_view_state.view.is_some() {
                    is_tree_focused = true;
                } else {
                    current_pane_index = Some(state.pane_manager.panes.len() - 1); // 次へ進むと 0 になるように
                }
            }

            // 次のフォーカス先を決定
            if is_tree_focused {
                // Tree -> Pane 0 (if valid)
                if !state.pane_manager.panes.is_empty() {
                    state.pane_manager.active_pane_index = 0;
                    state.update_ui_state();
                    if let Some(lv) = &state.pane_manager.panes[0].active_tab().list_view {
                        lv.set_focus();
                    }
                }
            } else if let Some(idx) = current_pane_index {
                // Pane N -> Pane N+1 or Tree
                let next_idx = idx + 1;
                if next_idx < state.pane_manager.panes.len() {
                    // Go to next pane
                    state.pane_manager.active_pane_index = next_idx;
                    state.update_ui_state();
                    if let Some(lv) = &state.pane_manager.panes[next_idx].active_tab().list_view {
                        lv.set_focus();
                    }
                } else {
                    // End of panes -> TreeView (if shown) or loop to Pane 0
                    if state.layout_state.show_tree_view && state.tree_view_state.view.is_some() {
                        if let Some(tv) = &state.tree_view_state.view {
                            tv.set_focus();
                            // TreeViewに移動したことをStateに記録しても良いが、
                            // active_pane_index はPaneのコンテキストなので変更しない、または維持する
                        }
                    } else {
                        // Loop to Pane 0
                        state.pane_manager.active_pane_index = 0;
                        state.update_ui_state();
                        if let Some(lv) = &state.pane_manager.panes[0].active_tab().list_view {
                            lv.set_focus();
                        }
                    }
                }
            }

            return Some(LRESULT(0));
        } else if vkey == VK_ESCAPE.0 {
            // アドレスバーにフォーカスがあるか確認
            let is_ab_focus = if let Some(ab) = &state.ui_components.address_bar {
                let focus_hwnd = unsafe { GetFocus() };
                let ab_hwnd = ab.get_handle();
                focus_hwnd == ab_hwnd || unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() }
            } else {
                false
            };

            if is_ab_focus {
                // アドレスバーからの Escape は「入力をキャンセル（パスをリセット）＋終了確認」
                if let Some(ab) = &state.ui_components.address_bar {
                    let active_idx = state.pane_manager.active_pane_index;
                    let current_path = state.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .display_path();
                    ab.set_path(&current_path);
                }

                let text = w!("終了しますか？");
                let title = w!("確認");
                let result =
                    unsafe { MessageBoxW(Some(window), text, title, MB_YESNO | MB_ICONQUESTION) };
                if result == IDYES {
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(window);
                    }
                } else {
                    // 「いいえ」の場合、直前のビューへフォーカスを戻す
                    if let Some(last_hwnd) = state.last_focused_hwnd {
                        unsafe {
                            use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                            let _ = SetFocus(Some(last_hwnd));
                        }
                    }
                }
                return Some(LRESULT(0));
            }

            let text = w!("終了しますか？");
            let title = w!("確認");
            let result =
                unsafe { MessageBoxW(Some(window), text, title, MB_YESNO | MB_ICONQUESTION) };
            if result == IDYES {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(window);
                }
            }
            return Some(LRESULT(0));
        }

        None
    }
}
