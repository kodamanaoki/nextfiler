//! コマンドバー（#677）の項目を支援技術へ公開する（#1222）。
//!
//! COM の作法・child id の規約・WinEvent の送出は
//! [`accessibility::bar`](crate::presentation::accessibility::bar) が持つ。ここが担うのは
//! 「今どんなボタンが、どんな状態で並んでいるか」を数え上げることだけ。
//!
//! # child id は**宣言順**（配置順ではない）
//!
//! 帯の幅が足りないと後ろのボタンから落ちるため、実際に並べた配置（`layouts`）の添字は幅で
//! 動く。これを child id にすると、ウィンドウ幅を変えただけで支援技術のキャッシュが別のボタンを
//! 指す。そこで child id は実効構成の主ボタン列（`state.buttons`、#2604）の**宣言順 + 「…」**で
//! 固定し、配置との
//! 対応は [`layout_index_of`] / [`item_index_of`] が写す。両者は幅が足りているときしか
//! 一致しない（`overflow_index` が `buttons.len()` とずれるのと同じ理由）。

use super::state::CommandBarState;
use super::{CLASS_NAME, commands, event_handler};
use crate::presentation::accessibility::bar::{
    self, BarAccess, BarItem, BarSignature, BarSnapshot, ItemStateInput,
};
use windows::Win32::Foundation::{HWND, LRESULT, WPARAM};
use windows::Win32::UI::Accessibility::{
    ROLE_SYSTEM_BUTTONDROPDOWN, ROLE_SYSTEM_PUSHBUTTON, ROLE_SYSTEM_TOOLBAR,
};
use windows::Win32::UI::WindowsAndMessaging::{GWLP_USERDATA, GetWindowLongPtrW};

/// このバーの実装を共通プロバイダーへ渡す口。
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
};

/// 生きているコマンドバーの状態。既に無ければ `None`。
///
/// # Safety
///
/// UI スレッド単一・非再入の前提で、短いスコープでのみ使う。
unsafe fn live_state<'a>(hwnd: HWND) -> Option<&'a mut CommandBarState> {
    if !bar::is_class(hwnd, CLASS_NAME) {
        return None;
    }
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CommandBarState).as_mut() }
}

/// 宣言順の項目インデックスを、実際に並べた配置（`layouts`）の添字へ写す。
///
/// - 幅が足りずに落ちたボタンは配置を持たない（`None`）
/// - 「…」は宣言順では末尾だが、配置では**並べた主ボタンの次**に来る
/// - 1 個も並べられない幅では「…」も置かれない（`laid_out == 0`）
fn layout_index_of(
    item: usize,
    primary_count: usize,
    primary_shown: usize,
    laid_out: usize,
) -> Option<usize> {
    if laid_out == 0 {
        return None;
    }
    if item == primary_count {
        return Some(primary_shown);
    }
    (item < primary_shown).then_some(item)
}

/// [`layout_index_of`] の逆。配置の添字を宣言順の項目インデックスへ戻す。
///
/// hover / 押下 / フォーカスはすべて配置の添字で持たれているため、通知（child id）へ載せる
/// 前にこれで戻す。
fn item_index_of(layout: usize, primary_count: usize, primary_shown: usize) -> Option<usize> {
    if layout == primary_shown {
        Some(primary_count)
    } else if layout < primary_shown {
        Some(layout)
    } else {
        None
    }
}

/// 宣言順 `index` の項目の読み上げ名。
///
/// ツールチップ（`tooltip_text`）と同じく [`commands::label`] から引くが、ショートカットは
/// 併記しない（読み上げでは `accKeyboardShortcut` が別に扱う領分）。並びは帯が実際に持つ
/// ボタン列（`[command_bar]` を反映した実効構成、#2604）。
fn item_name(state: &CommandBarState, index: usize) -> String {
    if index == state.buttons.len() {
        return crate::fl!("cmd-overflow");
    }
    state
        .buttons
        .get(index)
        .map(|b| commands::label(b.id))
        .unwrap_or_default()
}

/// 現在並んでいるボタンを数え上げる。
fn snapshot(hwnd: HWND) -> Option<BarSnapshot> {
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let primary_count = state.buttons.len();
    let laid_out = state.layouts.len();
    let action = crate::fl!("acc-action-press");

    let items = (0..=primary_count)
        .map(|index| {
            let layout = layout_index_of(index, primary_count, state.primary_shown, laid_out);
            let enabled = if index == primary_count {
                state.overflow.enabled
            } else {
                state.buttons[index].enabled
            };
            // 配置を持たない（幅で落ちた）ボタンは、どこからも実行できない。「…」の
            // オーバーフローメニューに載るのは実効構成の `overflow` 列で、
            // 落ちた主ボタンはそこに含まれない。「押せます」と言わないほうが害が小さい。
            let available = enabled && layout.is_some();
            BarItem {
                name: item_name(state, index),
                role: if index == primary_count {
                    ROLE_SYSTEM_BUTTONDROPDOWN
                } else {
                    ROLE_SYSTEM_PUSHBUTTON
                },
                state: bar::item_state(ItemStateInput {
                    focusable: true,
                    // `focused` / `pressed` は配置の添字で持たれている。配置を持たない項目と
                    // 「どれも押されていない（None）」を取り違えないよう、先に存在を確かめる。
                    focused: layout.is_some() && state.focused == layout,
                    bar_focused,
                    available,
                    pressed: layout.is_some() && state.pressed == layout,
                    on_screen: layout.is_some(),
                    bar_visible,
                    ..Default::default()
                }),
                // 配置は `get` で引く。`layout_index_of` が返す添字の妥当性は
                // 「`layouts.len() == primary_shown + 1`」という `recompute_layout` の不変条件に
                // 依存しており、添字アクセスだとそこが崩れた瞬間に支援技術の問い合わせで
                // パニックする（＝アプリが落ちる）。
                rect: layout.and_then(|l| state.layouts.get(l)).map(|l| l.rect),
                action: available.then(|| action.clone()),
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_TOOLBAR,
        extra_state: 0,
        // フォーカスは Win32 のもの（クリックで受け取る帯）。
        focus_authority: None,
        items,
    })
}

/// 宣言順 `index` のボタンを押す。
fn do_default_action(hwnd: HWND, index: usize) -> bool {
    let activation = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return false;
        };
        let Some(layout) = layout_index_of(
            index,
            state.buttons.len(),
            state.primary_shown,
            state.layouts.len(),
        ) else {
            return false;
        };
        unsafe { event_handler::activation_for(state, hwnd, layout) }
    };
    // 借用を手放してから実行する（実行は親へ同期送信し、親はこのバーを読み返す）。
    match activation {
        Some(activation) => {
            unsafe { event_handler::perform(hwnd, activation) };
            true
        }
        None => false,
    }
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
        let primary_count = state.buttons.len();
        let current = BarSignature {
            // 版数の目的は「child id の指す先が変わったか」なので、名前ではなく**コマンド id**の
            // 並びで見る。名前で見ると、この関数は毎メッセージ呼ばれる（＝マウスを動かすたびに
            // ボタンの数だけ Fluent を引く）うえ、言語切替という child id の対応を変えない事象で
            // REORDER が飛ぶ。
            structure: bar::digest(
                state
                    .buttons
                    .iter()
                    .chain(std::iter::once(&state.overflow))
                    .map(|b| b.id),
            ),
            // ボタンは選択に応じて可否が入れ替わる。名前も並びも変わらないので、これを
            // 見ていないと支援技術が古い可否を保持したままになる。
            states: bar::digest(
                state
                    .buttons
                    .iter()
                    .map(|b| b.enabled)
                    .chain(std::iter::once(state.overflow.enabled)),
            ),
            // 主ボタン + 「…」。可否が変わったときの通知先。
            item_count: primary_count + 1,
            focused: state
                .focused
                .and_then(|l| item_index_of(l, primary_count, state.primary_shown)),
            // ボタンに選択の概念は無い。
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

    /// 主ボタン 5 個 + 「…」で、全部並んでいる状態。
    const PRIMARY: usize = 5;

    #[test]
    fn every_button_maps_to_its_own_slot_when_everything_fits() {
        for item in 0..PRIMARY {
            assert_eq!(
                layout_index_of(item, PRIMARY, PRIMARY, PRIMARY + 1),
                Some(item)
            );
        }
        // 「…」は宣言順の末尾で、配置でも末尾。
        assert_eq!(
            layout_index_of(PRIMARY, PRIMARY, PRIMARY, PRIMARY + 1),
            Some(PRIMARY)
        );
    }

    #[test]
    fn dropped_buttons_have_no_slot_but_the_overflow_moves_up() {
        // 幅が足りず 3 個しか並んでいない（配置は 3 + 「…」= 4）。
        let shown = 3;
        let laid_out = shown + 1;
        assert_eq!(layout_index_of(2, PRIMARY, shown, laid_out), Some(2));
        assert_eq!(
            layout_index_of(3, PRIMARY, shown, laid_out),
            None,
            "落ちたボタンは配置を持たない"
        );
        assert_eq!(layout_index_of(4, PRIMARY, shown, laid_out), None);
        // 「…」は宣言順では 5 番目だが、配置では 3 番目に繰り上がる。ここを
        // `buttons.len()` で引くと別のボタンを押してしまう。
        assert_eq!(
            layout_index_of(PRIMARY, PRIMARY, shown, laid_out),
            Some(shown)
        );
    }

    #[test]
    fn nothing_is_reachable_when_the_bar_is_too_narrow_to_lay_out_anything() {
        // 主ボタンが 1 個も入らない幅では「…」も置かない（`recompute_layout` の早期 return）。
        for item in 0..=PRIMARY {
            assert_eq!(layout_index_of(item, PRIMARY, 0, 0), None, "item {item}");
        }
    }

    #[test]
    fn slot_and_item_index_round_trip() {
        for shown in 0..=PRIMARY {
            let laid_out = shown + 1;
            for item in 0..=PRIMARY {
                if let Some(layout) = layout_index_of(item, PRIMARY, shown, laid_out) {
                    assert_eq!(
                        item_index_of(layout, PRIMARY, shown),
                        Some(item),
                        "shown={shown} item={item}"
                    );
                }
            }
        }
    }

    #[test]
    fn slots_beyond_the_overflow_map_back_to_nothing() {
        // 配置は「主ボタン shown 個 + 「…」」しかない。それより後ろの添字は項目を持たない。
        assert_eq!(item_index_of(4, PRIMARY, 3), None);
    }
}
