use super::KeyboardHandler;
use super::constants::*;
use crate::presentation::components::menu;
use crate::presentation::windows::window_state::PaneLifecycleController;
use crate::presentation::windows::window_state::WindowState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, SendMessageW, WM_COMMAND, WM_SIZE};

impl KeyboardHandler {
    pub fn handle_view_mode(state: &mut WindowState, window: HWND, vkey: u16) -> Option<LRESULT> {
        match vkey {
            KEY_1 => {
                PaneLifecycleController::set_dual_mode(state, false, window);
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetClientRect(window, &mut rect);
                    let _ = SendMessageW(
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
                use crate::presentation::windows::window_state::FocusedPane;
                if state.ui.layout_state.last_focused_pane != FocusedPane::TreeView
                    && let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view
                {
                    let _ = unsafe { SetFocus(Some(lv.get_handle())) };
                }
            }
            KEY_2 => {
                PaneLifecycleController::set_dual_mode(state, true, window);
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetClientRect(window, &mut rect);
                    let _ = SendMessageW(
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
            }
            KEY_3 => unsafe {
                let _ = SendMessageW(
                    window,
                    WM_COMMAND,
                    Some(WPARAM(menu::IDM_VIEW_TREE)),
                    Some(LPARAM(0)),
                );
            },
            // アドレスバーへフォーカス。既定はパンくずが可視なので、まず編集モードへ
            // 切り替えて COMBOBOX を出す（#676）。フォーカスと全選択は activate_edit が行う。
            KEY_4 => {
                crate::presentation::windows::window_state::OmnibarController::activate_edit(
                    state, window,
                );
            }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}
