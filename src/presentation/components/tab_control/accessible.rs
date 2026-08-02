//! タブバー（#75）の項目を支援技術へ公開する（#1222）。
//!
//! COM の作法・child id の規約・WinEvent の送出は
//! [`accessibility::bar`](crate::presentation::accessibility::bar) が持つ。ここが担うのは
//! 「今どのタブが、どんな状態で並んでいるか」を数え上げることだけ。
//!
//! タブは `items` と `layouts` が 1:1 なので、child id は素直に表示順 + 1 になる。ただし
//! **帯からはみ出したタブ**（横スクロールを持たないため、幅を超えたぶんは単に見えない）は
//! `OFFSCREEN` として報告する。

use super::CLASS_NAME;
use super::event_handler;
use super::state::TabState;
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{ROLE_SYSTEM_PAGETAB, ROLE_SYSTEM_PAGETABLIST};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetClientRect, GetWindowLongPtrW};

/// このバーの実装を共通プロバイダへ渡す口。
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
};

/// 生きているタブバーの状態。既に無ければ `None`。
///
/// # Safety
///
/// UI スレッド単一・非再入の前提で、短いスコープでのみ使う。
unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a mut TabState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TabState).as_mut() }
}

/// `rect` が帯の内側に少しでも掛かっているか。
///
/// タブバーは横スクロールを持たず、幅を超えたタブは配置だけ作られて画面に出ない。矩形の
/// 有無ではなく帯との重なりで判定しないと、見えないタブを「見えている」と報告してしまう。
fn intersects(client: RECT, rect: RECT) -> bool {
    rect.left < client.right
        && rect.right > client.left
        && rect.top < client.bottom
        && rect.bottom > client.top
}

/// 現在並んでいるタブを数え上げる。
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let action = crate::fl!("acc-action-switch");

    let items = state
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let rect = state.layouts.get(index).map(|l| l.tab_rect);
            let on_screen = rect.is_some_and(|r| intersects(client, r));
            let selected = state.selected_index == Some(index);
            BarItem {
                name: item.caption.clone(),
                role: ROLE_SYSTEM_PAGETAB,
                state: bar::item_state(ItemStateInput {
                    selectable: true,
                    selected,
                    focusable: true,
                    // タブバーは項目単位のキーボードフォーカスを持たない。選択中のタブが
                    // フォーカス位置でもある（Explorer のタブと同じ扱い）。
                    focused: selected,
                    bar_focused,
                    available: true,
                    pressed: state.pressed_tab_index == Some(index),
                    on_screen,
                    bar_visible,
                }),
                rect,
                action: Some(action.clone()),
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_PAGETABLIST,
        extra_state: 0,
        items,
    })
}

/// 表示順 `index` のタブへ切り替える。
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let message = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return false;
        };
        if index >= state.items.len() {
            return false;
        }
        event_handler::select_tab(state, hwnd, index)
    };
    // 借用を手放してから送る（親はこの通知の中でタブ内容を差し替え、このバーを読み返す）。
    event_handler::send_to_parent(hwnd, message);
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
            structure: bar::digest(state.items.iter().map(|i| i.caption.as_str())),
            // タブに可否の概念は無い（常に切り替えられる）。
            states: 0,
            item_count: state.items.len(),
            focused: state.selected_index,
            selected: state.selected_index,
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

    fn rect(left: i32, right: i32) -> RECT {
        RECT {
            left,
            top: 0,
            right,
            bottom: 30,
        }
    }

    #[test]
    fn tabs_inside_the_bar_are_on_screen() {
        let client = rect(0, 200);
        assert!(intersects(client, rect(0, 100)));
        assert!(intersects(client, rect(100, 200)));
        // 右端に少しでも掛かっていれば見えている。
        assert!(intersects(client, rect(199, 300)));
    }

    #[test]
    fn tabs_pushed_past_the_right_edge_are_not_on_screen() {
        // タブバーは横スクロールを持たないため、幅を超えたタブは配置だけあって見えない。
        // 矩形の有無で判定すると、これを「見えている」と報告してしまう。
        let client = rect(0, 200);
        assert!(!intersects(client, rect(200, 300)));
        assert!(!intersects(client, rect(400, 500)));
    }

    #[test]
    fn an_empty_bar_shows_nothing() {
        // resize 前はクライアント幅が 0 になりうる。そのとき全タブが画面外。
        let client = rect(0, 0);
        assert!(!intersects(client, rect(0, 100)));
    }
}
