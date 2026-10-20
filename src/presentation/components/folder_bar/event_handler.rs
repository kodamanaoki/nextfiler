//! 登録フォルダー常設バー（#1431）のマウス・キーボード・ドラッグ処理。
//!
//! 動作はすべて親への**投函**（`post_app_message`）で渡す。移動やポップアップは親の
//! `WindowState` を書き換え、ポップアップはモーダルループを回すので、`wnd_proc` が握っている
//! `&mut FolderBarState` の内側で走らせない（パンくずのフライアウトと同じ理由, #825 / #1714）。
//! 宛先は登録の index と、その index を数えた世代（[`FolderBarState::generation`]）の組で渡す。
//! 投函から処理までの間に一覧が変わっていたら、親は世代の食い違いで捨てる。

use super::state::{FolderBarState, HitZone};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, GetParent, MSG, PM_REMOVE, PeekMessageW,
    WM_CHAR,
};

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

/// `pt` が乗っている項目。縦は矩形でなく帯全体で見る（上下の余白でのクリックを落とさない）。
/// 帯の外（キャプチャ中に外で離した位置）は `None`。
pub(crate) fn hit_test(state: &FolderBarState, pt: POINT) -> Option<HitZone> {
    if pt.y < 0 || pt.y >= state.client_height {
        return None;
    }
    let in_columns = |r: &RECT| pt.x >= r.left && pt.x < r.right;
    if let Some(l) = state.layouts.iter().find(|l| in_columns(&l.rect)) {
        return Some(HitZone::Button(l.index));
    }
    state
        .chevron_rect
        .filter(in_columns)
        .map(|_| HitZone::Chevron)
}

fn parent_of(window: HWND) -> Option<HWND> {
    unsafe { GetParent(window) }.ok()
}

/// 項目を「開く」ときに親へ送るもの。押下と離上が同じ項目だったときだけ作る。
///
/// ボタンは移動（`new_tab` なら新しいタブ）、「»」は入りきらなかった一覧のポップアップ。
pub(crate) fn activate(state: &FolderBarState, window: HWND, zone: HitZone, new_tab: bool) {
    let (Some(parent), Some(generation)) = (parent_of(window), state.generation) else {
        return;
    };
    match zone {
        HitZone::Button(index) => {
            post_app_message(
                parent,
                AppMessage::FolderBarActivated {
                    index,
                    generation,
                    new_tab,
                },
            );
        }
        HitZone::Chevron => {
            let Some(rect) = state.chevron_rect else {
                return;
            };
            // 「»」の左下から開く（帯の直下）。
            let mut anchor = POINT {
                x: rect.left,
                y: rect.bottom,
            };
            unsafe {
                let _ = ClientToScreen(window, &mut anchor);
            }
            post_app_message(
                parent,
                AppMessage::FolderBarOverflowRequested {
                    generation,
                    x: anchor.x,
                    y: anchor.y,
                },
            );
        }
    }
}

/// ボタン `index` のコンテキストメニューを親へ依頼する。`anchor` はスクリーン座標。
fn request_context_menu(state: &FolderBarState, window: HWND, index: usize, anchor: POINT) {
    let (Some(parent), Some(generation)) = (parent_of(window), state.generation) else {
        return;
    };
    post_app_message(
        parent,
        AppMessage::FolderBarContextMenuRequested {
            index,
            generation,
            x: anchor.x,
            y: anchor.y,
        },
    );
}

pub(crate) unsafe fn handle_mouse_move(
    state: &mut FolderBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let hovered = hit_test(state, lparam_to_point(lparam));
        state
            .hover
            .set_target(window, hovered, state.colors.bar.high_contrast);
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

pub(crate) fn handle_mouse_leave(state: &mut FolderBarState, window: HWND) -> LRESULT {
    state
        .hover
        .set_target(window, None, state.colors.bar.high_contrast);
    state.tracking_mouse = false;
    LRESULT(0)
}

pub(crate) unsafe fn handle_lbutton_down(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let zone = hit_test(state, lparam_to_point(lparam));
        // 帯のどこを押してもフォーカスを取る（コマンドバーと同じ。キーボード操作への入口）。
        let _ = SetFocus(Some(window));
        if zone.is_some() {
            state.focused = zone;
        }
        state.pressed = zone;
        SetCapture(window);
        invalidate(window);
        LRESULT(0)
    }
}

pub(crate) unsafe fn handle_lbutton_up(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let released = hit_test(state, lparam_to_point(lparam));
        let pressed = state.pressed.take();
        invalidate(window);
        if let Some(zone) = same_zone(pressed, released) {
            activate(state, window, zone, false);
        }
        LRESULT(0)
    }
}

/// 中ボタンは新しいタブで開く（ブラウザーのブックマークと同じ）。「»」では何もしない。
pub(crate) unsafe fn handle_mbutton_down(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        state.middle_pressed = hit_test(state, lparam_to_point(lparam));
        SetCapture(window);
        invalidate(window);
        LRESULT(0)
    }
}

pub(crate) unsafe fn handle_mbutton_up(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let released = hit_test(state, lparam_to_point(lparam));
        let pressed = state.middle_pressed.take();
        invalidate(window);
        if let Some(zone @ HitZone::Button(_)) = same_zone(pressed, released) {
            activate(state, window, zone, true);
        }
        LRESULT(0)
    }
}

/// 右ボタンの押下は左とは別に記録する（#1714 と同じ理由。混ぜると押していないボタンの動作が走る）。
pub(crate) unsafe fn handle_rbutton_down(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        state.right_pressed = hit_test(state, lparam_to_point(lparam));
        SetCapture(window);
        LRESULT(0)
    }
}

pub(crate) unsafe fn handle_rbutton_up(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let point = lparam_to_point(lparam);
        let released = hit_test(state, point);
        let pressed = state.right_pressed.take();
        if let Some(index) = context_menu_target(pressed, released) {
            let mut anchor = point;
            let _ = ClientToScreen(window, &mut anchor);
            request_context_menu(state, window, index, anchor);
        }
        LRESULT(0)
    }
}

/// 押下と離上が同じ項目なら、その項目（食い違いは誤クリック扱い）。
fn same_zone(pressed: Option<HitZone>, released: Option<HitZone>) -> Option<HitZone> {
    match (pressed, released) {
        (Some(p), Some(r)) if p == r => Some(p),
        _ => None,
    }
}

/// 右クリックがコンテキストメニューを出す対象。ボタンの上で押して離したときだけ（「»」は
/// 対象のフォルダーを持たない）。
fn context_menu_target(pressed: Option<HitZone>, released: Option<HitZone>) -> Option<usize> {
    match same_zone(pressed, released) {
        Some(HitZone::Button(index)) => Some(index),
        _ => None,
    }
}

pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// ←→ でフォーカス移動（端で止まる）、Space / Enter で開く。
///
/// コンテキストメニューのキー（`Shift+F10` / アプリケーションキー）はここで拾わない。`F10` は
/// `WM_SYSKEYDOWN` で届くので `WM_KEYDOWN` の分岐には来ない（PR#2748 レビュー P2）。どちらのキーも
/// `DefWindowProc` がキーボード由来の `WM_CONTEXTMENU` に変えて送ってくるので、そちら
/// （[`handle_context_menu`]）の 1 か所で受ける——ここでも拾うと、アプリケーションキーで 2 回開く。
pub(crate) unsafe fn handle_key_down(
    state: &mut FolderBarState,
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
            if let Some(zone) = state.focused {
                unsafe { discard_pending_char(window) };
                activate(state, window, zone, false);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// `WM_CONTEXTMENU`。**キーボード由来（`Shift+F10` / アプリケーションキー。`lparam` が
/// `(-1, -1)`）のときだけ**、フォーカス中のボタンのメニューをそのボタンの左下から開く。
///
/// マウスの右クリックは `WM_RBUTTONUP` が押下と離上の照合つきで扱い、`DefWindowProc` へ渡さない
/// ので、ここへはマウス由来の `WM_CONTEXTMENU` は来ない（来ても開かない——開くと右クリック
/// 1 回でメニューが 2 回出る）。
pub(crate) fn handle_context_menu(state: &FolderBarState, window: HWND, lparam: LPARAM) -> LRESULT {
    if let Some(index) = keyboard_menu_target(state.focused, lparam)
        && let Some(layout) = state.layout_of(index)
    {
        let mut anchor = POINT {
            x: layout.rect.left,
            y: layout.rect.bottom,
        };
        unsafe {
            let _ = ClientToScreen(window, &mut anchor);
        }
        request_context_menu(state, window, index, anchor);
    }
    LRESULT(0)
}

/// キーボード由来の `WM_CONTEXTMENU` が対象にするボタン（登録の index）。キーボード由来でない・
/// フォーカスがボタンに無い（「»」・未フォーカス）なら `None`。
fn keyboard_menu_target(focused: Option<HitZone>, lparam: LPARAM) -> Option<usize> {
    // `GET_X_LPARAM` / `GET_Y_LPARAM` が両方 -1 ＝キーボード由来（WM_CONTEXTMENU の規約）。
    let from_keyboard = lparam.0 as u32 == u32::MAX;
    match focused {
        Some(HitZone::Button(index)) if from_keyboard => Some(index),
        _ => None,
    }
}

/// Space / Enter による実行の前に、対になる `WM_CHAR` を捨てる（コマンドバーと同じ。開いた
/// ポップアップがニーモニック不一致の警告音を鳴らすのを防ぐ）。
unsafe fn discard_pending_char(window: HWND) {
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, Some(window), WM_CHAR, WM_CHAR, PM_REMOVE);
    }
}

fn move_focus(state: &mut FolderBarState, window: HWND, step: i32) {
    if let Some(next) = next_focus(state, step) {
        state.focused = Some(next);
        invalidate(window);
    }
}

/// `step` 方向の次の項目。端で止まる（巡回しない）。未フォーカスなら進行方向の端から。
pub(crate) fn next_focus(state: &FolderBarState, step: i32) -> Option<HitZone> {
    let order = state.focus_order();
    if order.is_empty() {
        return None;
    }
    let current = state
        .focused
        .and_then(|z| order.iter().position(|&o| o == z));
    let next = match current {
        Some(i) => i as i32 + step,
        None if step > 0 => 0,
        None => order.len() as i32 - 1,
    };
    (0..order.len() as i32)
        .contains(&next)
        .then(|| order[next as usize])
}

pub(crate) fn handle_set_focus(state: &mut FolderBarState, window: HWND) -> LRESULT {
    if state.focused.is_none() {
        move_focus(state, window, 1);
    }
    invalidate(window);
    LRESULT(0)
}

pub(crate) fn handle_kill_focus(state: &mut FolderBarState, window: HWND) -> LRESULT {
    // フォーカス枠を消す（コマンドバーと同じ。戻ってきたら先頭から始める）。
    state.focused = None;
    invalidate(window);
    LRESULT(0)
}

/// ファイルのドラッグが `lparam` の点にある（`NFFB_DRAG_OVER`）。指しているボタンを強調し、
/// 「登録の index + 1」を返す（0 = どこも指していない）。「»」はドロップ先にならない。
pub(crate) fn handle_drag_over(
    state: &mut FolderBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    let target = match hit_test(state, lparam_to_point(lparam)) {
        Some(HitZone::Button(index)) => Some(index),
        _ => None,
    };
    if state.drag_hover != target {
        state.drag_hover = target;
        invalidate(window);
    }
    LRESULT(target.map_or(0, |i| i as isize + 1))
}

pub(crate) fn handle_drag_leave(state: &mut FolderBarState, window: HWND) -> LRESULT {
    if state.drag_hover.take().is_some() {
        invalidate(window);
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_needs_press_and_release_on_the_same_item() {
        let b = |i| Some(HitZone::Button(i));
        assert_eq!(same_zone(b(1), b(1)), b(1));
        assert_eq!(same_zone(b(0), b(1)), None);
        assert_eq!(same_zone(None, b(1)), None);
        assert_eq!(same_zone(b(1), None), None);
    }

    /// キーボード由来（`lparam` が -1）の `WM_CONTEXTMENU` だけが、フォーカス中のボタンを対象にする
    /// （PR#2748 レビュー P2: `Shift+F10` は `WM_SYSKEYDOWN` で届くので `WM_KEYDOWN` では拾えない）。
    /// マウス由来・「»」・未フォーカスでは開かない。
    #[test]
    fn keyboard_context_menu_targets_the_focused_button() {
        let keyboard = LPARAM(-1);
        let mouse = LPARAM(((40isize) << 16) | 120);
        assert_eq!(
            keyboard_menu_target(Some(HitZone::Button(3)), keyboard),
            Some(3)
        );
        assert_eq!(
            keyboard_menu_target(Some(HitZone::Button(3)), mouse),
            None,
            "マウス由来は WM_RBUTTONUP 側が扱う（2 回開かない）"
        );
        assert_eq!(keyboard_menu_target(Some(HitZone::Chevron), keyboard), None);
        assert_eq!(keyboard_menu_target(None, keyboard), None);
    }

    #[test]
    fn the_context_menu_targets_only_buttons() {
        assert_eq!(
            context_menu_target(Some(HitZone::Button(2)), Some(HitZone::Button(2))),
            Some(2)
        );
        assert_eq!(
            context_menu_target(Some(HitZone::Chevron), Some(HitZone::Chevron)),
            None
        );
    }
}
