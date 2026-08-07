//! 自前ポップアップメニューを支援技術へ公開する（#853）。
//!
//! 標準の `TrackPopupMenu` は OS が中身を公開していた。自前描画に替えると、そのままでは
//! スクリーンリーダーから「空のウィンドウ」にしか見えず、メニューが存在しないのと同じになる。
//! COM の作法・child id の規約・WinEvent の送出は
//! [`accessibility::bar`](crate::presentation::accessibility::bar) が持つので、ここは
//! 「今どんな項目があり、どれが選ばれているか」を数え上げるだけ。
//!
//! # フォーカスの扱い
//!
//! ポップアップは `WS_EX_NOACTIVATE` で Win32 のフォーカスを取らない（標準メニューと同じ）。
//! そのため `bar::has_focus` は常に偽になるが、**開いている間の入力を受けているのはこの
//! ポップアップ**なので、コンテナは「フォーカスを持っている」として報告する。ここを偽のまま
//! にすると、選択中の項目が `STATE_SYSTEM_FOCUSED` を主張できず読み上げ位置が伝わらない。

use super::window::{PopupWindowState, WM_POPUP_INVOKE, state_of};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_MENUITEM, ROLE_SYSTEM_MENUPOPUP, ROLE_SYSTEM_SEPARATOR, STATE_SYSTEM_HASPOPUP,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// このポップアップの実装を共通プロバイダへ渡す口。
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
};

/// 生きているポップアップの状態。既に無ければ `None`。
fn live_state<'a>(hwnd: HWND) -> Option<&'a PopupWindowState> {
    // `state_of` がクラス名を照合するので、破棄済み HWND の値が別ウィンドウへ再利用されていても
    // 誤って読まない。
    unsafe { state_of(hwnd) }
}

/// 現在の項目を数え上げる。
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = live_state(hwnd)?;
    let bar_visible = bar::is_visible(hwnd);
    let selected = state.selected.get();
    let m = state.metrics;
    let l = &state.layout;
    let viewport_top = l.viewport_top(m);
    let viewport_bottom = viewport_top + l.viewport_height(m);
    let scroll = state.scroll.get();

    let items = state
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let top = viewport_top - scroll + l.tops[index];
            let bottom = top + l.heights[index];
            // 画面（帯）に出ていない項目は矩形を持たない＝`OFFSCREEN`。スクロールすれば
            // 辿り着けることを表す（`INVISIBLE` とは意味が違う, #1222）。
            let on_screen = bottom > viewport_top && top < viewport_bottom;
            let rect = on_screen.then_some(RECT {
                left: m.pad_x,
                top,
                right: l.width - m.pad_x,
                bottom,
            });
            BarItem {
                name: item.label.clone(),
                role: if item.separator {
                    ROLE_SYSTEM_SEPARATOR
                } else {
                    ROLE_SYSTEM_MENUITEM
                },
                state: bar::item_state(ItemStateInput {
                    focusable: item.selectable(),
                    focused: selected == Some(index),
                    // モジュールコメント「フォーカスの扱い」。
                    bar_focused: true,
                    available: item.enabled,
                    on_screen,
                    bar_visible,
                    ..Default::default()
                }) | if item.has_submenu {
                    // 「開けるサブメニューがある」ことを言わないと、支援技術は
                    // → キーで展開できることを伝えられない。
                    STATE_SYSTEM_HASPOPUP
                } else {
                    0
                },
                rect,
                action: (!item.separator).then(|| {
                    if item.has_submenu {
                        crate::fl!("acc-action-expand")
                    } else {
                        crate::fl!("acc-action-press")
                    }
                }),
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_MENUPOPUP,
        extra_state: 0,
        items,
    })
}

/// 表示順 `index` の項目を実行する。
///
/// 実行の主体は [`session`](super::session) のモーダルループで、その状態はスタック上にあって
/// ここからは触れない。**自分自身のウィンドウへ私用メッセージを投げて**ループに拾わせる
/// （宛先の HWND で階層が決まるので、深いサブメニューの項目でも正しい階層へ届く）。
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let Some(state) = live_state(hwnd) else {
        return false;
    };
    if state.items.get(index).is_none_or(|item| !item.selectable()) {
        return false;
    }
    unsafe { PostMessageW(Some(hwnd), WM_POPUP_INVOKE, WPARAM(index), LPARAM(0)) }.is_ok()
}

/// `WM_GETOBJECT`（`OBJID_CLIENT`）への応答。
pub(super) fn on_get_object(hwnd: HWND, wparam: WPARAM) -> LRESULT {
    bar::on_get_object(hwnd, wparam, ACCESS)
}

/// 前回通知時から変わっていれば WinEvent を送る。選択・スクロールを動かしたあとに呼ぶ。
pub(super) fn notify_changes(hwnd: HWND) {
    let events = {
        let Some(state) = live_state(hwnd) else {
            return;
        };
        let current = BarSignature {
            // 項目の並びは開いている間は変わらないが、規約どおり並びから取る。
            structure: bar::digest(state.items.iter().map(|item| item.label.as_str())),
            states: bar::digest(state.items.iter().map(|item| item.enabled)),
            item_count: state.items.len(),
            focused: state.selected.get(),
            // メニュー項目に「選択」の概念は無い（フォーカスがそのまま強調になる）。
            selected: None,
            bar_focused: true,
        };
        let mut last = state.last_a11y.get();
        let events = bar::events_for(current, &mut last);
        state.last_a11y.set(last);
        events
    };
    bar::emit(hwnd, events);
}
