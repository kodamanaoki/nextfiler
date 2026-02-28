use crate::presentation::windows::window_state::{LayoutController, PaneController, WindowState};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT};
use windows::Win32::UI::Controls::{NM_CLICK, NMHDR, TCN_SELCHANGE};

/// # Safety
///
/// This function is unsafe because it handles Win32 notifications and raw pointer operations.
pub unsafe fn handle(
    state: &mut WindowState,
    window: HWND,
    _lparam: LPARAM,
    nmhdr: *const NMHDR,
    code: u32,
) -> Option<LRESULT> {
    if code == TCN_SELCHANGE {
        let hwnd_from = unsafe { (*nmhdr).hwndFrom };

        // Identify which pane's tab control sent the notification
        let mut pane_idx = None;
        for (i, pane) in state.ui.pane_manager.panes.iter().enumerate() {
            if let Some(tc) = &pane.tab_control
                && tc.get_handle() == hwnd_from
            {
                pane_idx = Some(i);
                break;
            }
        }

        if let Some(idx) = pane_idx {
            let mut switched = false;
            // Handle pane updates in a separate scope to end the mutable borrow of state
            {
                let pane = &mut state.ui.pane_manager.panes[idx];
                let active_tab_index = pane.active_tab_index;

                if let Some(tc) = &pane.tab_control
                    && let Some(new_tab_index) = tc.get_current_sel()
                    && new_tab_index < pane.tabs.len()
                    && new_tab_index != active_tab_index
                {
                    // Hide current list view
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(false);
                    }

                    // Switch tab
                    pane.active_tab_index = new_tab_index;
                    switched = true;

                    // Show new list view
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(true);
                    }
                }
            }

            if switched {
                state.ui.pane_manager.active_pane_index = idx;

                // Refresh pane to populate items in the new ListView
                if let Err(e) = PaneController::refresh_pane(state, idx, None) {
                    log::error!("Failed to refresh pane {}: {}", idx, e);
                }

                // Restore focus to the list view in the active tab
                LayoutController::restore_active_pane_focus(state);

                // Trigger layout and font apply
                unsafe {
                    let mut rect = windows::Win32::Foundation::RECT::default();
                    let _ =
                        windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
                    super::main_window_layout::MainWindowLayout::layout(
                        window,
                        state,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                    );
                }

                return Some(LRESULT(0));
            }
        }
    } else if code == NM_CLICK {
        let hwnd_from = unsafe { (*nmhdr).hwndFrom };

        // どのペインのタブコントロールが通知を送ったか特定
        let mut pane_idx = None;
        for (i, pane) in state.ui.pane_manager.panes.iter().enumerate() {
            if let Some(tc) = &pane.tab_control {
                let tc_handle = tc.get_handle();
                if tc_handle == hwnd_from {
                    pane_idx = Some(i);
                    break;
                }
            }
        }

        if let Some(idx) = pane_idx
            && state.ui.pane_manager.active_pane_index != idx
        {
            // アクティブペインを更新
            state.ui.pane_manager.active_pane_index = idx;
            PaneController::update_ui_state(state);
            LayoutController::restore_active_pane_focus(state);
            return Some(LRESULT(0));
        }
    }
    None
}
