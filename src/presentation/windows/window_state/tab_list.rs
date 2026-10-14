//! タブ一覧ポップアップ（絞り込み付きジャンプ、#1392）の純粋モデル。
//!
//! Omnibar のコマンドパレット（`OmnibarMode::Command`）と同じ器で、開いているタブ＋閉じた
//! タブ（#1343）を絞り込み可能な候補として並べる。Win32 に依存しない部分（一覧の組み立て・
//! 絞り込み・同一性からの引き直し）だけをここへ置き、開く・確定する側は
//! `OmnibarController::activate_tabs` / `on_tabs_query_changed` / `execute_selected_tab` が担う。
//!
//! 並び規則:
//!
//! 1. アクティブペインのタブを**最終アクティブ順**
//!    （[`Pane::activation_history_recent_first`]）。ただし**現在表示中のタブ（先頭）は
//!    載せない**（空のまま Enter で「直前のタブ」へ戻れるように）。活性化履歴に無いタブ
//!    （背景で開いた #1418 / 起動復元で畳まれた #1992）は、その後ろへ表示順で。
//! 2. 逆ペイン（2 ペインのとき）のタブを同じ規則で。ただし**表示中のタブも載せる**（先頭）。
//! 3. 閉じたタブの記録（[`PaneManager::closed_tabs`]）を**新しい順**。

use super::pane_manager::PaneManager;
use crate::application::roles_updater::ViewId;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::pane::{Pane, PaneId};
use crate::presentation::utils::display_path;
use std::collections::HashSet;

/// 行の「名前」と「パス」の区切り。コマンドパレットの `palette_label`（`機能名  —  コマンド名`）と
/// 同じ見た目に揃える。テストもこの定数で行を組み立てる。
pub const LABEL_SEPARATOR: &str = "  —  ";

/// 一覧の 1 行が指す先。**index ではなく同一性**で持つ（履歴一覧 #1389 の `Shown` と同じ理由:
/// モードを開いている間に #1991 の自動クローズでタブが消えると index はずれる）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabTarget {
    /// 開いているタブ。
    Open { pane_id: PaneId, view_id: ViewId },
    /// 閉じたタブの記録（`ClosedTabHistory` の `entries` 上の index と、確認用のパス）。
    Closed { index: usize, path: VirtualPath },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabRow {
    pub target: TabTarget,
    /// ドロップダウンに出す 1 行。
    pub label: String,
    /// 絞り込みの照合対象（名前）。ラベルから復元しないよう別に持つ。
    pub name: String,
    /// 絞り込みの照合対象（表示パス）。ラベルから復元しないよう別に持つ。
    pub path_display: String,
}

/// `pm` から一覧の行を並び規則どおりに組み立てる（モジュール doc の 1〜3）。
pub fn collect_rows(pm: &PaneManager) -> Vec<TabRow> {
    let pane_count = pm.panes.len();
    let active_pane_index = pm.active_pane_index();

    let mut rows = Vec::new();

    // アクティブペインを先に、続けて他のペイン（今のところ最大 1 つ）を並べる。
    let mut pane_order: Vec<usize> = vec![active_pane_index];
    pane_order.extend((0..pane_count).filter(|&i| i != active_pane_index));

    for pane_index in pane_order {
        let Some(pane) = pm.panes.get(pane_index) else {
            continue;
        };
        let is_active_pane = pane_index == active_pane_index;
        for tab_index in ordered_tab_indices(pane, is_active_pane) {
            let tab = &pane.tabs[tab_index];
            let name = pane.tab_caption(tab);
            let path_display = display_path(tab.navigator.get_current_path());
            let label = open_row_label(pane_count, pane_index, &name, &path_display);
            rows.push(TabRow {
                target: TabTarget::Open {
                    pane_id: pane.id,
                    view_id: tab.view_id,
                },
                label,
                name,
                path_display,
            });
        }
    }

    // 閉じたタブのカスタム名（#1437）は記録へ写さず、表示のたびに場所から引く（#2301）——
    // 閉じた後で名前を変えたり外したりしても、開き直した結果（場所ごとの装飾）と一致させるため。
    // 装飾は全ペインで共有なので、どのペインから引いても同じ。
    let caption_source = pm.panes.get(active_pane_index);
    for (index, closed) in pm.closed_tabs().iter_recent_first() {
        let path_display = display_path(&closed.path);
        let name = caption_source
            .and_then(|pane| pane.custom_caption(&closed.path))
            .unwrap_or_else(|| closed.name.clone());
        let label = format!(
            "{}: {}{LABEL_SEPARATOR}{}",
            crate::fl!("omnibar-tabs-closed"),
            name,
            path_display
        );
        rows.push(TabRow {
            target: TabTarget::Closed {
                index,
                path: closed.path.clone(),
            },
            label,
            name,
            path_display,
        });
    }

    rows
}

/// `pane` のタブを最終アクティブ順（新しい順）に並べ、活性化履歴に無いタブは表示順で後ろへ足す。
/// `drop_current` は現在表示中のタブ（`active_tab_index`）を落とすかどうか。
///
/// 現在表示中のタブは活性化履歴の先頭に居るのが通常だが、「先頭を落とす」ではなく**同一性で
/// 落とす**——履歴が畳まれた直後（#1992 の `restore_active_tab_index`）や、履歴を伴わずに
/// `active_tab_index` が動いた経路があっても、表示中のタブが行として現れないように。
fn ordered_tab_indices(pane: &Pane, drop_current: bool) -> Vec<usize> {
    let current = pane.active_tab_index();
    let mut seen = HashSet::new();
    let mut indices: Vec<usize> = Vec::new();
    if drop_current {
        seen.insert(current);
    }
    for view_id in pane.activation_history_recent_first() {
        if let Some(tab_index) = pane.tabs.iter().position(|tab| tab.view_id == view_id)
            && seen.insert(tab_index)
        {
            indices.push(tab_index);
        }
    }
    for tab_index in 0..pane.tabs.len() {
        if seen.insert(tab_index) {
            indices.push(tab_index);
        }
    }
    indices
}

/// 開いているタブ 1 行のラベル。1 ペイン時は接頭辞無し、2 ペイン時は左右の接頭辞を付ける。
fn open_row_label(pane_count: usize, pane_index: usize, name: &str, path_display: &str) -> String {
    if pane_count <= 1 {
        format!("{name}{LABEL_SEPARATOR}{path_display}")
    } else {
        let side = if pane_index == 0 {
            crate::fl!("omnibar-tabs-pane-left")
        } else {
            crate::fl!("omnibar-tabs-pane-right")
        };
        format!("{side}: {name}{LABEL_SEPARATOR}{path_display}")
    }
}

/// `query` で `rows` を絞り込む。空クエリは全行を順序どおり返す。名前とパスそれぞれに
/// [`crate::presentation::command_registry::fuzzy_score`] を掛け、大きい方をスコアにする。
/// どちらも `None` なら落とす。スコア降順の**安定ソート**（同点は元の順序を保つ）。
pub fn filter_rows(query: &str, rows: &[TabRow]) -> Vec<TabRow> {
    use crate::presentation::command_registry::fuzzy_score;

    let mut scored: Vec<(i32, TabRow)> = rows
        .iter()
        .filter_map(|row| {
            let name_score = fuzzy_score(query, &row.name);
            let path_score = fuzzy_score(query, &row.path_display);
            let score = match (name_score, path_score) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) | (None, Some(a)) => Some(a),
                (None, None) => None,
            }?;
            Some((score, row.clone()))
        })
        .collect();

    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, row)| row).collect()
}

/// `Open` の同一性（`pane_id` / `view_id`）から今の `(pane_index, tab_index)` を引き直す。
/// タブが既に閉じられているなど、無ければ `None`。
pub fn resolve_open(pm: &PaneManager, pane_id: PaneId, view_id: ViewId) -> Option<(usize, usize)> {
    pm.panes.iter().enumerate().find_map(|(pane_index, pane)| {
        if pane.id != pane_id {
            return None;
        }
        pane.tabs
            .iter()
            .position(|tab| tab.view_id == view_id)
            .map(|tab_index| (pane_index, tab_index))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, push_second_pane,
    };
    use std::path::PathBuf;

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
    }

    /// 一覧は「直前にアクティブだったタブ」が先頭で、現在表示中のタブ（先頭）は載らない。
    #[test]
    fn rows_start_with_the_previously_active_tab_and_omit_the_current_one() {
        let mut state = create_test_state();
        // タブ順: [C:\ (0), D:\one (1), D:\two (2)]。活性化して履歴を積む。
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\two"));
        state.ui.pane_manager.panes[0].switch_tab(1); // D:\one
        state.ui.pane_manager.panes[0].switch_tab(2); // D:\two（現在表示中）
        state.ui.pane_manager.panes[0].switch_tab(0); // C:\
        state.ui.pane_manager.panes[0].switch_tab(2); // D:\two（現在表示中、履歴末尾）

        let rows = collect_rows(&state.ui.pane_manager);

        let paths: Vec<String> = rows.iter().map(|r| r.path_display.clone()).collect();
        assert!(
            !paths.iter().any(|p| p.contains("two")),
            "現在表示中のタブ（D:\\two）は載らないべき: {paths:?}"
        );
        assert_eq!(
            rows[0].path_display,
            display_path(&vpath(r"C:\")),
            "活性化履歴 2 番目（直前にアクティブだった C:\\）が先頭であるべき: {paths:?}"
        );
    }

    /// カスタム名（#1437）が付いているタブは、一覧の `name` にフォルダー名ではなくそれが載る。
    #[test]
    fn rows_use_custom_label() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        let key = vpath(r"D:\one").to_canonical_url();
        state.ui.pane_manager.panes[0]
            .tab_decorations
            .set_label(&key, Some("My Tab".to_string()));

        let rows = collect_rows(&state.ui.pane_manager);

        assert!(
            rows.iter().any(|r| r.name == "My Tab"),
            "カスタム名が一覧の name へ反映されていない: {rows:?}"
        );
    }

    /// 活性化履歴に一度も載っていないタブ（背景で開いた等）は、履歴分の後ろへ表示順で並ぶ。
    #[test]
    fn tabs_never_activated_follow_in_display_order() {
        let mut state = create_test_state();
        // タブ順: [C:\ (0), D:\one (1), D:\two (2)]。1 と 2 は一度も activate しない。
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\two"));
        // アクティブは相変わらず index 0（C:\）。

        let rows = collect_rows(&state.ui.pane_manager);

        let paths: Vec<String> = rows.iter().map(|r| r.path_display.clone()).collect();
        assert_eq!(
            paths,
            vec![
                display_path(&vpath(r"D:\one")),
                display_path(&vpath(r"D:\two")),
            ],
            "現在表示中の C:\\ を除き、未活性化の 2 枚が表示順（1, 2）で並ぶべき: {paths:?}"
        );
    }

    /// 2 ペインのときは接頭辞が付き、逆ペインのタブ（表示中のタブが先頭）がアクティブペインの
    /// 後ろに続く。1 ペインのときは接頭辞が付かない。
    #[test]
    fn the_other_pane_follows_with_its_visible_tab_first() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();

        // 1 ペイン: 接頭辞は付かない。
        let rows_single = collect_rows(&state.ui.pane_manager);
        assert!(rows_single.is_empty(), "前提: 未活性化タブも無いので空");
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        let rows_single = collect_rows(&state.ui.pane_manager);
        assert_eq!(
            rows_single[0].label,
            format!("one{LABEL_SEPARATOR}{}", display_path(&vpath(r"D:\one"))),
            "1 ペイン時は接頭辞が付かないべき: {}",
            rows_single[0].label
        );

        // 2 ペインへ拡張。逆ペイン（1 番、表示中タブは C:\）へ 2 枚目を足す。
        push_second_pane(&mut state);
        state.ui.pane_manager.set_active_pane_index(0);
        state.ui.pane_manager.panes[1].add_tab(vpath(r"D:\two"));

        let rows = collect_rows(&state.ui.pane_manager);
        // アクティブペイン(0)分: D:\one の 1 行。続けて逆ペイン(1)分: 表示中の C:\ が先頭、
        // 続けて未活性化の D:\two。
        let other_pane_rows: Vec<&TabRow> = rows
            .iter()
            .filter(|r| matches!(&r.target, TabTarget::Open { pane_id, .. } if *pane_id == state.ui.pane_manager.panes[1].id))
            .collect();
        assert_eq!(other_pane_rows.len(), 2, "逆ペインの 2 枚とも載るべき");
        assert_eq!(
            other_pane_rows[0].path_display,
            display_path(&vpath(r"C:\")),
            "逆ペインの表示中タブ（C:\\）が先頭であるべき"
        );
        // 接頭辞の実値はロケール（`--lib` 全体ではローダーが初期化済み・単独では ID）に
        // 依るので、テスト側でも同じ `fl!` から引く。
        let expected = format!(
            "{}: {}{LABEL_SEPARATOR}{}",
            crate::fl!("omnibar-tabs-pane-right"),
            "C:\\",
            display_path(&vpath(r"C:\"))
        );
        assert_eq!(
            other_pane_rows[0].label, expected,
            "2 ペイン時は逆ペイン（1 番＝右）の接頭辞が付くべき"
        );
    }

    /// 閉じたタブの記録は末尾に、新しい順で並ぶ。ラベルは「閉じたタブ: 名前  —  パス」の形。
    #[test]
    fn closed_tabs_come_last_newest_first() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\two"));
        let hwnd = windows::Win32::Foundation::HWND(std::ptr::null_mut());
        // 別々に閉じる（D:\one を先に、D:\two を後で）。1 回の `close_tabs` へまとめて渡すと
        // 内部は index 降順（右から）で積むため、「後に閉じた方が先頭」という時系列の直感と
        // 一致しなくなる（`PaneManager::remove_pane` の doc を参照）。
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs(&mut state, hwnd, 0, &[1]);
        }
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs(&mut state, hwnd, 0, &[1]);
        }
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            2,
            "前提: 2 件記録"
        );

        let rows = collect_rows(&state.ui.pane_manager);
        let closed_rows: Vec<&TabRow> = rows
            .iter()
            .filter(|r| matches!(r.target, TabTarget::Closed { .. }))
            .collect();
        assert_eq!(closed_rows.len(), 2);
        assert!(
            closed_rows[0].path_display.contains("two"),
            "新しい順（後に閉じた D:\\two が先）であるべき: {}",
            closed_rows[0].path_display
        );
        let prefix = format!("{}: ", crate::fl!("omnibar-tabs-closed"));
        assert!(
            closed_rows[0].label.starts_with(&prefix),
            "閉じたタブの接頭辞 {prefix:?} が付くべき: {}",
            closed_rows[0].label
        );
        assert!(
            closed_rows[0].label.contains(LABEL_SEPARATOR),
            "名前とパスの区切りが揃っているべき: {}",
            closed_rows[0].label
        );
    }

    /// 閉じたタブの行も、場所に付いている**今の**カスタム名（#1437）をラベルと照合用の
    /// `name` の両方へ出す。閉じた後に名前を外せば、記録済みのフォルダー名へ戻る（#2301）。
    #[test]
    fn closed_tab_rows_use_the_current_custom_label() {
        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].add_tab(vpath(r"D:\one"));
        let key = vpath(r"D:\one").to_canonical_url();
        state.ui.pane_manager.panes[0]
            .tab_decorations
            .set_label(&key, Some("My Tab".to_string()));
        let hwnd = windows::Win32::Foundation::HWND(std::ptr::null_mut());
        unsafe {
            crate::presentation::keyboard::tab_ops::close_tabs(&mut state, hwnd, 0, &[1]);
        }
        assert_eq!(
            state.ui.pane_manager.closed_tabs().len(),
            1,
            "前提: 1 件記録"
        );

        let closed_row = |state: &crate::presentation::windows::window_state::WindowState| {
            collect_rows(&state.ui.pane_manager)
                .into_iter()
                .find(|r| matches!(r.target, TabTarget::Closed { .. }))
                .expect("閉じたタブの行があるべき")
        };

        let row = closed_row(&state);
        assert_eq!(row.name, "My Tab", "照合用の name がカスタム名であるべき");
        assert!(
            row.label.contains(&format!("My Tab{LABEL_SEPARATOR}")),
            "ラベルの名前部分がカスタム名であるべき: {}",
            row.label
        );

        state.ui.pane_manager.panes[0]
            .tab_decorations
            .set_label(&key, None);
        let row = closed_row(&state);
        assert_eq!(row.name, "one", "名前を外したらフォルダー名へ戻るべき");
        assert!(
            !row.label.contains("My Tab"),
            "外した名前がラベルに残らないべき: {}",
            row.label
        );
    }

    /// 絞り込みはパスだけへの一致も拾い、空クエリでは順序を変えない。
    #[test]
    fn filtering_matches_name_or_path_and_keeps_order_on_ties() {
        let rows = vec![
            TabRow {
                target: TabTarget::Open {
                    pane_id: PaneId(0),
                    view_id: ViewId(1),
                },
                label: "alpha  —  C:\\work\\alpha".to_string(),
                name: "alpha".to_string(),
                path_display: "C:\\work\\alpha".to_string(),
            },
            TabRow {
                target: TabTarget::Open {
                    pane_id: PaneId(0),
                    view_id: ViewId(2),
                },
                label: "readme  —  C:\\notes\\readme".to_string(),
                name: "readme".to_string(),
                path_display: "C:\\notes\\readme".to_string(),
            },
        ];

        // 空クエリ: 順序据え置き。
        let unfiltered = filter_rows("", &rows);
        assert_eq!(
            unfiltered
                .iter()
                .map(|r| r.name.clone())
                .collect::<Vec<_>>(),
            vec!["alpha".to_string(), "readme".to_string()],
        );

        // "notes" は 2 行目のパスにだけ一致する。
        let filtered = filter_rows("notes", &rows);
        assert_eq!(filtered.len(), 1, "パスだけに一致する行も拾うべき");
        assert_eq!(filtered[0].name, "readme");
    }

    /// タブがもう無い（閉じられた）同一性を渡すと `None`。
    #[test]
    fn resolve_open_returns_none_for_a_tab_that_is_gone() {
        let state = create_test_state();
        let gone = resolve_open(&state.ui.pane_manager, PaneId(999), ViewId(999));
        assert_eq!(gone, None);
    }
}
