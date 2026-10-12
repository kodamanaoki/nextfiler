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

/// このバーの実装を共通プロバイダーへ渡す口。
const ACCESS: BarAccess = BarAccess {
    snapshot,
    invoke: do_default_action,
    focus_item: None,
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

/// `rect` が `band` に少しでも掛かっているか。
///
/// 幅圧縮（#1255）の下限でも収まらない枚数では、窓の外のタブは配置だけ作られて画面に出ない
/// （#1257 の横スクロールで送れば出てくる）。矩形の有無ではなく重なりで判定しないと、
/// 見えないタブを「見えている」と報告してしまう。
fn intersects(band: RECT, rect: RECT) -> bool {
    rect.left < band.right
        && rect.right > band.left
        && rect.top < band.bottom
        && rect.bottom > band.top
}

/// タブが**実際に描かれる**範囲（クライアント矩形 ∩ 窓, #1257）。
///
/// 帯の付属物（+ ボタン・シェブロン）は窓の外に居るので、そちらの可視はクライアント矩形で
/// 見る。タブをクライアント矩形で見てはいけない — 左へ送ってシェブロンの裏側へ回ったタブは
/// クライアント矩形には掛かっているが、描画は窓でクリップされるので**見えていない**。
fn visible_band(hwnd: HWND) -> (RECT, RECT) {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let band = match unsafe { live_state(hwnd) } {
        Some(state) => RECT {
            left: client.left.max(state.geometry.viewport_left),
            right: client.right.min(state.geometry.viewport_right),
            ..client
        },
        None => client,
    };
    (client, band)
}

/// タブの矩形を窓で切り取る（#1257）。
///
/// 支援技術へ渡す矩形は**描画・マウスのヒットテストと同じ境界**にする。切り取らずに渡すと、
/// 共通プロバイダーの `accHitTest` は項目を先頭から走査する（タブが付属物より前に並ぶ）ため、
/// シェブロンの裏へ一部だけ残ったタブがシェブロンより先にヒットし、`accLocation` も付属物の
/// 下まで広がった境界を報告する。
///
/// 窓に掛からないタブは幅 0 になり、`PtInRect` に勝てなくなる。`rect: None` にはしない —
/// 共通プロバイダーの `accLocation` は `None` をバー全体へフォールバックさせるので、かえって
/// 大きく嘘をつく。
fn clip_to_band(rect: RECT, band: RECT) -> RECT {
    // 帯より窓が広い/反転した並びでも `clamp` が panic しないよう先に畳む。
    let (band_left, band_right) = (band.left, band.right.max(band.left));
    let (band_top, band_bottom) = (band.top, band.bottom.max(band.top));
    let left = rect.left.clamp(band_left, band_right);
    let top = rect.top.clamp(band_top, band_bottom);
    RECT {
        left,
        top,
        right: rect.right.clamp(band_left, band_right).max(left),
        bottom: rect.bottom.clamp(band_top, band_bottom).max(top),
    }
}

/// タブの可視と、端に着いたシェブロンの可否を並べたもの。
///
/// [`snapshot`] が報告する `OFFSCREEN` / `UNAVAILABLE` と、変化通知の版数
/// （[`BarSignature::states`]）を**同じ導出から**作るために切り出してある。矩形そのものを
/// 版数に混ぜると、送っていないただのリサイズでも状態変化として流れてしまう。
fn item_states(state: &TabState, band: RECT) -> (Vec<bool>, [bool; 2]) {
    let on_screen = state
        .layouts
        .iter()
        .map(|l| intersects(band, l.tab_rect))
        .collect();
    let chevrons = [
        scroll::can_scroll(&state.geometry, state.scroll_x, ScrollDir::Left),
        scroll::can_scroll(&state.geometry, state.scroll_x, ScrollDir::Right),
    ];
    (on_screen, chevrons)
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

/// タブの支援技術向け表示名。色が付いていれば `"{caption}, {色名}"`（#1437）。
///
/// 変化検知の digest は同じ材料（キャプションと色, [`tab_digest_key`]）を畳む——色だけを
/// 変えてもキャプション文字列自体は変わらないため、キャプションだけを畳むと色の変化で
/// `EVENT_OBJECT_REORDER` が飛ばず、支援技術が古い色名を握り続ける。
fn tab_display_name(item: &super::state::TabItem) -> String {
    match item.color {
        Some(color) => format!(
            "{}, {}",
            item.caption,
            crate::infrastructure::i18n::tr(color.label_key())
        ),
        None => item.caption.clone(),
    }
}

/// タブ 1 枚ぶんの digest の材料（#1437）。[`tab_display_name`] を組まずに**その材料**を
/// 畳むのは、`notify_changes` が毎メッセージ後に走るため——名前を組むと色付きのタブごとに
/// 文字列の確保と Fluent の検索が `WM_MOUSEMOVE` のたびに走る。
fn tab_digest_key(item: &super::state::TabItem) -> (&str, Option<crate::domain::tag::TagColor>) {
    (item.caption.as_str(), item.color)
}

/// 公開する child の並びの版数（[`BarSignature::structure`]）。並びの材料に、言語切替の版数
/// （[`TabState::locale_epoch`](super::state::TabState::locale_epoch)）を混ぜる——色名は
/// 今のロケールで訳されるので、言語だけが変わっても名前は変わる（#1437）。
fn structure_digest(state: &super::state::TabState, actions: &[ItemAction]) -> u64 {
    let items = bar::digest(actions.iter().map(|action| match action {
        ItemAction::SelectTab(i) => tab_digest_key(&state.items[*i]),
        // キャプションと衝突しないよう、付属物には識別子を割り当てる。
        ItemAction::NewTab => ("\u{0}new-tab", None),
        ItemAction::Scroll(ScrollDir::Left) => ("\u{0}scroll-left", None),
        ItemAction::Scroll(ScrollDir::Right) => ("\u{0}scroll-right", None),
    }));
    bar::digest([items, u64::from(state.locale_epoch.get())].into_iter())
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
    let (client, band) = visible_band(hwnd);
    let state = unsafe { live_state(hwnd) }?;
    let bar_focused = bar::has_focus(hwnd);
    let bar_visible = bar::is_visible(hwnd);
    let (on_screen, chevron_enabled) = item_states(state, band);
    let switch = crate::fl!("acc-action-switch");
    let press = crate::fl!("acc-action-press");

    let items = item_actions(state.items.len(), state.geometry.overflow)
        .into_iter()
        .map(|action| match action {
            ItemAction::SelectTab(index) => {
                // 描画と同じ境界で公開する（窓の外にはみ出した部分は渡さない）。
                let rect = state
                    .layouts
                    .get(index)
                    .map(|l| clip_to_band(l.tab_rect, band));
                let selected = state.selected_index == Some(index);
                BarItem {
                    name: tab_display_name(&state.items[index]),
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
                        on_screen: on_screen.get(index).copied().unwrap_or(false),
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
                let enabled = chevron_enabled[usize::from(dir == ScrollDir::Right)];
                BarItem {
                    name: match dir {
                        ScrollDir::Left => crate::fl!("acc-name-tab-scroll-left"),
                        ScrollDir::Right => crate::fl!("acc-name-tab-scroll-right"),
                    },
                    role: ROLE_SYSTEM_PUSHBUTTON,
                    state: bar::item_state(ItemStateInput {
                        focusable: true,
                        bar_focused,
                        available: enabled,
                        pressed: state.pressed_scroll == Some(dir),
                        on_screen: intersects(client, rect),
                        bar_visible,
                        ..Default::default()
                    }),
                    rect: Some(rect),
                    // 端に着いたら既定アクションごと落とす。共通プロバイダーは
                    // 「アクションを持たない項目＝無効なボタン」として `accDoDefaultAction` を
                    // `S_FALSE` で断る。`UNAVAILABLE` と言いながら押せるアクションを見せると、
                    // 支援技術からは「成功したのに何も起きない」状態になる。
                    action: enabled.then(|| press.clone()),
                }
            }
        })
        .collect();

    Some(BarSnapshot {
        role: ROLE_SYSTEM_PAGETABLIST,
        extra_state: 0,
        // フォーカスは Win32 のもの（クリックで受け取る帯）。
        focus_authority: None,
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
                // 端に着いていたら**失敗**を返す。`snapshot` 側で既定アクションごと落として
                // あるので通常はここへ届かないが、成否を可否と同じ 1 つの条件から出しておく
                // （「成功したのに何も起きない」が起きえない形にする）。
                if !scroll::can_scroll(&state.geometry, state.scroll_x, *dir) {
                    return false;
                }
                let delta = scroll::step_delta(&state.layouts, &state.geometry, *dir);
                let moved = scroll::set_scroll(state, state.scroll_x + delta);
                if moved {
                    unsafe {
                        let _ =
                            windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return moved;
            }
            Some(ItemAction::NewTab) => {
                crate::presentation::windows::main_window::app_message::AppMessage::NewTab {
                    pane_index: event_handler::pane_index_of(hwnd),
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
    let (_, band) = visible_band(hwnd);
    let events = {
        let Some(state) = (unsafe { live_state(hwnd) }) else {
            return;
        };
        let (on_screen, chevron_enabled) = item_states(state, band);
        let actions = item_actions(state.items.len(), state.geometry.overflow);
        let current = BarSignature {
            // **公開する child の並びそのもの**を版数にする。キャプションだけだと、溢れの
            // 有無でシェブロン 2 件が出入りしても値が変わらず（#1257）、`EVENT_OBJECT_REORDER`
            // が飛ばないまま支援技術が古い child id 列を握り続ける。
            structure: structure_digest(state, &actions),
            // タブに可否の概念は無い（常に切り替えられる）。+ ボタン（#679）も常に押せる。
            // 変わるのは横スクロール（#1257）まわり — 端に着いたシェブロンの可否と、送りで
            // 出入りするタブの可視。**報告する値そのもの**を版数にするので、ただのリサイズや
            // 幅圧縮では流れず、見え方が実際に変わったときだけ通知が出る。
            states: bar::digest(on_screen.into_iter().chain(chevron_enabled)),
            // 付属物のぶんだけ多い。スナップショットの件数と食い違うと、可否変化の通知が
            // 末尾の child id へ届かなくなる。
            item_count: actions.len(),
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

    /// タブの可視は**クライアント矩形ではなく窓**で決まる（#1257）。
    ///
    /// 左へ送ってシェブロンの裏側へ回ったタブはクライアント矩形には掛かっているが、描画は
    /// 窓でクリップされるので見えていない。クライアント矩形で判定すると、支援技術には
    /// 「見えている」と報告しながら画面には出ていない状態になる。
    #[test]
    fn a_tab_hidden_behind_the_chevron_is_reported_offscreen() {
        let client = rect(0, 200);
        // 帯 [0,200) に対し、シェブロンぶんを除いた窓が [45,160)。
        let band = RECT {
            left: 45,
            right: 160,
            ..client
        };
        // 左シェブロンの裏側にだけ掛かっているタブ。
        assert!(intersects(client, rect(-45, 45)), "帯には掛かっている");
        assert!(!intersects(band, rect(-45, 45)), "窓には出ていない");
        // 右シェブロン側も同じ。
        assert!(intersects(client, rect(160, 250)));
        assert!(!intersects(band, rect(160, 250)));
        // 窓に 1px でも掛かっていれば見えている。
        assert!(intersects(band, rect(-45, 46)));
        assert!(intersects(band, rect(159, 250)));
    }

    fn tab_item(
        caption: &str,
        color: Option<crate::domain::tag::TagColor>,
    ) -> super::super::state::TabItem {
        super::super::state::TabItem {
            caption: caption.to_string(),
            icon: None,
            loading: false,
            locked: false,
            color,
        }
    }

    /// 色付きタブの支援技術向け名前には色名が含まれる（#1437）。
    #[test]
    fn colored_tab_name_includes_the_color_name() {
        let item = tab_item("Work", Some(crate::domain::tag::TagColor::Red));
        let name = tab_display_name(&item);
        assert!(name.starts_with("Work"));
        assert_ne!(name, "Work", "色名が付いていない: {name}");
    }

    /// 無色のタブは従来どおりキャプションそのまま。
    #[test]
    fn uncolored_tab_name_is_just_the_caption() {
        let item = tab_item("Work", None);
        assert_eq!(tab_display_name(&item), "Work");
    }

    /// 色だけを変えても、通知の構造版数（digest）は変わる必要がある——さもないと
    /// `EVENT_OBJECT_REORDER` が飛ばず、支援技術が古い色名を握り続ける。
    #[test]
    fn digest_changes_when_only_the_color_changes() {
        let plain = tab_item("Work", None);
        let blue = tab_item("Work", Some(crate::domain::tag::TagColor::Blue));
        let uncolored = bar::digest(std::iter::once(tab_digest_key(&plain)));
        let colored = bar::digest(std::iter::once(tab_digest_key(&blue)));
        assert_ne!(uncolored, colored);
    }

    /// 言語切替（`apply_accessible_name` が版数を進める）だけでも並びの版数は変わる——色名は
    /// 今のロケールで訳すので、キャプションも色も同じまま名前が変わる（#1437 PR レビュー P2）。
    #[test]
    fn structure_digest_changes_when_only_the_locale_epoch_advances() {
        let state = super::super::state::TabState {
            items: vec![tab_item("Work", Some(crate::domain::tag::TagColor::Blue))],
            ..Default::default()
        };
        let actions = item_actions(state.items.len(), false);
        let before = structure_digest(&state, &actions);
        assert_eq!(
            before,
            structure_digest(&state, &actions),
            "同じ入力なら同じ版数"
        );
        state.locale_epoch.set(state.locale_epoch.get() + 1);
        assert_ne!(before, structure_digest(&state, &actions));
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

    /// 支援技術へ渡す矩形は窓で切り取る（#1257, PR#1265 レビュー指摘）。
    ///
    /// 共通プロバイダーの `accHitTest` は項目を**先頭から**走査し、タブは付属物より前に並ぶ。
    /// 切り取らずに渡すと、シェブロンの裏へ一部だけ残ったタブがシェブロンより先にヒットする。
    #[test]
    fn the_rect_handed_to_assistive_tech_stops_at_the_viewport() {
        let band = RECT {
            left: 45,
            top: 0,
            right: 160,
            bottom: 30,
        };

        // まるごと窓の中なら素通し。
        assert_eq!(clip_to_band(rect(60, 140), band), rect(60, 140));

        // 左右に食み出したぶんは落とす。
        assert_eq!(clip_to_band(rect(-20, 90), band), rect(45, 90));
        assert_eq!(clip_to_band(rect(120, 250), band), rect(120, 160));

        // 窓に掛からないタブは幅 0 ＝ `PtInRect` に勝てない（`None` にするとプロバイダーが
        // バー全体へフォールバックしてしまうので、潰した矩形を渡す）。
        let hidden = clip_to_band(rect(-120, -20), band);
        assert_eq!(hidden.right - hidden.left, 0);
        assert!(hidden.left >= band.left && hidden.right <= band.right);
        let hidden = clip_to_band(rect(200, 300), band);
        assert_eq!(hidden.right - hidden.left, 0);

        // 窓が潰れていても矩形は反転しない（`clamp` の panic 条件でもある）。
        let empty = RECT {
            left: 60,
            right: 40,
            ..band
        };
        let clipped = clip_to_band(rect(0, 100), empty);
        assert!(clipped.left <= clipped.right && clipped.top <= clipped.bottom);
    }

    /// 溢れの有無で公開する child の並びが変われば `structure` も変わる（#1257, PR#1265）。
    ///
    /// キャプションだけの版数だと、シェブロン 2 件の出入りで `EVENT_OBJECT_REORDER` が飛ばず、
    /// 支援技術が古い child id 列を握り続ける。
    #[test]
    fn the_structure_signature_notices_the_chevrons_coming_and_going() {
        let captions = ["A", "B", "C"];
        let structure =
            |overflow: bool| {
                bar::digest(item_actions(captions.len(), overflow).iter().map(
                    |action| match action {
                        ItemAction::SelectTab(i) => captions[*i],
                        ItemAction::NewTab => "\u{0}new-tab",
                        ItemAction::Scroll(ScrollDir::Left) => "\u{0}scroll-left",
                        ItemAction::Scroll(ScrollDir::Right) => "\u{0}scroll-right",
                    },
                ))
            };
        assert_ne!(
            structure(true),
            structure(false),
            "シェブロンが出入りしても版数が同じ ＝ reorder が飛ばない"
        );
    }

    #[test]
    fn an_empty_bar_shows_nothing() {
        // resize 前はクライアント幅が 0 になりうる。そのとき全タブが画面外。
        let client = rect(0, 0);
        assert!(!intersects(client, rect(0, 100)));
    }
}
