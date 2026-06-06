use crate::presentation::components::specs::ListViewOperation;
use crate::presentation::constants::id;
use crate::presentation::itemviews::item_list_view::ItemListView;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::{LayoutController, PaneController, WindowState};
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_F4, VK_INSERT, VK_NEXT, VK_PRIOR};

/// # Safety
///
/// This function is unsafe because it performs Win32 window operations for tab management.
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    vkey: u16,
    ctrl_pressed: bool,
) -> Option<LRESULT> {
    if !ctrl_pressed {
        return None;
    }

    if vkey == VK_INSERT.0 {
        // New Tab (Ctrl+Insert)
        let new_tab_index;
        let listview_id;
        let pane_idx = state.ui.pane_manager.active_pane_index;

        {
            let pane = &mut state.ui.pane_manager.panes[pane_idx];
            let current_path = pane.get_current_path().clone();
            new_tab_index = pane.add_tab(current_path);

            // Hide current list view
            if let Some(lv) = &pane.active_tab().list_view {
                lv.set_visible(false);
            }

            pane.active_tab_index = new_tab_index;
            listview_id = if pane_idx == 0 {
                id::LIST_VIEW
            } else {
                id::LIST_VIEW_2
            };
        }

        // Create new ListView for the new tab
        if let Ok(lv) = ItemListView::new(window, listview_id, &state.ui.theme_state.theme) {
            let boxed_lv: Box<dyn ListViewOperation> = Box::new(lv);
            let pane = &mut state.ui.pane_manager.panes[pane_idx];
            pane.active_tab_mut().list_view = Some(boxed_lv);
            if let Some(lv_ref) = &pane.active_tab().list_view {
                lv_ref.set_visible(true);
                // Set focus to the new list view
                unsafe {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(
                        lv_ref.get_handle(),
                    ));
                }
            }
        }

        let _ = PaneController::refresh_pane(state, pane_idx, None);
        // 新規タブでアクティブタブが変わるため、監視を新タブのフォルダーへ即時張り替える (#536)。
        PaneController::reattach_watcher(state, window, pane_idx);
        // 新規タブでアクティブ URL が変わるため、全 Panel へ通知する。
        PanelHost::url_changed(state, window);
        trigger_layout(window, state);
        return Some(LRESULT(0));
    }

    if vkey == VK_F4.0 {
        // Close Tab (Ctrl+F4)
        let pane_idx = state.ui.pane_manager.active_pane_index;
        let mut old_lv_handle = None;
        let success;
        // 削除対象タブの view_id を先に拾っておき、`remove_tab` 後に
        // RolesUpdater をクリーンアップする (#477 PR レビュー指摘 4)。
        let removed_view_id;

        {
            let pane = &mut state.ui.pane_manager.panes[pane_idx];
            let close_idx = pane.active_tab_index;

            if let Some(lv) = &pane.tabs[close_idx].list_view {
                old_lv_handle = Some(lv.get_handle());
            }
            removed_view_id = pane.tabs.get(close_idx).map(|t| t.view_id);

            success = pane.remove_tab(close_idx);
        }

        if success {
            if let Some(view_id) = removed_view_id {
                PaneController::cleanup_roles_for_view(state, view_id);
            }
            if let Some(hwnd) = old_lv_handle {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
                }
            }

            let pane = &mut state.ui.pane_manager.panes[pane_idx];
            if let Some(lv) = &pane.active_tab().list_view {
                lv.set_visible(true);
            }
            let _ = PaneController::refresh_pane(state, pane_idx, None);
            // タブクローズでアクティブタブが変わるため、監視を新タブのフォルダーへ即時張り替える (#536)。
            PaneController::reattach_watcher(state, window, pane_idx);
            // タブクローズでアクティブタブの URL が変わるため、全 Panel へ通知する。
            PanelHost::url_changed(state, window);
            // Restore focus to the list view in the newly active tab
            LayoutController::restore_active_pane_focus(state);
            trigger_layout(window, state);
        }
        return Some(LRESULT(0));
    }

    if vkey == VK_PRIOR.0 || vkey == VK_NEXT.0 {
        // Tab switching (Ctrl+PageUp / Ctrl+PageDown)
        let pane_idx = state.ui.pane_manager.active_pane_index;

        let pane = &mut state.ui.pane_manager.panes[pane_idx];
        let tab_count = pane.tabs.len();
        if tab_count > 1 {
            // Hide current
            if let Some(lv) = &pane.active_tab().list_view {
                lv.set_visible(false);
            }

            if vkey == VK_PRIOR.0 {
                // Previous (Ctrl+PageUp)
                pane.active_tab_index = (pane.active_tab_index + tab_count - 1) % tab_count;
            } else {
                // Next (Ctrl+PageDown)
                pane.active_tab_index = (pane.active_tab_index + 1) % tab_count;
            }

            if let Some(tc) = pane.tab_control.as_mut() {
                tc.set_current_sel(pane.active_tab_index);
            }

            if let Some(lv) = &pane.active_tab().list_view {
                lv.set_visible(true);
                // Restore focus to the new active list view
                unsafe {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(
                        lv.get_handle(),
                    ));
                }
            }

            let _ = PaneController::refresh_pane(state, pane_idx, None);
            // タブ切替でアクティブタブが変わるため、監視を新タブのフォルダーへ即時張り替える (#536)。
            PaneController::reattach_watcher(state, window, pane_idx);
            // タブ切替でアクティブタブの URL が変わるため、全 Panel へ通知する。
            PanelHost::url_changed(state, window);
            trigger_layout(window, state);
        }
        return Some(LRESULT(0));
    }

    None
}

fn trigger_layout(window: HWND, state: &mut WindowState) {
    unsafe {
        let mut rect = windows::Win32::Foundation::RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
        crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
            window,
            state,
            rect.right - rect.left,
            rect.bottom - rect.top,
        );
    }
}
