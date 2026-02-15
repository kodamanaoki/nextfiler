use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT};
use windows::Win32::UI::Controls::{NM_CLICK, NMHDR, TCN_SELCHANGE};
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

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
        for (i, pane) in state.pane_manager.panes.iter().enumerate() {
            if let Some(tc) = &pane.tab_control
                && tc.get_handle() == hwnd_from
            {
                pane_idx = Some(i);
                break;
            }
        }

        if let Some(idx) = pane_idx {
            // Get current selection from TabControl
            let sel = unsafe {
                SendMessageW(
                    hwnd_from,
                    windows::Win32::UI::Controls::TCM_GETCURSEL,
                    None,
                    None,
                )
            };
            if sel.0 >= 0 {
                let new_tab_index = sel.0 as usize;
                let pane = &mut state.pane_manager.panes[idx];

                if new_tab_index < pane.tabs.len() && new_tab_index != pane.active_tab_index {
                    // Hide current list view
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(false);
                    }

                    // Switch tab
                    pane.active_tab_index = new_tab_index;
                    state.pane_manager.active_pane_index = idx;

                    // Show new list view
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(true);
                    }

                    // Refresh UI
                    state.update_ui_state();

                    // Restore focus to the list view in the active tab
                    state.restore_active_pane_focus();

                    // Trigger layout and font apply
                    unsafe {
                        let mut rect = windows::Win32::Foundation::RECT::default();
                        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(
                            window, &mut rect,
                        );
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
        }
    } else if code == NM_CLICK {
        let hwnd_from = unsafe { (*nmhdr).hwndFrom };

        // どのペインのタブコントロールが通知を送ったか特定
        let mut pane_idx = None;
        for (i, pane) in state.pane_manager.panes.iter().enumerate() {
            if let Some(tc) = &pane.tab_control {
                let tc_handle = tc.get_handle();
                if tc_handle == hwnd_from {
                    pane_idx = Some(i);
                    break;
                } else {
                    log::debug!(
                        "[TabNotify] Handle mismatch for pane {}: notify={:?}, current={:?}",
                        i,
                        hwnd_from,
                        tc_handle
                    );
                }
            }
        }

        if let Some(idx) = pane_idx
            && state.pane_manager.active_pane_index != idx
        {
            // アクティブペインを更新
            log::info!("[TabNotify] Switching active pane to {}", idx);
            state.pane_manager.active_pane_index = idx;
            state.update_ui_state();
            state.restore_active_pane_focus();
            return Some(LRESULT(0));
        }
    }
    None
}
