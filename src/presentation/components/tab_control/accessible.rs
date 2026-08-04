//! タブバー（#75）の項目を支援技術へ公開する（#1222）。
//!
//! COM の作法・child id の規約・WinEvent の送出は
//! [`accessibility::bar`](crate::presentation::accessibility::bar) が持つ。ここが担うのは
//! 「今どのタブが、どんな状態で並んでいるか」を数え上げることだけ。
//!
//! タブは `items` と `layouts` が 1:1 なので、child id は素直に表示順 + 1 になる。ただし
//! **窓からはみ出したタブ**は `OFFSCREEN` として報告する。タブ幅圧縮（#1255）が効いている
//! 間ははみ出さないので、実際に報告されるのは横スクロール（#1257）に切り替わったときだけ。
//! 送るたびに出入りするので、状態の版数（[`BarSignature::states`]）にも畳んで通知へ乗せる。
//!
//! 末尾には帯の付属物を足す — 新規タブ(+)ボタン（#679）は常に 1 件、横スクロールのシェブロン
//! （#1257）は溢れている間だけ 2 件。どれも自前描画で子ウィンドウを持たないので、公開しなければ
//! マウスでしか押せないボタンになってしまう。
//!
//! 並びは [`item_actions`] 1 か所から作る。数え上げ・既定アクション・件数を別々に書くと、
//! 「最後のタブを選んだつもりが + が押される」形のずれが出る。

use super::scroll::{self, ScrollDir};
use super::state::TabState;
use super::{CLASS_NAME, event_handler, new_tab_button};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_PAGETAB, ROLE_SYSTEM_PAGETABLIST, ROLE_SYSTEM_PUSHBUTTON,
};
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
/// 幅圧縮（#1255）の下限でも収まらない枚数では、窓の外のタブは配置だけ作られて画面に出ない
/// （#1257 の横スクロールで送れば出てくる）。矩形の有無ではなく帯との重なりで判定しないと、
/// 見えないタブを「見えている」と報告してしまう。
fn intersects(client: RECT, rect: RECT) -> bool {
    rect.left < client.right
        && rect.right > client.left
        && rect.top < client.bottom
        && rect.bottom > client.top
}

/// child id が指す項目の既定アクション。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ItemAction {
    /// 表示順 `usize` のタブへ切り替える。
    SelectTab(usize),
    /// 新規タブ(+)ボタン（#679）を押す。
    NewTab,
    /// 横スクロール（#1257）のシェブロンを押す。
    Scroll(ScrollDir),
}

/// 公開する項目の並び。**数え上げ・既定アクション・件数はすべてここから作る。**
///
/// タブが先で、付属物が後。シェブロン（#1257）は溢れている間だけ現れるので、件数は
/// `タブ枚数 + 1` か `+ 3` のどちらかになる。
fn item_actions(tab_count: usize, overflow: bool) -> Vec<ItemAction> {
    let mut actions: Vec<ItemAction> = (0..tab_count).map(ItemAction::SelectTab).collect();
    actions.push(ItemAction::NewTab);
    if overflow {
        actions.push(ItemAction::Scroll(ScrollDir::Left));
        actions.push(ItemAction::Scroll(ScrollDir::Right));
    }
    actions
}

/// 現在並んでいる項目を数え上げる。
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let switch = crate::fl!("acc-action-switch");
    let press = crate::fl!("acc-action-press");

    let items = item_actions(state.items.len(), state.geometry.overflow)
        .into_iter()
        .map(|action| match action {
            ItemAction::SelectTab(index) => {
                let rect = state.layouts.get(index).map(|l| l.tab_rect);
                let selected = state.selected_index == Some(index);
                BarItem {
                    name: state.items[index].caption.clone(),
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
                        on_screen: rect.is_some_and(|r| intersects(client, r)),
                        bar_visible,
                    }),
                    rect,
                    action: Some(switch.clone()),
                }
            }
            // + ボタンは帯の右端へ留まるので、タブと違って画面外にはならない（幅がボタン
            // 1 個ぶんも無い間だけ掛からない）。
            ItemAction::NewTab => {
                let rect = new_tab_button::rect_for(
                    &state.layouts,
                    &state.geometry,
                    state.client_width,
                    state.dpi,
                );
                BarItem {
                    name: crate::fl!("cmd-tab-new"),
                    role: ROLE_SYSTEM_PUSHBUTTON,
                    state: bar::item_state(ItemStateInput {
                        focusable: true,
                        bar_focused,
                        available: true,
                        pressed: state.pressed_new_tab,
                        on_screen: intersects(client, rect),
                        bar_visible,
                        ..Default::default()
                    }),
                    rect: Some(rect),
                    action: Some(press.clone()),
                }
            }
            // 端に着いたシェブロンは `UNAVAILABLE`。押しても動かないことを、見た目（淡色）と
            // 同じだけ支援技術にも伝える。
            ItemAction::Scroll(dir) => {
                let rect = scroll::button_rect(dir, state.client_width, state.dpi);
                BarItem {
                    name: match dir {
                        ScrollDir::Left => crate::fl!("acc-name-tab-scroll-left"),
                        ScrollDir::Right => crate::fl!("acc-name-tab-scroll-right"),
                    },
                    role: ROLE_SYSTEM_PUSHBUTTON,
                    state: bar::item_state(ItemStateInput {
                        focusable: true,
                        bar_focused,
                        available: scroll::can_scroll(&state.geometry, state.scroll_x, dir),
                        pressed: state.pressed_scroll == Some(dir),
                        on_screen: intersects(client, rect),
                        bar_visible,
                        ..Default::default()
                    }),
                    rect: Some(rect),
                    action: Some(press.clone()),
                }
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_PAGETABLIST,
        extra_state: 0,
        items,
    })
}

/// 表示順 `index` の項目の既定アクションを実行する。
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let message = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return false;
        };
        let actions = item_actions(state.items.len(), state.geometry.overflow);
        match actions.get(index) {
            None => return false,
            // スクロール（#1257）は親へ知らせるものが無い（帯の中で完結する）。
            Some(ItemAction::Scroll(dir)) => {
                let delta = scroll::step_delta(&state.layouts, &state.geometry, *dir);
                if scroll::set_scroll(state, state.scroll_x + delta) {
                    unsafe {
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return true;
            }
            Some(ItemAction::NewTab) => {
                let ctrl_id = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                        hwnd,
                        windows::Win32::UI::WindowsAndMessaging::GWLP_ID,
                    )
                } as i32;
                crate::presentation::windows::main_window::app_message::AppMessage::NewTab {
                    pane_index: event_handler::ctrl_id_to_pane_idx(ctrl_id),
                }
            }
            Some(ItemAction::SelectTab(i)) => event_handler::select_tab(state, hwnd, *i),
        }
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
            // タブに可否の概念は無い（常に切り替えられる）。+ ボタン（#679）も常に押せる。
            // 変わるのは横スクロール（#1257）まわり — 端に着いたシェブロンの可否と、送りで
            // 出入りするタブの可視。どちらも「見え方が変わった」ので状態変化として流す。
            states: bar::digest(
                state
                    .layouts
                    .iter()
                    .map(|l| (l.tab_rect.left, l.tab_rect.right))
                    .chain([(state.scroll_x, state.geometry.max_scroll)]),
            ),
            // 付属物のぶんだけ多い。スナップショットの件数と食い違うと、可否変化の通知が
            // 末尾の child id へ届かなくなる。
            item_count: item_actions(state.items.len(), state.geometry.overflow).len(),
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
        // 窓を超えたタブは配置だけあって見えない（送れば出てくる, #1257）。矩形の有無で
        // 判定すると、これを「見えている」と報告してしまう。
        let client = rect(0, 200);
        assert!(!intersects(client, rect(200, 300)));
        assert!(!intersects(client, rect(400, 500)));
        // 左へ送って窓の外へ出たタブも同じ。
        assert!(!intersects(client, rect(-120, -20)));
    }

    /// 末尾の 1 件は + ボタン、その先は無い（#679）。
    #[test]
    fn the_last_item_is_the_new_tab_button() {
        let actions = item_actions(3, false);
        assert_eq!(actions[0], ItemAction::SelectTab(0));
        assert_eq!(actions[2], ItemAction::SelectTab(2));
        assert_eq!(actions[3], ItemAction::NewTab);
        assert_eq!(actions.len(), 4, "+ の先は無い");
    }

    /// 溢れている間はシェブロン 2 件が + の後ろに付く（#1257）。
    ///
    /// 件数は通知の版数（`item_count`）にも使うので、ここがずれると可否変化が末尾の child id
    /// へ届かなくなる。
    #[test]
    fn the_scroll_chevrons_appear_only_while_the_strip_overflows() {
        let actions = item_actions(3, true);
        assert_eq!(
            actions,
            vec![
                ItemAction::SelectTab(0),
                ItemAction::SelectTab(1),
                ItemAction::SelectTab(2),
                ItemAction::NewTab,
                ItemAction::Scroll(ScrollDir::Left),
                ItemAction::Scroll(ScrollDir::Right),
            ]
        );
        assert_eq!(item_actions(3, false).len(), 4, "溢れていなければ出ない");
    }

    /// タブが 1 枚も無くても + はある（`Pane` は必ず 1 枚持つが、公開側で前提にはしない）。
    #[test]
    fn a_bar_without_tabs_still_offers_the_new_tab_button() {
        assert_eq!(item_actions(0, false), vec![ItemAction::NewTab]);
    }

    #[test]
    fn an_empty_bar_shows_nothing() {
        // resize 前はクライアント幅が 0 になりうる。そのとき全タブが画面外。
        let client = rect(0, 0);
        assert!(!intersects(client, rect(0, 100)));
    }
}
