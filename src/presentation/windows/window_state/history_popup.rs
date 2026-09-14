//! ナビゲーション履歴の一覧ポップアップ（#1389）。
//!
//! `Alt+↓`（[`binding`](crate::presentation::keyboard::binding)）とコマンドパレットから開き、
//! アクティブペインのアクティブタブが持つ履歴スタック（`Navigator::get_history`）を新しい順
//! （stack index の降順）で並べる。選ぶと `NavKind::Jump` でその地点へ移動する
//! （[`NavigationController::navigate_go_history`]）。
//!
//! # 並びの規則
//!
//! - 現在位置（`Navigator::get_history` の 2 つめの値）はチェック付きの無効項目として出す
//!   （選んでも何も起きないので押せなくする）。番号は付けない。
//! - それ以外の行は上から 0 始まりで番号を振る（[`numbered_label`] が先頭 9 件にだけ数字キーの
//!   アクセラレータを付ける。9 件目以降も番号は数え続けるが、キーは効かない——`numbered_label`
//!   の仕様どおり）。
//! - 現在位置の前後それぞれ [`LIMIT`] 件で打ち切る。大きな履歴を全部並べると開くたびに一覧が
//!   長大になり、目的の行を探しにくくなるため。打ち切った件数は無効項目として明示する
//!   （黙って削ると「これで全部」と誤読させる）。
//!
//! # 借用の区間割り（#1725）
//!
//! [`open`] を呼ぶコマンドハンドラーは `&mut WindowState` を握っている最中なので、ここでは
//! 開かない——[`AppMessage::ShowPopupMenu`](crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu)
//! を投函し、[`popup_host::with_state`] がメニューのモーダルループを跨いで借用を「開く前 /
//! メニュー中 / 閉じた後」の 3 区間へ割る。

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::application::roles_updater::ViewId;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::windows::window_state::NavigationController;
use windows::Win32::Foundation::HWND;

/// 現在位置の前後それぞれに許す最大件数。
pub const LIMIT: usize = 30;

/// ポップアップに出す行 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRow {
    /// `Navigator::get_history` の stack におけるインデックス。
    pub stack_index: usize,
    /// 現在位置か。
    pub is_current: bool,
    /// 現在行以外に上から振る番号（`numbered_label` の index）。現在行は `None`。
    pub number: Option<usize>,
}

/// [`HistoryRow`] の並びと、打ち切った件数。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HistoryRows {
    /// 新しい順（stack index の降順）。
    pub rows: Vec<HistoryRow>,
    /// 現在位置より先（進む方向）で打ち切った件数。
    pub dropped_forward: usize,
    /// 現在位置より前（戻る方向）で打ち切った件数。
    pub dropped_back: usize,
}

impl HistoryRows {
    /// stack の長さと現在位置だけから並びを組む（パスの中身は並びに関係ないので渡さない）。
    pub fn build(len: usize, current: usize, limit: usize) -> Self {
        if len == 0 {
            return Self::default();
        }
        let hi = (current + limit).min(len - 1);
        let lo = current.saturating_sub(limit);
        let dropped_forward = len - 1 - hi;
        let dropped_back = lo;

        let mut rows = Vec::with_capacity(hi - lo + 1);
        let mut number = 0usize;
        for stack_index in (lo..=hi).rev() {
            let is_current = stack_index == current;
            let number = if is_current {
                None
            } else {
                let n = number;
                number += 1;
                Some(n)
            };
            rows.push(HistoryRow {
                stack_index,
                is_current,
                number,
            });
        }

        Self {
            rows,
            dropped_forward,
            dropped_back,
        }
    }
}

/// 開いた時点の「どのタブの、どの履歴項目か」。閉じた後の照合に使う（PR#2083 レビュー P2）。
///
/// メニューを開いている間（[`popup_host::with_state`] の区間 2）は `AppMessage` が再入し、
/// **進行中の列挙が初回バッチで `begin_navigation` を呼んで履歴を確定する**。別フォルダーへの
/// Push が in-flight のままポップアップを開くと、表示後にその Push が forward 側を切り捨てて
/// 新しい項目を積むので、行に埋め込んだ `stack_index` は更新後のスタックでは別のパス（または
/// 範囲外）を指す。タブが閉じられて（#1991）アクティブタブが入れ替わることもある。
///
/// だから **index だけを持ち越さず、パスとタブの同一性も一緒に運び、選択後に引き直した履歴と
/// 突き合わせる**（[`entry_still_matches`]）。合わなければ何もしない——表示した行と違う場所へ
/// 移るより、取りやめるほうが正しい。
struct Shown {
    /// 開いたときのアクティブペイン。
    pane_index: usize,
    /// 開いたときのアクティブタブの同一性（表示 index は並び替えで動く）。
    view_id: ViewId,
    /// 並べた行の `(stack_index, そのときのパス)`。現在行は選べないので含めない。
    entries: Vec<(usize, VirtualPath)>,
}

/// 開いたときに `stack_index` に居たパスが、今も同じ位置に居るか。
///
/// パスの一致だけでなく位置も見るのは、ジャンプの意味論が「その index へ index を動かす」
/// ことだから——同じパスが別の位置に移っていたら、それは表示した行とは別の履歴項目である。
fn entry_still_matches(stack: &[VirtualPath], stack_index: usize, shown: &VirtualPath) -> bool {
    stack.get(stack_index) == Some(shown)
}

/// ナビゲーション履歴の一覧ポップアップを開く（#1389）。
///
/// # Safety
///
/// UI スレッドから呼ぶこと。`window` はメインウィンドウであること。
pub unsafe fn open(window: HWND) {
    unsafe {
        popup_host::with_state(
            window,
            |state| build(state, window),
            |state, cmd, shown| {
                if cmd > 0 {
                    jump_if_unchanged(state, window, cmd - 1, &shown);
                }
                || {}
            },
        );
    }
}

/// 選ばれた行へ移動する（区間 3。#1725）。開いたときの [`Shown`] と、今の履歴を突き合わせて
/// 一致したときだけジャンプする（理由は [`Shown`] の doc）。
fn jump_if_unchanged(state: &mut WindowState, window: HWND, stack_index: usize, shown: &Shown) {
    let Some((_, path)) = shown.entries.iter().find(|(i, _)| *i == stack_index) else {
        return;
    };
    let matches = state
        .ui
        .pane_manager
        .panes
        .get(shown.pane_index)
        .map(|pane| pane.active_tab())
        .is_some_and(|tab| {
            tab.view_id == shown.view_id
                && entry_still_matches(tab.navigator.get_history().0, stack_index, path)
        });
    if !matches {
        log::info!(
            "履歴の一覧: 選んだ項目（index {stack_index}, {path:?}）がポップアップを開いた後に動いたので移動を取りやめた"
        );
        return;
    }
    NavigationController::navigate_go_history(state, window, shown.pane_index, stack_index);
}

/// メニューを組む（区間 1。#1725）。
fn build(state: &mut WindowState, window: HWND) -> Option<PopupRequest<Shown>> {
    use crate::presentation::components::menu_builder::{
        MenuBuilder, MenuIconStyle, numbered_label,
    };
    use crate::presentation::components::popup_menu::MenuPopupStyle;
    use crate::presentation::glyph_icon::glyph;
    use crate::presentation::utils::display_path;

    let active_idx = state.ui.pane_manager.active_pane_index();
    let pane = state.ui.pane_manager.panes.get(active_idx)?;
    let tab = pane.active_tab();
    let (stack, current) = tab.navigator.get_history();
    let rows = HistoryRows::build(stack.len(), current, LIMIT);
    let shown = Shown {
        pane_index: active_idx,
        view_id: tab.view_id,
        entries: rows
            .rows
            .iter()
            .filter(|row| !row.is_current)
            .map(|row| (row.stack_index, stack[row.stack_index].clone()))
            .collect(),
    };
    let anchor = popup_host::active_list_anchor(state, window);

    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    if rows.dropped_forward > 0 {
        builder = builder
            .add_disabled_item(
                0,
                &crate::fl!("nav-history-truncated", count = rows.dropped_forward),
            )
            .add_separator();
    }

    for row in &rows.rows {
        let label = display_path(&stack[row.stack_index]);
        builder = if row.is_current {
            builder.add_check_item(0, &label.replace('&', "&&"), true, false)
        } else {
            builder.add_icon_item(
                row.stack_index + 1,
                &numbered_label(row.number.unwrap(), &label),
                glyph::FOLDER,
            )
        };
    }

    if rows.dropped_back > 0 {
        builder = builder.add_separator().add_disabled_item(
            0,
            &crate::fl!("nav-history-truncated", count = rows.dropped_back),
        );
    }

    Some(PopupRequest::new(builder, window, anchor).with_data(shown))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 新しい順に並び、現在行だけ番号を持たない（現在行の前後は前が進む方向・後が戻る方向）。
    #[test]
    fn rows_are_newest_first_with_current_marked_and_unnumbered() {
        let rows = HistoryRows::build(5, 2, 30);
        assert_eq!(
            rows.rows.iter().map(|r| r.stack_index).collect::<Vec<_>>(),
            vec![4, 3, 2, 1, 0]
        );
        for row in &rows.rows {
            assert_eq!(row.is_current, row.stack_index == 2);
        }
        assert_eq!(
            rows.rows.iter().map(|r| r.number).collect::<Vec<_>>(),
            vec![Some(0), Some(1), None, Some(2), Some(3)]
        );
        assert_eq!(rows.dropped_forward, 0);
        assert_eq!(rows.dropped_back, 0);
    }

    /// 現在位置の前後をそれぞれ `limit` 件で打ち切り、打ち切った件数を報告する。
    #[test]
    fn rows_are_truncated_per_side_and_dropped_counts_are_reported() {
        let rows = HistoryRows::build(100, 50, 3);
        assert_eq!(
            rows.rows.iter().map(|r| r.stack_index).collect::<Vec<_>>(),
            vec![53, 52, 51, 50, 49, 48, 47]
        );
        assert_eq!(rows.dropped_forward, 46);
        assert_eq!(rows.dropped_back, 47);

        // 現在位置が端に寄っているときは、寄っている側だけ 0 になる。
        let rows = HistoryRows::build(10, 9, 3);
        assert_eq!(rows.rows.first().unwrap().stack_index, 9);
        assert_eq!(rows.rows.last().unwrap().stack_index, 6);
        assert_eq!(rows.dropped_forward, 0);
        assert_eq!(rows.dropped_back, 6);

        // 履歴が 1 件だけなら、その 1 行だけで打ち切りは無い。
        let rows = HistoryRows::build(1, 0, 30);
        assert_eq!(rows.rows.len(), 1);
        assert!(rows.rows[0].is_current);
        assert_eq!(rows.dropped_forward, 0);
        assert_eq!(rows.dropped_back, 0);
    }

    /// 開いている間に in-flight の Push が確定してスタックが差し替わったら、表示した行の
    /// `stack_index` は別のパス（または範囲外）を指す。突き合わせはパスと位置の両方で行う
    /// （PR#2083 レビュー P2）。
    #[test]
    fn entry_matches_only_when_the_same_path_is_still_at_the_same_index() {
        let vp = |s: &str| VirtualPath::from_string(s);
        // 開いたときの [a, b, c]（index 2 が現在地）で、`&1 b`（index 1）を表示した。
        let shown = vp(r"C:\b");
        assert!(entry_still_matches(
            &[vp(r"C:\a"), vp(r"C:\b"), vp(r"C:\c")],
            1,
            &shown
        ));

        // in-flight だった `C:\d` への Push が index 0 で確定し、[a, d] になった。
        assert!(!entry_still_matches(&[vp(r"C:\a"), vp(r"C:\d")], 1, &shown));
        // 切り詰められて範囲外。
        assert!(!entry_still_matches(&[vp(r"C:\a")], 1, &shown));
        // 同じパスでも位置が違えば別の履歴項目。
        assert!(!entry_still_matches(&[vp(r"C:\b"), vp(r"C:\a")], 1, &shown));
    }
}
