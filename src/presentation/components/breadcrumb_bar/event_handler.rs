use super::state::BreadcrumbState;
use crate::presentation::windows::main_window::app_message::{AppMessage, send_app_message};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, PtInRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, GetParent};

pub(crate) fn lparam_to_point(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    }
}

/// `pt` が乗っているセグメントの絶対インデックス。空白部なら `None`。
fn hit_test(state: &BreadcrumbState, pt: POINT) -> Option<usize> {
    state
        .layouts
        .iter()
        .find(|l| unsafe { PtInRect(&l.segment_rect, pt).as_bool() })
        .map(|l| l.index)
}

/// WM_MOUSEMOVE ハンドラ。ホバー状態を更新し、変化時のみ再描画する。
pub(crate) unsafe fn handle_mouse_move(
    state: &mut BreadcrumbState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let new_hovered = hit_test(state, lparam_to_point(lparam));

        if state.hovered != new_hovered {
            state.hovered = new_hovered;
            let _ = InvalidateRect(Some(window), None, false);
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

/// WM_MOUSELEAVE ハンドラ。ホバーを消して再描画する。
pub(crate) unsafe fn handle_mouse_leave(state: &mut BreadcrumbState, window: HWND) -> LRESULT {
    unsafe {
        if state.hovered.is_some() {
            state.hovered = None;
            let _ = InvalidateRect(Some(window), None, false);
        }
        state.tracking_mouse = false;
        LRESULT(0)
    }
}

/// WM_LBUTTONDOWN ハンドラ。押下セグメントを記録してキャプチャを取る。
pub(crate) unsafe fn handle_lbutton_down(
    state: &mut BreadcrumbState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        state.pressed = hit_test(state, lparam_to_point(lparam));
        if state.pressed.is_some() {
            let _ = InvalidateRect(Some(window), None, false);
        }
        SetCapture(window);
        LRESULT(0)
    }
}

/// WM_LBUTTONUP ハンドラ。
///
/// 押下と同じセグメント上で離されたらそこへ移動、空白部で押して離されたら編集モードへ。
/// 押下位置と離した位置が食い違う場合は、誤クリック扱いで何もしない。
pub(crate) unsafe fn handle_lbutton_up(
    state: &mut BreadcrumbState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let pt = lparam_to_point(lparam);
        let released_on = hit_test(state, pt);
        let pressed = state.pressed.take();
        let _ = InvalidateRect(Some(window), None, false);

        let Ok(parent) = GetParent(window) else {
            return LRESULT(0);
        };

        match (pressed, released_on) {
            // セグメントのクリック → その階層へ移動
            (Some(p), Some(r)) if p == r => {
                send_app_message(
                    parent,
                    AppMessage::BreadcrumbSegmentClicked { segment_index: p },
                );
            }
            // 空白部のクリック → 編集モードへ（Explorer / Files と同じ）
            (None, None) => {
                send_app_message(parent, AppMessage::BreadcrumbEditRequested);
            }
            _ => {}
        }
        LRESULT(0)
    }
}
