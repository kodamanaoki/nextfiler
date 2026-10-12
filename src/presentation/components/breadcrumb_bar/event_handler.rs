use super::state::{BreadcrumbState, HitZone};
use crate::presentation::windows::main_window::app_message::{
    AppMessage, post_app_message, send_app_message,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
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

/// `pt` が乗っている領域を判定する。
fn hit_test(state: &BreadcrumbState, pt: POINT) -> HitZone {
    // 矩形は島の枠の内側（縦に inset だけ狭い, #2609）。縦は矩形でなく帯全体で判定し、
    // 枠の位置のクリックが Blank に落ちないようにする。帯の外（`SetCapture` 中に外で離した
    // 位置）は従来どおり Blank——押下と食い違って誤クリック扱いになる。
    if pt.y < 0 || pt.y >= state.client_height {
        return HitZone::Blank;
    }
    let in_columns = |r: &RECT| pt.x >= r.left && pt.x < r.right;
    if let Some(mark) = state.overflow_rect
        && in_columns(&mark)
    {
        return HitZone::Overflow;
    }
    for layout in &state.layouts {
        if in_columns(&layout.segment_rect) {
            return HitZone::Segment(layout.index);
        }
        if let Some(chevron) = layout.chevron_rect
            && in_columns(&chevron)
        {
            return HitZone::Chevron(layout.index);
        }
    }
    HitZone::Blank
}

/// [`hit_test`] のテスト用公開ラッパー（判定表そのものを検証するため）。
#[cfg(test)]
pub(crate) fn hit_zone_for_test(state: &BreadcrumbState, pt: POINT) -> HitZone {
    hit_test(state, pt)
}

/// ホバーのバックプレートを描く対象。真の空白なら `None`。
///
/// セグメントに加えてシェブロンと「…」も対象にする（どれも押せる＝押せることを見せる）。
fn hovered_zone(state: &BreadcrumbState, pt: POINT) -> Option<HitZone> {
    match hit_test(state, pt) {
        HitZone::Blank => None,
        zone => Some(zone),
    }
}

/// WM_MOUSEMOVE ハンドラー。ホバー状態を更新し、変化時のみ再描画する。
pub(crate) unsafe fn handle_mouse_move(
    state: &mut BreadcrumbState,
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let new_hovered = hovered_zone(state, lparam_to_point(lparam));
        // フェード（#682）が再描画とタイマーまで面倒を見る。
        state
            .hover
            .set_target(window, new_hovered, state.colors.high_contrast);
        // 帯の上にいるあいだは島の面も hover 色へ寄せる（#2609）。
        state
            .field_hover
            .set_target(window, Some(()), state.colors.high_contrast);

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

/// WM_MOUSELEAVE ハンドラー。ホバーを消して再描画する。
pub(crate) unsafe fn handle_mouse_leave(state: &mut BreadcrumbState, window: HWND) -> LRESULT {
    state
        .hover
        .set_target(window, None, state.colors.high_contrast);
    state
        .field_hover
        .set_target(window, None, state.colors.high_contrast);
    state.tracking_mouse = false;
    LRESULT(0)
}

/// hover のフェード（#682）のコマ送り（`WM_TIMER`）。
pub(crate) fn on_hover_fade_tick(state: &mut BreadcrumbState, window: HWND) -> LRESULT {
    state.hover.tick(window);
    LRESULT(0)
}

/// 島の hover フェード（#2609）のコマ送り（`WM_TIMER`）。
pub(crate) fn on_field_hover_fade_tick(state: &mut BreadcrumbState, window: HWND) -> LRESULT {
    state.field_hover.tick(window);
    LRESULT(0)
}

/// WM_LBUTTONDOWN ハンドラー。押下位置を記録してキャプチャを取る。
pub(crate) unsafe fn handle_lbutton_down(
    state: &mut BreadcrumbState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let zone = hit_test(state, lparam_to_point(lparam));
        state.pressed = Some(zone);
        // 空白以外は押下バックプレートを描くので再描画する。
        if zone != HitZone::Blank {
            let _ = InvalidateRect(Some(window), None, false);
        }
        SetCapture(window);
        LRESULT(0)
    }
}

/// WM_LBUTTONUP ハンドラー。
///
/// 押下と同じ場所で離されたときだけ動作する（食い違いは誤クリック扱いで何もしない）。
/// セグメントならその階層へ移動、シェブロン / 「…」ならフライアウト（#825）、空白部なら
/// 編集モードへ。
pub(crate) unsafe fn handle_lbutton_up(
    state: &mut BreadcrumbState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let released_on = hit_test(state, lparam_to_point(lparam));
        let pressed = state.pressed.take();
        let _ = InvalidateRect(Some(window), None, false);

        let Ok(parent) = GetParent(window) else {
            return LRESULT(0);
        };

        match (pressed, released_on) {
            // セグメントのクリック → その階層へ移動
            (Some(HitZone::Segment(p)), HitZone::Segment(r)) if p == r => {
                send_app_message(
                    parent,
                    AppMessage::BreadcrumbSegmentClicked { segment_index: p },
                );
            }
            // シェブロンのクリック → その階層の子フォルダーのフライアウト（#825）
            (Some(HitZone::Chevron(p)), HitZone::Chevron(r)) if p == r => {
                if let Some(request) = flyout_request(state, window, FlyoutOrigin::Chevron(p)) {
                    post_flyout_request(parent, request);
                }
            }
            // 「…」のクリック → 省略された祖先のフライアウト（#825）
            (Some(HitZone::Overflow), HitZone::Overflow) => {
                if let Some(request) = flyout_request(state, window, FlyoutOrigin::Overflow) {
                    post_flyout_request(parent, request);
                }
            }
            // 空白部のクリック → 編集モードへ（Explorer / Files と同じ）。
            // シェブロン・「…」上のクリックはここに落とさない。
            (Some(HitZone::Blank), HitZone::Blank) => {
                send_app_message(parent, AppMessage::BreadcrumbEditRequested);
            }
            _ => {}
        }
        LRESULT(0)
    }
}

/// WM_RBUTTONDOWN ハンドラー（#1714）。押下位置を記録してキャプチャを取る。
///
/// 左と違い**押下バックプレートは描かない**（Explorer / Files もコンテキストメニューの
/// 呼び出しでは手応えを出さない）。記録先も左とは別の
/// [`BreadcrumbState::right_pressed`](super::state::BreadcrumbState::right_pressed)。
pub(crate) unsafe fn handle_rbutton_down(
    state: &mut BreadcrumbState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        state.right_pressed = Some(hit_test(state, lparam_to_point(lparam)));
        SetCapture(window);
        LRESULT(0)
    }
}

/// WM_RBUTTONUP ハンドラー（#1714）。
///
/// 押下と同じセグメント上で離されたときだけコンテキストメニューを要求する。シェブロン・
/// 「…」・空白では何も出さない——それぞれ左クリックに固有の意味（フライアウト / 編集モード）
/// があり、そこへ「このフォルダーを開く」メニューを出すと対象が曖昧になる。
pub(crate) unsafe fn handle_rbutton_up(
    state: &mut BreadcrumbState,
    window: HWND,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let _ = ReleaseCapture();
        let point = lparam_to_point(lparam);
        let released_on = hit_test(state, point);
        let pressed = state.right_pressed.take();

        let Ok(parent) = GetParent(window) else {
            return LRESULT(0);
        };
        if let Some(index) = context_menu_segment(pressed, released_on) {
            // アンカーはクリック位置そのもの（コンテキストメニューの作法）。矩形の左下から
            // 開くシェブロンのフライアウト（#825）とはここが違う。
            let mut anchor = point;
            let _ = ClientToScreen(window, &mut anchor);
            post_context_menu_request(parent, index, anchor);
        }
        LRESULT(0)
    }
}

/// 右クリックがコンテキストメニューを出す条件（#1714）。出すなら対象セグメントの絶対
/// インデックス。
///
/// 押下と離上が**同じセグメント**でなければ出さない。左クリックと同じ規律で、押した場所と
/// 違うところで離すのは誤クリック扱い。セグメント以外のゾーン（シェブロン・「…」・空白）は
/// そもそも対象のフォルダーを持たないので出さない。
fn context_menu_segment(pressed: Option<HitZone>, released_on: HitZone) -> Option<usize> {
    match (pressed, released_on) {
        (Some(HitZone::Segment(p)), HitZone::Segment(r)) if p == r => Some(p),
        _ => None,
    }
}

/// コンテキストメニューの表示を親へ依頼する（#1714）。
///
/// フライアウト（[`post_flyout_request`]）と同じく**投函**する。`TrackPopupMenu` は閉じるまで
/// 戻らないモーダルループなので、同期送信すると `wnd_proc` が握っている
/// `&mut BreadcrumbState` の内側でメニューが回り、しかもマウスキャプチャを握ったままになる。
/// 投函なら `wnd_proc` が戻り、キャプチャも解放されたあとで開く。
fn post_context_menu_request(parent: HWND, segment_index: usize, anchor: POINT) {
    post_app_message(
        parent,
        AppMessage::BreadcrumbContextMenuRequested {
            segment_index,
            x: anchor.x,
            y: anchor.y,
        },
    );
}

/// フライアウトの出どころ。
pub(crate) enum FlyoutOrigin {
    /// セグメント直後のシェブロン。値はセグメントの絶対インデックス。
    Chevron(usize),
    /// 省略記号「…」。
    Overflow,
}

/// フライアウトを開く要求（[`post_flyout_request`] へ渡す）。
pub(crate) struct FlyoutRequest {
    /// 子を出す対象セグメント。`None` は「…」（省略された祖先）。
    pub segment_index: Option<usize>,
    /// メニューを開くスクリーン座標。
    pub anchor: POINT,
}

/// `origin` の矩形からフライアウトの要求を組み立てる（#825）。
///
/// アンカーは矩形の**左下**をスクリーン座標へ写したもので、メニューは帯の直下へ開く。
/// 矩形が無い（畳まれた祖先・右端で潰れたシェブロン・省略なし）なら開く位置が決まらないので
/// `None`。送信と分けてあるのは、バーの状態を借用したまま親へ送らないため
/// （親はこの通知の中でこのバーを読み書きする）。
pub(crate) fn flyout_request(
    state: &BreadcrumbState,
    window: HWND,
    origin: FlyoutOrigin,
) -> Option<FlyoutRequest> {
    let (rect, segment_index) = match origin {
        FlyoutOrigin::Chevron(index) => {
            let layout = state.layouts.iter().find(|l| l.index == index)?;
            (layout.chevron_rect?, Some(index))
        }
        FlyoutOrigin::Overflow => (state.overflow_rect?, None),
    };
    let mut anchor = POINT {
        x: rect.left,
        y: rect.bottom,
    };
    unsafe {
        let _ = ClientToScreen(window, &mut anchor);
    }
    Some(FlyoutRequest {
        segment_index,
        anchor,
    })
}

/// フライアウトの表示を親へ依頼する。子一覧の取得は親（`OmnibarController`）が非同期に
/// 投げるので、ここで渡すのは対象と位置だけ。
///
/// 他の子ウィンドウ起点の通知と違い、**同期送信（`send_app_message`）ではなく投函する**。
/// 親の処理はこのバーの状態を書き換える（取得待ちのシェブロンを押下状態にする）ので、同期に
/// すると `wnd_proc` が握っている `&mut BreadcrumbState` の内側で同じ状態がもう一度可変借用
/// される。投函なら `wnd_proc` が戻ってから処理されるため、その入れ子が構造的に起きない。
/// フライアウト自体もともと非同期（子一覧の列挙を待つ）なので、1 メッセージ分の遅れは見えない。
pub(crate) fn post_flyout_request(parent: HWND, request: FlyoutRequest) {
    post_app_message(
        parent,
        AppMessage::BreadcrumbFlyoutRequested {
            segment_index: request.segment_index,
            x: request.anchor.x,
            y: request.anchor.y,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// セグメント上で押して同じセグメントで離したときだけメニューを出す（#1714）。
    #[test]
    fn the_context_menu_targets_the_segment_that_was_pressed_and_released() {
        assert_eq!(
            context_menu_segment(Some(HitZone::Segment(2)), HitZone::Segment(2)),
            Some(2)
        );
    }

    /// 押下と離上のセグメントが違えば誤クリック（左クリックと同じ規律）。ここを緩めると、
    /// 押した祖先ではなく指を離した先のフォルダーを対象にしたメニューが出る。
    #[test]
    fn a_release_on_another_segment_opens_nothing() {
        assert_eq!(
            context_menu_segment(Some(HitZone::Segment(0)), HitZone::Segment(1)),
            None
        );
    }

    /// セグメント以外のゾーンでは出さない。シェブロン・「…」は左クリックでフライアウト、
    /// 空白は編集モードという固有の意味を持ち、対象のフォルダーも決まらない。
    #[test]
    fn non_segment_zones_open_nothing() {
        for zone in [HitZone::Chevron(0), HitZone::Overflow, HitZone::Blank] {
            assert_eq!(
                context_menu_segment(Some(zone), zone),
                None,
                "{zone:?} でメニューを出してはいけない"
            );
        }
    }

    /// 右ボタンを押していない状態（`None`）で離上だけ届いても出さない。バーの外で押して
    /// バーの上で離した場合がこれ（キャプチャを取っていない側のボタン）。
    #[test]
    fn a_release_without_a_press_opens_nothing() {
        assert_eq!(context_menu_segment(None, HitZone::Segment(0)), None);
    }
}
