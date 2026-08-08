//! ホームビュー（#681）の入力処理とスクロール。
//!
//! カードは**シングルクリックで開く**（Issue #681 の受け入れ条件「ワンクリックで開ける」）。
//! 一覧のダブルクリック起動とは意図的に違う——ホームのカードはファイル項目ではなく
//! 「行き先ボタン」で、選択して何かする対象ではないため。
//!
//! 押下と解放が**同じカードの上**で起きたときだけ活性化する（押し間違えてカードの外へ
//! ずらせば取り消せる、という普通のボタンの作法）。

use super::state::HomeViewState;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_END, VK_HOME, VK_LEFT,
    VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DLGC_WANTARROWS, DLGC_WANTCHARS, GetClientRect, SB_BOTTOM, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN,
    SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK, SB_TOP, SB_VERT, SCROLLINFO, SIF_PAGE, SIF_POS,
    SIF_RANGE,
};

/// ホイール 1 ノッチあたりのスクロール量（96 DPI 基準の論理 px）。カード 1 枚ぶんは動かさない
/// （行き過ぎる）。`WHEEL_DELTA` 単位で按分する。
const WHEEL_STEP: i32 = 60;
/// 矢印キー・スクロールバーの 1 段あたりの移動量（論理 px）。
const LINE_STEP: i32 = 40;

/// 再描画を要求する。
pub(crate) fn invalidate(window: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

/// 縦スクロールバーの範囲・ページ・位置を今の状態へ合わせる。
///
/// 中身が収まりきるときは範囲を 0 にしてつまみを消す。`SetScrollInfo` を毎回呼ぶのは、
/// リサイズ・モデル差し替えのどちらでも総高とページ高が同時に変わるため。
pub(crate) fn update_scrollbar(window: HWND, state: &HomeViewState) {
    let content_height = state.layout.borrow().content_height;
    let page = state.client_height.get().max(0);
    let info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: (content_height - 1).max(0),
        nPage: page as u32,
        nPos: state.scroll_offset.get(),
        ..Default::default()
    };
    unsafe {
        SetScrollInfo(window, SB_VERT, &info, true);
    }
}

/// スクロール量を設定し、動いたら再描画とスクロールバー同期を行う。
fn scroll_to(window: HWND, state: &HomeViewState, offset: i32) {
    if state.set_scroll(offset) {
        update_scrollbar(window, state);
        invalidate(window);
    }
}

/// 論理 px を実 px へ。
fn scaled(state: &HomeViewState, value: i32) -> i32 {
    value * state.dpi.get() as i32 / 96
}

/// マウス座標（クライアント）を lparam から取り出す。
fn point_of(lparam: LPARAM) -> POINT {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    POINT { x, y }
}

/// hover を更新する。変化したら再描画。
pub(crate) fn handle_mouse_move(state: &HomeViewState, window: HWND, lparam: LPARAM) -> LRESULT {
    if !state.tracking_mouse.get() {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: window,
            dwHoverTime: 0,
        };
        if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
            state.tracking_mouse.set(true);
        }
    }
    let pt = point_of(lparam);
    let hit = state
        .layout
        .borrow()
        .hit_test(pt.x, pt.y, state.scroll_offset.get());
    state.set_hover(window, hit);
    LRESULT(0)
}

/// カーソルが出たら hover を落とす。
pub(crate) fn handle_mouse_leave(state: &HomeViewState, window: HWND) -> LRESULT {
    state.tracking_mouse.set(false);
    state.set_hover(window, None);
    LRESULT(0)
}

/// hover のフェード（#682）のコマ送り（`WM_TIMER`）。
pub(crate) fn on_hover_fade_tick(state: &HomeViewState, window: HWND) -> LRESULT {
    state.tick_hover(window);
    LRESULT(0)
}

/// 押下。フォーカスを取り、押したカードをフォーカス位置にする（活性化は解放で）。
pub(crate) fn handle_lbutton_down(state: &HomeViewState, window: HWND, lparam: LPARAM) -> LRESULT {
    unsafe {
        let _ = SetFocus(Some(window));
    }
    let pt = point_of(lparam);
    let hit = state
        .layout
        .borrow()
        .hit_test(pt.x, pt.y, state.scroll_offset.get());
    if hit.is_some() && state.focused_card.get() != hit {
        state.focused_card.set(hit);
    }
    invalidate(window);
    LRESULT(0)
}

/// 解放。押下と同じカードの上なら活性化する（`Some(card_index)` を返す）。
pub(crate) fn handle_lbutton_up(state: &HomeViewState, lparam: LPARAM) -> Option<usize> {
    let pt = point_of(lparam);
    let hit = state
        .layout
        .borrow()
        .hit_test(pt.x, pt.y, state.scroll_offset.get())?;
    (state.focused_card.get() == Some(hit)).then_some(hit)
}

/// ホイール。`WHEEL_DELTA` 単位で按分してスクロールする。
pub(crate) fn handle_mouse_wheel(state: &HomeViewState, window: HWND, wparam: WPARAM) -> LRESULT {
    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
    let step = scaled(state, WHEEL_STEP) * delta / 120;
    scroll_to(window, state, state.scroll_offset.get() - step);
    LRESULT(0)
}

/// スクロールバー。
pub(crate) fn handle_vscroll(state: &HomeViewState, window: HWND, wparam: WPARAM) -> LRESULT {
    let code = (wparam.0 & 0xFFFF) as i32;
    let pos = ((wparam.0 >> 16) & 0xFFFF) as i32;
    let current = state.scroll_offset.get();
    let page = state.client_height.get().max(1);
    let line = scaled(state, LINE_STEP);
    let next = match code {
        c if c == SB_LINEUP.0 => current - line,
        c if c == SB_LINEDOWN.0 => current + line,
        c if c == SB_PAGEUP.0 => current - page,
        c if c == SB_PAGEDOWN.0 => current + page,
        c if c == SB_TOP.0 => 0,
        c if c == SB_BOTTOM.0 => state.max_scroll(),
        c if c == SB_THUMBPOSITION.0 || c == SB_THUMBTRACK.0 => pos,
        _ => current,
    };
    scroll_to(window, state, next);
    LRESULT(0)
}

/// キー入力の結果、親へ活性化を通知すべきカード。
pub(crate) enum KeyOutcome {
    /// このビューが処理した（再描画済み）。
    Handled,
    /// カードを活性化する。
    Activate(usize),
    /// 処理しない（`DefWindowProcW` へ）。
    Ignored,
}

/// 矢印・Enter・Space・Home/End・PageUp/Down を処理する。
///
/// フォーカスカードが未設定の状態で矢印を押したら先頭を選ぶ（キーボードだけで
/// 触り始められるようにする, #802）。
pub(crate) fn handle_key_down(state: &HomeViewState, window: HWND, wparam: WPARAM) -> KeyOutcome {
    let count = state.card_count();
    if count == 0 {
        return KeyOutcome::Ignored;
    }
    let key = windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(wparam.0 as u16);
    let current = state.focused_card.get();

    let next = match key {
        VK_RETURN | VK_SPACE => {
            return match current {
                Some(index) => KeyOutcome::Activate(index),
                None => KeyOutcome::Ignored,
            };
        }
        VK_LEFT => Some(current.map_or(0, |i| i.saturating_sub(1))),
        VK_RIGHT => Some(current.map_or(0, |i| (i + 1).min(count - 1))),
        VK_UP => Some(
            current
                .and_then(|i| state.layout.borrow().vertical_neighbor(i, false))
                .or(current)
                .unwrap_or(0),
        ),
        VK_DOWN => Some(
            current
                .and_then(|i| state.layout.borrow().vertical_neighbor(i, true))
                .or(current)
                .unwrap_or(0),
        ),
        VK_HOME => Some(0),
        VK_END => Some(count - 1),
        VK_PRIOR => {
            scroll_to(
                window,
                state,
                state.scroll_offset.get() - state.client_height.get().max(1),
            );
            return KeyOutcome::Handled;
        }
        VK_NEXT => {
            scroll_to(
                window,
                state,
                state.scroll_offset.get() + state.client_height.get().max(1),
            );
            return KeyOutcome::Handled;
        }
        _ => None,
    };

    let Some(next) = next else {
        return KeyOutcome::Ignored;
    };
    state.focused_card.set(Some(next));
    ensure_visible(window, state, next);
    invalidate(window);
    KeyOutcome::Handled
}

/// フォーカスカードが見えるところまでスクロールする。
pub(crate) fn ensure_visible(window: HWND, state: &HomeViewState, card_index: usize) {
    let offset = state.layout.borrow().reveal_offset(
        card_index,
        state.scroll_offset.get(),
        state.client_height.get(),
        state.max_scroll(),
    );
    scroll_to(window, state, offset);
}

/// 矢印キーと Space を自分で処理するため、ダイアログマネージャーへ「全部渡してくれ」と答える。
pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// クライアント寸法の変化を取り込み、配置とスクロールバーを作り直す。
pub(crate) fn handle_size(state: &HomeViewState, window: HWND) -> LRESULT {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(window, &mut client);
    }
    let (width, height) = (client.right, client.bottom);
    if width == state.client_width.get() && height == state.client_height.get() {
        return LRESULT(0);
    }
    state.client_width.set(width);
    state.client_height.set(height);
    // 幅が変われば折り返しが変わる。高さだけの変化でもスクロール範囲は変わる。
    state.relayout();
    update_scrollbar(window, state);
    invalidate(window);
    LRESULT(0)
}
