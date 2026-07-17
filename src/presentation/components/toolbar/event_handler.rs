//! コマンドバー（#677）のマウス・キーボード処理。
//!
//! クリックは `WM_COMMAND(IDM_*)` を親へ送るだけで、メニュー・コマンドパレットと同じ
//! ディスパッチへ合流する（コマンドバー専用の実行経路は持たない）。

use super::state::CommandBarState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, PtInRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, GetParent, SendMessageW, WM_COMMAND,
};

/// クライアント座標 `pt` にある**有効な**ボタンのインデックス。
fn hit_test(state: &CommandBarState, pt: POINT) -> Option<usize> {
    state
        .layouts
        .iter()
        .position(|l| unsafe { PtInRect(&l.rect, pt).as_bool() })
        .filter(|&i| state.enabled_at(i))
}

fn lparam_to_point(lparam: LPARAM) -> POINT {
    POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    }
}

fn invalidate(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

/// WM_MOUSEMOVE ハンドラ。hover を更新し、変化したときだけ再描画する。
pub(crate) unsafe fn handle_mouse_move(
    state: &mut CommandBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let hovered = hit_test(state, lparam_to_point(lparam));
        if state.hovered != hovered {
            state.hovered = hovered;
            invalidate(window);
        }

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

/// WM_MOUSELEAVE ハンドラ。hover を消す。
pub(crate) unsafe fn handle_mouse_leave(state: &mut CommandBarState, window: HWND) -> LRESULT {
    if state.hovered.is_some() {
        state.hovered = None;
        invalidate(window);
    }
    state.tracking_mouse = false;
    LRESULT(0)
}

/// WM_LBUTTONDOWN ハンドラ。押下ボタンを記録し、キャプチャを取る。
pub(crate) unsafe fn handle_lbutton_down(
    state: &mut CommandBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let pressed = hit_test(state, lparam_to_point(lparam));
        if pressed.is_some() {
            // クリックで帯へフォーカスを移し、以後の ←→ 操作を受けられるようにする。
            let _ = SetFocus(Some(window));
            state.focused = pressed;
        }
        state.pressed = pressed;
        SetCapture(window);
        invalidate(window);
        LRESULT(0)
    }
}

/// WM_LBUTTONUP ハンドラ。押下したボタンの上で離されたときだけコマンドを実行する。
pub(crate) unsafe fn handle_lbutton_up(
    state: &mut CommandBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let released = hit_test(state, lparam_to_point(lparam));
        let pressed = state.pressed.take();
        invalidate(window);

        if let (Some(p), Some(r)) = (pressed, released)
            && p == r
        {
            activate(state, window, p);
        }
        LRESULT(0)
    }
}

/// `index` のボタンのコマンドを実行する。「…」なら親へオーバーフローメニューの表示を依頼する。
pub(crate) unsafe fn activate(state: &CommandBarState, window: HWND, index: usize) {
    if index == state.overflow_index() {
        unsafe { show_overflow(state, window) };
        return;
    }
    let Some(button) = state.button_at(index) else {
        return;
    };
    if !button.enabled {
        return;
    }
    unsafe { post_command(window, button.id) };
}

/// 「…」の直下にオーバーフローメニューを出し、選ばれた項目を `WM_COMMAND` として送る。
///
/// メニューの構築は `WindowState`（i18n とコマンド可否）を握る親側の責務のため、ここでは
/// 「…」の画面座標を添えて親へ依頼する。
unsafe fn show_overflow(state: &CommandBarState, window: HWND) {
    let Some(layout) = state.layouts.get(state.overflow_index()) else {
        return;
    };
    let mut pt = POINT {
        x: layout.rect.left,
        y: layout.rect.bottom,
    };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(window, &mut pt);
        if let Ok(parent) = GetParent(window) {
            crate::presentation::windows::main_window::app_message::send_app_message(
                parent,
                crate::presentation::windows::main_window::app_message::AppMessage::ShowCommandOverflow {
                    x: pt.x,
                    y: pt.y,
                },
            );
        }
    }
}

/// 親へ `WM_COMMAND(id)` を送る。メニュー選択と同じ形（`code` = 0）にする。
unsafe fn post_command(window: HWND, id: usize) {
    unsafe {
        if let Ok(parent) = GetParent(window) {
            SendMessageW(
                parent,
                WM_COMMAND,
                Some(WPARAM(id & 0xFFFF)),
                Some(LPARAM(0)),
            );
        }
    }
}

/// WM_GETDLGCODE ハンドラ。←→ と Space/Enter を自前で処理すると宣言する。
pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// WM_KEYDOWN ハンドラ。←→ でフォーカスを動かし、Space / Enter で実行する。
///
/// 移動先は**有効なボタンだけ**を辿る（無効ボタンにフォーカスが止まると、押しても何も
/// 起きないまま行き止まりになる）。
pub(crate) unsafe fn handle_key_down(
    state: &mut CommandBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let vkey = wparam.0 as u16;
    match vkey {
        v if v == VK_LEFT.0 => {
            move_focus(state, window, -1);
            LRESULT(0)
        }
        v if v == VK_RIGHT.0 => {
            move_focus(state, window, 1);
            LRESULT(0)
        }
        v if v == VK_SPACE.0 || v == VK_RETURN.0 => {
            if let Some(focused) = state.focused {
                unsafe { activate(state, window, focused) };
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// フォーカスを `step` 方向の次の有効ボタンへ移す。端で止まる（巡回しない）。
fn move_focus(state: &mut CommandBarState, window: HWND, step: i32) {
    let count = state.layouts.len();
    if count == 0 {
        return;
    }
    let current = match state.focused {
        Some(i) => i as i32,
        // 未フォーカスなら、進行方向の端の外から歩き始める。
        None => {
            if step > 0 {
                -1
            } else {
                count as i32
            }
        }
    };

    let mut next = current + step;
    while next >= 0 && next < count as i32 {
        if state.enabled_at(next as usize) {
            state.focused = Some(next as usize);
            invalidate(window);
            return;
        }
        next += step;
    }
}

/// WM_SETFOCUS ハンドラ。フォーカスが無いときは先頭の有効ボタンから始める。
pub(crate) unsafe fn handle_set_focus(state: &mut CommandBarState, window: HWND) -> LRESULT {
    if state.focused.is_none() {
        move_focus(state, window, 1);
    }
    invalidate(window);
    LRESULT(0)
}

/// WM_KILLFOCUS ハンドラ。フォーカス枠を消す。
pub(crate) unsafe fn handle_kill_focus(state: &mut CommandBarState, window: HWND) -> LRESULT {
    state.focused = None;
    invalidate(window);
    LRESULT(0)
}
