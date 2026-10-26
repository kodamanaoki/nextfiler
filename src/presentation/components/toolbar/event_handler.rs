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
    DLGC_WANTARROWS, DLGC_WANTCHARS, DefWindowProcW, GetParent, MSG, PM_REMOVE, PeekMessageW,
    SendMessageW, WM_CHAR, WM_COMMAND,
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

/// WM_MOUSEMOVE ハンドラー。hover を更新し、変化したときだけ再描画する。
pub(crate) unsafe fn handle_mouse_move(
    state: &mut CommandBarState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let hovered = hit_test(state, lparam_to_point(lparam));
        // フェード（#682）が再描画とタイマーまで面倒を見る。
        state
            .hover
            .set_target(window, hovered, state.colors.high_contrast);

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

/// WM_MOUSELEAVE ハンドラー。hover を消す。
pub(crate) unsafe fn handle_mouse_leave(state: &mut CommandBarState, window: HWND) -> LRESULT {
    state
        .hover
        .set_target(window, None, state.colors.high_contrast);
    state.tracking_mouse = false;
    LRESULT(0)
}

/// フェード（#682）のコマ送り（`WM_TIMER`）。
pub(crate) fn handle_hover_fade_tick(state: &mut CommandBarState, window: HWND) -> LRESULT {
    state.hover.tick(window);
    LRESULT(0)
}

/// WM_LBUTTONDOWN ハンドラー。押下ボタンを記録し、キャプチャを取る。
pub(crate) unsafe fn handle_lbutton_down(
    state: &mut CommandBarState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let pressed = hit_test(state, lparam_to_point(lparam));
        // 帯のどこを押してもフォーカスを取る。ボタン上でしかフォーカスしないと、キーボード
        // 操作（←→ / Space）へ入る唯一の手段が「まずコマンドを 1 個実行すること」になる
        // （このバーはまだ Tab 巡回に入っていない）。
        let _ = SetFocus(Some(window));
        if pressed.is_some() {
            state.focused = pressed;
        }
        state.pressed = pressed;
        SetCapture(window);
        invalidate(window);
        LRESULT(0)
    }
}

/// WM_LBUTTONUP ハンドラー。押下したボタンの上で離されたときだけコマンドを実行する。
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

/// ボタンを押したときに起きること。
///
/// 「何をするか」の決定（[`activation_for`]）と実行（[`perform`]）を分けているのは、実行が
/// どちらも**親へ同期送信**し、親はその中でこのバーを読み返す（可否の再計算・メニュー構築）
/// ためで、状態の借用を落としてから送れるようにしてある。支援技術からの実行
/// （[`accessible`](super::accessible)）はこの分割を使う。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum Activation {
    /// 親へ `WM_COMMAND(id)` を送る。
    Command(usize),
    /// 親へオーバーフローメニューの表示を依頼する（値は画面座標）。
    Overflow { x: i32, y: i32 },
}

/// `index`（`layouts` の添字）のボタンを押したときの動作。押せないボタンでは `None`。
pub(crate) unsafe fn activation_for(
    state: &CommandBarState,
    window: HWND,
    index: usize,
) -> Option<Activation> {
    if index == state.overflow_index() {
        // 「…」の直下にメニューを出す。メニューの構築は `WindowState`（i18n とコマンド可否）を
        // 握る親側の責務のため、ここでは画面座標を添えて親へ依頼する。
        let layout = state.layouts.get(state.overflow_index())?;
        let mut pt = POINT {
            x: layout.rect.left,
            y: layout.rect.bottom,
        };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(window, &mut pt);
        }
        return Some(Activation::Overflow { x: pt.x, y: pt.y });
    }
    let button = state.button_at(index)?;
    button.enabled.then_some(Activation::Command(button.id))
}

/// [`activation_for`] が決めた動作を実行する。状態を借用していない場所から呼ぶ。
pub(crate) unsafe fn perform(window: HWND, activation: Activation) {
    unsafe {
        let Ok(parent) = GetParent(window) else {
            return;
        };
        match activation {
            // メニュー選択と同じ形（`code` = 0）にする。
            Activation::Command(id) => {
                SendMessageW(
                    parent,
                    WM_COMMAND,
                    Some(WPARAM(id & 0xFFFF)),
                    Some(LPARAM(0)),
                );
            }
            Activation::Overflow { x, y } => {
                crate::presentation::windows::main_window::app_message::send_app_message(
                    parent,
                    crate::presentation::windows::main_window::app_message::AppMessage::ShowCommandOverflow {
                        x,
                        y,
                    },
                );
            }
        }
    }
}

/// `index` のボタンのコマンドを実行する。「…」なら親へオーバーフローメニューの表示を依頼する。
pub(crate) unsafe fn activate(state: &CommandBarState, window: HWND, index: usize) {
    if let Some(activation) = unsafe { activation_for(state, window, index) } {
        unsafe { perform(window, activation) };
    }
}

/// WM_GETDLGCODE ハンドラー。←→ と Space/Enter を自前で処理すると宣言する。
pub(crate) fn handle_getdlgcode() -> LRESULT {
    LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize)
}

/// WM_KEYDOWN ハンドラー。←→ でフォーカスを動かし、Space / Enter で実行する。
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
                unsafe {
                    discard_pending_char(window);
                    activate(state, window, focused);
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// Space / Enter による実行の前に、キューへ積まれた `WM_CHAR` を捨てる。
///
/// メッセージループの `TranslateMessage` は `WM_KEYDOWN(VK_SPACE / VK_RETURN)` から
/// `WM_CHAR` を生成してキューへ積む。こちらはその `WM_KEYDOWN` の処理中に、メニュー
/// （`TrackPopupMenu`）やダイアログという**入れ子のモーダルループ**へ入るため、残った
/// `WM_CHAR` はそちらへ流れ込む。実行はキー押下で確定しているので、対になる文字は
/// 用済みとして捨ててよい。
///
/// 実機で確認した症状（どちらもこの 1 行で消える）:
/// - 「…」を Space / Enter で開くと、メニューが `WM_CHAR` をニーモニック不一致とみなして
///   警告音を鳴らす（ポップアップ自体は出る）
/// - コピー等を Space で実行すると、開いたダイアログの入力欄へ空白が入る
unsafe fn discard_pending_char(window: HWND) {
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, Some(window), WM_CHAR, WM_CHAR, PM_REMOVE);
    }
}

/// フォーカスを `step` 方向の次の有効ボタンへ移し、変わったら再描画する。
fn move_focus(state: &mut CommandBarState, window: HWND, step: i32) {
    if let Some(next) = next_focus(state, step) {
        state.focused = Some(next);
        invalidate(window);
    }
}

/// `step` 方向にある次の有効ボタン。端で止まる（巡回しない）。移動先が無ければ `None`。
///
/// **有効なボタンだけ**を辿る（無効ボタンにフォーカスが止まると、押しても何も起きない
/// 行き止まりになる）。未フォーカスなら進行方向の端の外から歩き始める。
fn next_focus(state: &CommandBarState, step: i32) -> Option<usize> {
    let count = state.layouts.len() as i32;
    if count == 0 {
        return None;
    }
    let current = match state.focused {
        Some(i) => i as i32,
        None => {
            if step > 0 {
                -1
            } else {
                count
            }
        }
    };

    let mut next = current + step;
    while next >= 0 && next < count {
        if state.enabled_at(next as usize) {
            return Some(next as usize);
        }
        next += step;
    }
    None
}

/// WM_SETFOCUS ハンドラー。フォーカスが無いときは先頭の有効ボタンから始める。
pub(crate) unsafe fn handle_set_focus(state: &mut CommandBarState, window: HWND) -> LRESULT {
    if state.focused.is_none() {
        move_focus(state, window, 1);
    }
    invalidate(window);
    LRESULT(0)
}

/// WM_KILLFOCUS ハンドラー。フォーカス枠を消す。
pub(crate) unsafe fn handle_kill_focus(state: &mut CommandBarState, window: HWND) -> LRESULT {
    state.focused = None;
    invalidate(window);
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::toolbar::HOVER_FADE_TIMER_ID;
    use crate::presentation::components::toolbar::state::{ButtonItem, ButtonLayout};
    use crate::presentation::motion::WindowHoverFade;
    use crate::presentation::theme::CommandBarColors;
    use windows::Win32::Foundation::RECT;

    /// `enabled` の並びどおりの主ボタン + 常に有効な「…」を持つ状態を組み立てる。
    /// 配置は 1 個 10px 幅で隙間なく並べる（`next_focus` は矩形を見ないので値は任意）。
    fn state_with(enabled: &[bool]) -> CommandBarState {
        let layouts = (0..enabled.len() + 1)
            .map(|i| {
                let rect = RECT {
                    left: i as i32 * 10,
                    top: 0,
                    right: i as i32 * 10 + 10,
                    bottom: 10,
                };
                ButtonLayout {
                    rect,
                    icon_rect: rect,
                }
            })
            .collect();
        CommandBarState {
            group_breaks: Vec::new(),
            buttons: enabled
                .iter()
                .map(|&e| ButtonItem {
                    id: 1,
                    enabled: e,
                    icon: None,
                    icon_disabled: None,
                })
                .collect(),
            overflow: ButtonItem {
                id: 0,
                enabled: true,
                icon: None,
                icon_disabled: None,
            },
            layouts,
            primary_shown: enabled.len(),
            separators: Vec::new(),
            hover: WindowHoverFade::new(HOVER_FADE_TIMER_ID),
            pressed: None,
            focused: None,
            tracking_mouse: false,
            context: Default::default(),
            colors: CommandBarColors::default(),
            dpi: 96,
            mica_active: false,
            last_a11y: Default::default(),
        }
    }

    #[test]
    fn unfocused_right_starts_at_the_first_enabled_button() {
        let s = state_with(&[true, true]);
        assert_eq!(next_focus(&s, 1), Some(0));
    }

    /// 押下で起きることは、押したボタンの `IDM_*` を送ることだけ。ここがずれると、支援技術
    /// （#1222）やキーボードからの実行が別のコマンドを走らせる。
    #[test]
    fn activation_carries_the_command_of_the_pressed_button() {
        let mut s = state_with(&[true, true]);
        s.buttons[0].id = 42;
        s.buttons[1].id = 43;
        let window = HWND(std::ptr::null_mut());
        assert_eq!(
            unsafe { activation_for(&s, window, 0) },
            Some(Activation::Command(42))
        );
        assert_eq!(
            unsafe { activation_for(&s, window, 1) },
            Some(Activation::Command(43))
        );
    }

    #[test]
    fn disabled_buttons_do_not_activate() {
        // グレーアウトしたボタンは、どの入口から来ても実行されない。
        let s = state_with(&[false, true]);
        assert_eq!(
            unsafe { activation_for(&s, HWND(std::ptr::null_mut()), 0) },
            None
        );
    }

    #[test]
    fn the_overflow_slot_opens_the_menu_instead_of_sending_a_command() {
        // 「…」の配置は主ボタンの次。ここを `buttons.len()` で引くと、幅不足でボタンが
        // 落ちているときにコマンドを 1 個ぶんずらして実行してしまう。
        let s = state_with(&[true, true]);
        let overflow = s.overflow_index();
        assert!(matches!(
            unsafe { activation_for(&s, HWND(std::ptr::null_mut()), overflow) },
            Some(Activation::Overflow { .. })
        ));
    }

    #[test]
    fn slots_without_a_button_activate_nothing() {
        // 配置に無い添字（幅で落ちたボタンを指す）では何も起こさない。
        let s = state_with(&[true, true]);
        assert_eq!(
            unsafe { activation_for(&s, HWND(std::ptr::null_mut()), 99) },
            None
        );
    }

    #[test]
    fn unfocused_left_starts_at_the_last_slot() {
        let s = state_with(&[true, true]);
        // 末尾は常に有効な「…」。
        assert_eq!(next_focus(&s, -1), Some(2));
    }

    #[test]
    fn walk_skips_disabled_buttons() {
        // 1 と 2 が無効 → 0 から右へ動くと 3（「…」）まで飛ぶ。
        let mut s = state_with(&[true, false, false]);
        s.focused = Some(0);
        assert_eq!(next_focus(&s, 1), Some(3));
    }

    #[test]
    fn walk_stops_at_the_ends_without_wrapping() {
        let mut s = state_with(&[true, true]);
        s.focused = Some(2); // 「…」= 末尾
        assert_eq!(next_focus(&s, 1), None, "must not wrap around to the front");

        s.focused = Some(0);
        assert_eq!(next_focus(&s, -1), None, "must not wrap around to the back");
    }

    #[test]
    fn all_primaries_disabled_still_reaches_the_overflow() {
        // 選択が無い状態（実機で確認した「全部グレー」）でも「…」へは行ける。
        let s = state_with(&[false, false, false, false]);
        assert_eq!(next_focus(&s, 1), Some(4));
    }

    #[test]
    fn no_layout_means_nowhere_to_go() {
        let mut s = state_with(&[true]);
        s.layouts.clear();
        assert_eq!(next_focus(&s, 1), None);
        assert_eq!(next_focus(&s, -1), None);
    }
}
