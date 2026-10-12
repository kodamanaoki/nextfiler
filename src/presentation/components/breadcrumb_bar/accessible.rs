//! パンくずバー（#676）の項目を支援技術へ公開する（#1222）。
//!
//! COM の作法・child id の規約・WinEvent の送出は
//! [`accessibility::bar`](crate::presentation::accessibility::bar) が持つ。ここが担うのは
//! 「今どの階層が並んでいるか」を数え上げることだけ。
//!
//! # 省略されたセグメントも公開する
//!
//! 帯の幅が足りないと**先頭側（祖先）から省略**されるため、配置（`layouts`）はセグメント列と
//! 1:1 にならない。それでも child id は `segments` の絶対インデックス由来で通し、省略された
//! 祖先も `OFFSCREEN` として並べる。移動は絶対インデックスで送るので、**画面に出ていなくても
//! 実行はできる**——コマンドバーで幅落ちしたボタンがどこからも押せないのとは対照的で、
//! ここで落とすと「画面が狭いときだけ祖先へ戻れない」という支援技術側の制約になってしまう。
//!
//! # シェブロンも項目として公開する（#825）
//!
//! シェブロンは「その階層の子フォルダーを出す」押せる要素なので、セグメントと交互に並べて
//! 公開する（child id は `2i` 番目がセグメント `i`、`2i+1` がその直後のシェブロン）。
//! 公開しないと、支援技術からはフライアウトへ到達する手段がまるごと無くなる。
//!
//! ただし**画面に出ていないシェブロンは無効**にする（既定アクションも持たせない）。矩形が
//! 無いとフライアウトを開く位置が決まらず、実行しても何も起きない＝「押せます」と言って
//! 押せないことになる。省略された祖先そのものへはセグメント側から移動できる。
//!
//! 省略記号「…」は項目にしない。その役目（畳まれた祖先へ移動する）は、`OFFSCREEN` で
//! 並んでいるセグメント項目が既に果たしている。

use super::CLASS_NAME;
use super::event_handler::{FlyoutOrigin, FlyoutRequest, flyout_request, post_flyout_request};
use super::state::{BreadcrumbState, HitZone};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use crate::presentation::windows::main_window::app_message::{AppMessage, send_app_message};
use windows::Win32::Foundation::{HWND, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_BUTTONMENU, ROLE_SYSTEM_PUSHBUTTON, ROLE_SYSTEM_TOOLBAR, STATE_SYSTEM_HASPOPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetParent, GetWindowLongPtrW};

/// 公開する項目のうち、`index` が指す先。
///
/// セグメントとシェブロンを交互に並べる規約の**単一の定義元**。数え上げ（[`snapshot`]）と
/// 実行（[`do_default_action`]）の両方がここを通る。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    /// セグメント `segment` 自身（クリックでその階層へ移動）。
    Segment(usize),
    /// セグメント `segment` 直後のシェブロン（クリックで子フォルダーのフライアウト）。
    Chevron(usize),
}

/// 公開順インデックスを [`ItemKind`] へ写す。
fn item_kind_of(index: usize) -> ItemKind {
    let segment = index / 2;
    if index.is_multiple_of(2) {
        ItemKind::Segment(segment)
    } else {
        ItemKind::Chevron(segment)
    }
}

/// このバーの実装を共通プロバイダーへ渡す口。
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
};

/// 生きているパンくずバーの状態。既に無ければ `None`。
///
/// # Safety
///
/// UI スレッド単一・非再入の前提で、短いスコープでのみ使う。
unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a mut BreadcrumbState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BreadcrumbState).as_mut() }
}

/// セグメント `index` の配置。溢れで欠けるため、絶対インデックスで引き当てる
/// （`layouts` の添字ではない）。
fn layout_of(state: &BreadcrumbState, index: usize) -> Option<&super::state::SegmentLayout> {
    state.layouts.iter().find(|l| l.index == index)
}

/// 現在並んでいるセグメントとシェブロンを数え上げる。
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let navigate = crate::fl!("acc-action-navigate");
    let expand = crate::fl!("acc-action-expand");

    let mut items = Vec::with_capacity(state.segments.len() * 2);
    for (index, segment) in state.segments.iter().enumerate() {
        let layout = layout_of(state, index);
        // このバーはキーボードフォーカスを受け取らない（Tab 到達は #827）。FOCUSABLE を
        // 立てると、支援技術がフォーカスを移せると誤解する。
        let base = ItemStateInput {
            focusable: false,
            bar_visible,
            bar_focused,
            ..Default::default()
        };
        items.push(BarItem {
            name: segment.label.clone(),
            role: ROLE_SYSTEM_PUSHBUTTON,
            state: bar::item_state(ItemStateInput {
                available: true,
                pressed: state.pressed == Some(HitZone::Segment(index)),
                on_screen: layout.is_some(),
                ..base
            }),
            rect: layout.map(|l| l.segment_rect),
            action: Some(navigate.clone()),
        });
        // シェブロン。矩形が無い（畳まれた祖先・右端で潰れた）ものは開く位置が決まらないため
        // 無効にし、既定アクションも持たせない。
        let chevron_rect = layout.and_then(|l| l.chevron_rect);
        items.push(BarItem {
            name: crate::fl!("acc-name-breadcrumb-chevron", name = segment.label.as_str()),
            role: ROLE_SYSTEM_BUTTONMENU,
            state: bar::item_state(ItemStateInput {
                available: chevron_rect.is_some(),
                pressed: state.pressed == Some(HitZone::Chevron(index))
                    || state.pending_chevron == Some(index),
                on_screen: chevron_rect.is_some(),
                ..base
            }) | STATE_SYSTEM_HASPOPUP,
            rect: chevron_rect,
            action: chevron_rect.is_some().then(|| expand.clone()),
        });
    }

    Some(BarSnapshot {
        role: ROLE_SYSTEM_TOOLBAR,
        extra_state: 0,
        // フォーカスは Win32 のもの（クリックで受け取る帯）。
        focus_authority: None,
        items,
    })
}

/// 公開順 `index` の項目の既定アクションを実行する。
///
/// セグメントならその階層へ移動、シェブロンならその階層の子フォルダーのフライアウト。
/// どちらも**借用を手放してから**親へ送る（親はこの通知の中でナビゲートし、このバーを
/// 読み書きする）。
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    /// 借用を手放した後に送るもの。
    enum Send {
        /// セグメント `usize` の階層へ移動する。
        Navigate(usize),
        /// フライアウトを開く。
        Flyout(FlyoutRequest),
    }

    // 借用はこのブロックの中だけ。シェブロンは開く位置（スクリーン座標）まで先に組み立てる。
    let pending = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return false;
        };
        match item_kind_of(index) {
            ItemKind::Segment(i) if i < state.segments.len() => Send::Navigate(i),
            ItemKind::Chevron(i) if i < state.segments.len() => {
                // 矩形が無いシェブロンは無効（`snapshot` が action を持たせないので通常ここへは
                // 来ないが、クライアントが child id を直に叩く経路も塞ぐ）。
                match flyout_request(state, hwnd, FlyoutOrigin::Chevron(i)) {
                    Some(request) => Send::Flyout(request),
                    None => return false,
                }
            }
            _ => return false,
        }
    };
    let Ok(parent) = (unsafe { GetParent(hwnd) }) else {
        return false;
    };
    match pending {
        Send::Navigate(segment_index) => {
            send_app_message(
                parent,
                AppMessage::BreadcrumbSegmentClicked { segment_index },
            );
        }
        Send::Flyout(request) => post_flyout_request(parent, request),
    }
    true
}

/// `WM_GETOBJECT`（`OBJID_CLIENT`）への応答。
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    bar::on_get_object(hwnd, wparam, ACCESS)
}

/// 前回通知時から変わっていれば WinEvent を送る。毎メッセージ後に呼ぶ前提。
pub(super) fn notify_changes(hwnd: HWND) {
    let events = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return;
        };
        let current = BarSignature {
            // ナビゲートするとセグメント列が丸ごと入れ替わる。同じ深さの別フォルダーへ
            // 移った場合も名前が変わるので、この版数で捉えられる。シェブロンは 1 セグメントに
            // 1 つで名前もセグメント名から作るため、ラベル列だけで child id の指す先が定まる。
            structure: bar::digest(state.segments.iter().map(|s| s.label.as_str())),
            // セグメントは常に移動できるが、**シェブロンは矩形の有無で可否が変わる**（帯の幅が
            // 縮んで祖先が畳まれると開けなくなる, #825）。ここを 0 に固定すると、支援技術は
            // 「押せます」と言ったままのシェブロンを持ち続ける。
            states: bar::digest(
                (0..state.segments.len())
                    .map(|i| layout_of(state, i).and_then(|l| l.chevron_rect).is_some()),
            ),
            item_count: state.segments.len() * 2,
            focused: None,
            selected: None,
            bar_focused: bar::has_focus(hwnd),
        };
        bar::events_for(current, &mut state.last_a11y)
    };
    // 借用を手放してから送る。WinEvent フックはインプロセスで同期的に走り得るため、
    // クライアントがこのバーを読み返しても状態を二重借用しない。
    bar::emit(hwnd, events);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_alternate_between_a_segment_and_its_chevron() {
        // child id の規約そのもの。ここが 1 つずれると、支援技術が「移動」を実行したつもりで
        // フライアウトを開く（あるいは逆）。
        assert_eq!(item_kind_of(0), ItemKind::Segment(0));
        assert_eq!(item_kind_of(1), ItemKind::Chevron(0));
        assert_eq!(item_kind_of(2), ItemKind::Segment(1));
        assert_eq!(item_kind_of(3), ItemKind::Chevron(1));
    }

    #[test]
    fn every_segment_contributes_exactly_one_pair() {
        // 公開順 0..2n が、セグメント 0..n をちょうど 1 回ずつ「移動」と「展開」で覆う。
        for segments in 1usize..8 {
            let mut seen_segments = Vec::new();
            let mut seen_chevrons = Vec::new();
            for index in 0..segments * 2 {
                match item_kind_of(index) {
                    ItemKind::Segment(i) => seen_segments.push(i),
                    ItemKind::Chevron(i) => seen_chevrons.push(i),
                }
            }
            let expected: Vec<usize> = (0..segments).collect();
            assert_eq!(seen_segments, expected, "segments={segments}");
            assert_eq!(seen_chevrons, expected, "segments={segments}");
        }
    }
}
