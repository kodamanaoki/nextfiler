use super::state::TabState;
use crate::presentation::windows::main_window::app_message::{AppMessage, send_app_message};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::PtInRect;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GWLP_ID, GetParent, GetWindowLongPtrW,
};

/// WM_MOUSEMOVE ハンドラ。ホバー状態を更新し、必要に応じて再描画する。
pub(crate) unsafe fn handle_mouse_move(
    state: &mut TabState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let pt = lparam_to_point(lparam);

        // ホバー中タブを特定
        let new_tab = state
            .layouts
            .iter()
            .position(|l| PtInRect(&l.tab_rect, pt).as_bool());

        // ×ボタン上にカーソルがあるか確認
        let new_close =
            new_tab.filter(|&i| PtInRect(&state.layouts[i].close_btn_rect, pt).as_bool());

        let changed = state.hovered_tab_index != new_tab || state.hovered_close_index != new_close;

        if changed {
            state.hovered_tab_index = new_tab;
            state.hovered_close_index = new_close;
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
        }

        // WM_MOUSELEAVE を受け取るためにトラッキング登録
        if !state.tracking_mouse {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: window,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            state.tracking_mouse = true;
        }

        DefWindowProcW(window, message, wparam, lparam)
    }
}

/// WM_MOUSELEAVE ハンドラ。ホバー状態をクリアして再描画する。
pub(crate) unsafe fn handle_mouse_leave(state: &mut TabState, window: HWND) -> LRESULT {
    unsafe {
        if state.hovered_tab_index.is_some() || state.hovered_close_index.is_some() {
            state.hovered_tab_index = None;
            state.hovered_close_index = None;
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
        }
        state.tracking_mouse = false;
        LRESULT(0)
    }
}

/// WM_LBUTTONDOWN ハンドラ。押下タブを記録してマウスキャプチャを取得する。
pub(crate) unsafe fn handle_lbutton_down(
    state: &mut TabState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let pt = lparam_to_point(lparam);
        state.pressed_tab_index = state
            .layouts
            .iter()
            .position(|l| PtInRect(&l.tab_rect, pt).as_bool());
        SetCapture(window);
        LRESULT(0)
    }
}

/// WM_LBUTTONUP ハンドラ。タブ選択または閉じる操作を確定する。
pub(crate) unsafe fn handle_lbutton_up(
    state: &mut TabState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let pt = lparam_to_point(lparam);
        let released_on = state
            .layouts
            .iter()
            .position(|l| PtInRect(&l.tab_rect, pt).as_bool());

        if let (Some(pressed), Some(released)) = (state.pressed_tab_index, released_on)
            && pressed == released
        {
            if PtInRect(&state.layouts[pressed].close_btn_rect, pt).as_bool() {
                // ×ボタンクリック → 親に閉じるメッセージを送信
                if let Ok(parent) = GetParent(window) {
                    let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
                    let pane_idx = ctrl_id_to_pane_idx(ctrl_id);
                    send_app_message(
                        parent,
                        AppMessage::CloseTab {
                            pane_index: pane_idx,
                            tab_index: pressed,
                        },
                    );
                }
            } else {
                // タブ選択
                let message = select_tab(state, window, pressed);
                send_to_parent(window, message);
            }
        }
        state.pressed_tab_index = None;
        LRESULT(0)
    }
}

/// WM_MBUTTONUP ハンドラ。中ボタンでタブを閉じる。
pub(crate) unsafe fn handle_mbutton_up(state: &TabState, window: HWND, lparam: LPARAM) -> LRESULT {
    unsafe {
        let pt = lparam_to_point(lparam);
        let tab_idx = state
            .layouts
            .iter()
            .position(|l| PtInRect(&l.tab_rect, pt).as_bool());
        if let Some(idx) = tab_idx
            && let Ok(parent) = GetParent(window)
        {
            let ctrl_id = GetWindowLongPtrW(window, GWLP_ID) as i32;
            let pane_idx = ctrl_id_to_pane_idx(ctrl_id);
            send_app_message(
                parent,
                AppMessage::CloseTab {
                    pane_index: pane_idx,
                    tab_index: idx,
                },
            );
        }
        LRESULT(0)
    }
}

/// `index` のタブを選び、親へ送るべき通知を返す。
///
/// **送出（[`send_to_parent`]）と分けている**のは、通知が親へ同期送信され、親はその中で
/// このバーを読み返す（タブ内容の差し替え）ため。状態の借用を落としてから送れるようにしてある。
/// 支援技術からの切り替え（[`accessible`](super::accessible)）はこの分割を使う。
pub(crate) fn select_tab(state: &mut TabState, window: HWND, index: usize) -> AppMessage {
    state.selected_index = Some(index);
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
    }
    let ctrl_id = unsafe { GetWindowLongPtrW(window, GWLP_ID) } as i32;
    AppMessage::TabSelected {
        pane_index: ctrl_id_to_pane_idx(ctrl_id),
        tab_index: index,
    }
}

/// 親へ通知を送る。親が居なければ何もしない。
pub(crate) fn send_to_parent(window: HWND, message: AppMessage) {
    if let Ok(parent) = unsafe { GetParent(window) } {
        send_app_message(parent, message);
    }
}

pub(crate) fn ctrl_id_to_pane_idx(ctrl_id: i32) -> usize {
    if ctrl_id == crate::presentation::constants::id::TAB_CONTROL_1 {
        0
    } else {
        1
    }
}

pub(crate) fn lparam_to_point(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    }
}
