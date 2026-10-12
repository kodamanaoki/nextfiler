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

use super::window::{PopupWindowState, RenderItem, WM_POPUP_INVOKE, state_of};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_MENUITEM, ROLE_SYSTEM_MENUPOPUP, ROLE_SYSTEM_SEPARATOR, STATE_SYSTEM_HASPOPUP,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, STATE_SYSTEM_CHECKED};

/// このポップアップの実装を共通プロバイダーへ渡す口。
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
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
            let (state, action) =
                expose_item(item, selected == Some(index), on_screen, bar_visible);
            BarItem {
                name: item.label.clone(),
                role: if item.separator {
                    ROLE_SYSTEM_SEPARATOR
                } else {
                    ROLE_SYSTEM_MENUITEM
                },
                state,
                rect,
                action,
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_MENUPOPUP,
        extra_state: 0,
        // モジュールコメント「フォーカスの扱い」。Win32 のフォーカスは取らないので、
        // `GetFocus()` に任せると `accFocus` もコンテナ状態も永久に非 focused になる。
        focus_authority: Some(true),
        items,
    })
}

/// 項目 1 つを支援技術向けの (状態ビット, 既定アクション) へ写す。
///
/// **既定アクションは実行できる項目にだけ付ける。** 無効項目にも付けると、共通プロバイダーの
/// `accDoDefaultAction` が「アクションがある」と見て呼び、[`do_default_action`] が弾いて
/// `E_FAIL` になる——「淡色（`UNAVAILABLE`）」「押せると公開する」「実際に押せる」の 3 つが
/// 別々の判断をしている状態になる。ここが 3 つの唯一の分岐点で、
/// `exposure_matches_invoke_availability` がその一致を固定している。
fn expose_item(
    item: &RenderItem,
    focused: bool,
    on_screen: bool,
    bar_visible: bool,
) -> (u32, Option<String>) {
    let state = bar::item_state(ItemStateInput {
        focusable: item.selectable(),
        focused,
        // モジュールコメント「フォーカスの扱い」。
        bar_focused: true,
        available: item.enabled,
        on_screen,
        bar_visible,
        ..Default::default()
    }) | if item.has_submenu {
        // 「開けるサブメニューがある」ことを言わないと、支援技術は → キーで展開できることを
        // 伝えられない。
        STATE_SYSTEM_HASPOPUP
    } else {
        0
    } | if item.checked {
        // 描画のチェックマーク（標準メニューの `MF_CHECKED`）と同じ意味。`TrackPopupMenu` なら
        // OS が公開していたもので、立てないとタグの付け外しなどの現状が読み上げられない。
        // 可否とは独立で、無効のまま立つこともある（外せない必須列, #836）。
        STATE_SYSTEM_CHECKED
    } else {
        0
    };
    let action = item.selectable().then(|| {
        if item.has_submenu {
            crate::fl!("acc-action-expand")
        } else {
            crate::fl!("acc-action-press")
        }
    });
    (state, action)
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
            // 読み上げに影響する状態＝可否とチェック。開いている間は変わらないが、`expose_item`
            // が公開する状態ビットの出どころと揃えておく。
            states: bar::digest(state.items.iter().map(|item| (item.enabled, item.checked))),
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Controls::STATE_SYSTEM_UNAVAILABLE;
    use windows::Win32::UI::WindowsAndMessaging::STATE_SYSTEM_FOCUSED;

    fn item(label: &str, enabled: bool, separator: bool, has_submenu: bool) -> RenderItem {
        RenderItem {
            label: label.to_string(),
            glyph: None,
            enabled,
            checked: false,
            separator,
            has_submenu,
        }
    }

    /// `add_check_item` でチェック済みにした項目。
    fn checked_item(label: &str, enabled: bool) -> RenderItem {
        RenderItem {
            checked: true,
            ..item(label, enabled, false, false)
        }
    }

    #[test]
    fn checked_items_expose_state_system_checked() {
        // 描画のチェックマークと同じ判断を支援技術へも出す（#2255）。立てないと、タグの
        // サブメニューで付与済みと未付与が同じ状態に読まれる。
        let (checked, checked_action) = expose_item(&checked_item("仕事", true), false, true, true);
        let (unchecked, unchecked_action) =
            expose_item(&item("仕事", true, false, false), false, true, true);
        assert_ne!(checked & STATE_SYSTEM_CHECKED, 0);
        assert_eq!(unchecked & STATE_SYSTEM_CHECKED, 0);
        // チェックは可否・既定アクションを汚さない（違うのは CHECKED の 1 ビットだけ）。
        assert_eq!(checked & !STATE_SYSTEM_CHECKED, unchecked);
        assert_eq!(checked_action, unchecked_action);

        // 無効のままチェック済み（外せない必須列）は両方を言う。
        let (locked, locked_action) = expose_item(&checked_item("名前", false), false, true, true);
        assert_ne!(locked & STATE_SYSTEM_CHECKED, 0);
        assert_ne!(locked & STATE_SYSTEM_UNAVAILABLE.0, 0);
        assert!(locked_action.is_none());
    }

    #[test]
    fn exposure_matches_invoke_availability() {
        // 「淡色にする（`UNAVAILABLE`）」「既定アクションを公開する」「実際に実行を受ける
        // （`do_default_action` の受理条件）」の 3 つが**同じ判断**であることを固定する。
        // ここがずれると、支援技術が「押せます」と読み上げて押した末に `E_FAIL` になる。
        for spec in [
            item("開く", true, false, false),
            item("貼り付け", false, false, false), // add_disabled_item
            item("", false, true, false),          // 区切り線
            item("パスのコピー", true, false, true), // サブメニュー
            checked_item("名前", false),           // 外せない必須列（#836）
        ] {
            let (state, action) = expose_item(&spec, false, true, true);
            assert_eq!(
                action.is_some(),
                spec.selectable(),
                "{}: 公開と実行可否",
                spec.label
            );
            assert_eq!(
                state & STATE_SYSTEM_UNAVAILABLE.0 == 0,
                spec.enabled,
                "{}: 淡色と実行可否",
                spec.label
            );
        }
    }

    #[test]
    fn the_focused_item_says_so_even_though_the_popup_has_no_win32_focus() {
        // ポップアップは `WS_EX_NOACTIVATE` で Win32 のフォーカスを取らない。それでも選択中の
        // 項目は `FOCUSED` を主張する（コンテナ側は `BarSnapshot::focus_authority` が担う）。
        let spec = item("開く", true, false, false);
        let (focused, _) = expose_item(&spec, true, true, true);
        let (idle, _) = expose_item(&spec, false, true, true);
        assert!(focused & STATE_SYSTEM_FOCUSED != 0);
        assert!(idle & STATE_SYSTEM_FOCUSED == 0);
    }

    #[test]
    fn items_scrolled_out_of_the_band_are_offscreen_not_invisible() {
        use windows::Win32::UI::Controls::{STATE_SYSTEM_INVISIBLE, STATE_SYSTEM_OFFSCREEN};
        // スクロールで隠れている項目は「操作すれば辿り着ける」＝ `OFFSCREEN`。メニューごと
        // 消えている `INVISIBLE` と混ぜると、支援技術が「もう無い」と伝えてしまう（#1222 の規約）。
        let spec = item("コマンド 40", true, false, false);
        let (hidden, _) = expose_item(&spec, false, false, true);
        assert!(hidden & STATE_SYSTEM_OFFSCREEN.0 != 0);
        assert!(hidden & STATE_SYSTEM_INVISIBLE.0 == 0);
    }
}
