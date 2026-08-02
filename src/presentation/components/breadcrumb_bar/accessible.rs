//! パンくずバー（#676）の項目を支援技術へ公開する（#1222）。
//!
//! COM の作法・child id の規約・WinEvent の送出は
//! [`accessibility::bar`](crate::presentation::accessibility::bar) が持つ。ここが担うのは
//! 「今どの階層が並んでいるか」を数え上げることだけ。
//!
//! # 省略されたセグメントも公開する
//!
//! 帯の幅が足りないと**先頭側（祖先）から省略**されるため、配置（`layouts`）はセグメント列と
//! 1:1 にならない。それでも child id は `segments` の絶対インデックス + 1 で通し、省略された
//! 祖先も `OFFSCREEN` として並べる。移動は絶対インデックスで送るので、**画面に出ていなくても
//! 実行はできる**——コマンドバーで幅落ちしたボタンがどこからも押せないのとは対照的で、
//! ここで落とすと「画面が狭いときだけ祖先へ戻れない」という支援技術側の制約になってしまう。

use super::CLASS_NAME;
use super::state::{BreadcrumbState, HitZone};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use crate::presentation::windows::main_window::app_message::{AppMessage, send_app_message};
use windows::Win32::Foundation::{HWND, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::{ROLE_SYSTEM_PUSHBUTTON, ROLE_SYSTEM_TOOLBAR};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetParent, GetWindowLongPtrW};

/// このバーの実装を共通プロバイダへ渡す口。
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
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

/// 現在並んでいるセグメントを数え上げる。
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let action = crate::fl!("acc-action-navigate");

    let items = state
        .segments
        .iter()
        .enumerate()
        .map(|(index, segment)| {
            // 配置は溢れで欠けるため、絶対インデックスで引き当てる（`layouts` の添字ではない）。
            let layout = state.layouts.iter().find(|l| l.index == index);
            BarItem {
                name: segment.label.clone(),
                role: ROLE_SYSTEM_PUSHBUTTON,
                state: bar::item_state(ItemStateInput {
                    // このバーはキーボードフォーカスを受け取らない（Tab 到達は #827）。
                    // FOCUSABLE を立てると、支援技術がフォーカスを移せると誤解する。
                    focusable: false,
                    available: true,
                    pressed: state.pressed == Some(HitZone::Segment(index)),
                    on_screen: layout.is_some(),
                    bar_visible,
                    bar_focused,
                    ..Default::default()
                }),
                rect: layout.map(|l| l.segment_rect),
                action: Some(action.clone()),
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_TOOLBAR,
        extra_state: 0,
        items,
    })
}

/// 絶対インデックス `index` の階層へ移動する。
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return false;
        };
        if index >= state.segments.len() {
            return false;
        }
    }
    // 借用を手放してから送る（親はこの通知の中でナビゲートし、このバーを読み返す）。
    let Ok(parent) = (unsafe { GetParent(hwnd) }) else {
        return false;
    };
    send_app_message(
        parent,
        AppMessage::BreadcrumbSegmentClicked {
            segment_index: index,
        },
    );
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
            // 移った場合も名前が変わるので、この版数で捉えられる。
            structure: bar::digest(state.segments.iter().map(|s| s.label.as_str())),
            // セグメントに可否も選択もフォーカスも無い（移動は常にできる）。
            states: 0,
            item_count: state.segments.len(),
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
