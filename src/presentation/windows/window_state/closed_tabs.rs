//! 閉じたタブの記録（#1343）。
//!
//! 置き場所は [`super::pane_manager::PaneManager`]（ウィンドウ単位）で、ペインには持たせない
//! ——ペインが畳まれる（`set_dual_mode(false)` / 帯クリックで最後のタブを消して 1 枚になる）と
//! ペインごと消えてしまい、その直前まで開いていたタブが復元できなくなるため。

use super::tab::{SelectionRestore, Tab};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::pane::PaneId;

/// 保持する記録の上限。古いものから落ちる（#1343）。セッション内のみで config へは保存しない。
pub const CLOSED_TAB_HISTORY_LIMIT: usize = 20;

/// 閉じたタブ 1 枚の記録（#1343）。
///
/// 復元は #1993 のタブ複製が使う `TabSeed` → `NavigationController::open_path_in_new_tab` の
/// 仕組みをそのまま再利用する。ここへ持つのはその材料一式で、複製が引き継ぐ 3 つ（履歴・
/// 履歴上の現在位置・表示状態）に、復元先を決めるための `pane_id` / `tab_index` を足した形。
pub struct ClosedTab {
    /// 閉じたときそのタブが居たペインの同一性。復元先が同じペインなら元の位置へ戻す判断に使う。
    /// ペイン番号でないのは、左ペインの最後の 1 枚を閉じると右ペインが 0 番へ昇格し、
    /// 1 ペイン→2 ペインで作り直すと同じ番号を別物のペインが使うため（[`PaneId`] のドキュメント）。
    pub pane_id: PaneId,
    /// 閉じたときそのタブが居た表示 index。
    pub tab_index: usize,
    /// 閉じたときの場所。
    pub path: VirtualPath,
    /// 閉じたときのタブ名（[`Tab::get_name`](super::tab::Tab::get_name)＝フォルダー名）。タブ一覧
    /// ポップアップ（#1392）が復元前に一覧へ出す表示用で、`Tab` を再構築せずに済ませるためここへ写す。
    /// カスタム名（#1437）はここへ写さない——一覧が表示のたびに `path` から引き、これは
    /// 未登録のときの代わりにだけ使う（#2301）。
    pub name: String,
    /// 閉じたときのナビゲーション履歴（スタック）。
    pub history: Vec<VirtualPath>,
    /// 履歴スタック上の現在位置。`history[history_index]` は `path` と一致する。
    pub history_index: usize,
    /// 再列挙後に戻す表示状態（カーソル・マーク・スクロール位置）。
    pub selection: SelectionRestore,
}

impl ClosedTab {
    /// 閉じる**前**の `tab`（`pane_id` のペインの `tab_index` 番目）から記録を採る。
    pub fn capture(pane_id: PaneId, tab_index: usize, tab: &Tab) -> Self {
        let (history, history_index) = tab.navigator.get_history();
        Self {
            pane_id,
            tab_index,
            path: tab.navigator.get_current_path().clone(),
            name: tab.get_name(),
            history: history.to_vec(),
            history_index,
            selection: SelectionRestore::capture(tab),
        }
    }
}

/// 閉じたタブの LIFO 履歴（#1343）。直近に閉じたものから復元する。
#[derive(Default)]
pub struct ClosedTabHistory {
    entries: Vec<ClosedTab>,
}

impl ClosedTabHistory {
    /// 記録を 1 件積む。上限（[`CLOSED_TAB_HISTORY_LIMIT`]）を超えたら最古（先頭）を落とす。
    pub fn push(&mut self, tab: ClosedTab) {
        self.entries.push(tab);
        if self.entries.len() > CLOSED_TAB_HISTORY_LIMIT {
            self.entries.remove(0);
        }
    }

    /// 直近に閉じた記録を取り出す（LIFO）。
    pub fn pop(&mut self) -> Option<ClosedTab> {
        self.entries.pop()
    }

    /// 記録を**新しい順**（末尾から）で列挙する（タブ一覧ポップアップ #1392）。返す `usize` は
    /// `entries` 上の index——[`remove`](Self::remove) や
    /// [`PaneManager::remove_closed_tab`](super::pane_manager::PaneManager::remove_closed_tab)
    /// へそのまま渡せる。
    pub fn iter_recent_first(&self) -> impl Iterator<Item = (usize, &ClosedTab)> {
        self.entries.iter().enumerate().rev()
    }

    /// `index` 位置の記録を取り出す（タブ一覧ポップアップから直接指定して開き直す #1392）。
    /// 範囲外なら `None`。
    pub fn remove(&mut self, index: usize) -> Option<ClosedTab> {
        if index < self.entries.len() {
            Some(self.entries.remove(index))
        } else {
            None
        }
    }

    /// 全記録の `path` と `history` の各要素に `f` を当て、`Some` を返したものを置き換える
    /// （#2886）。`history_index` は変えない。接続のユーザーを付け替えたとき、閉じたタブの
    /// 復元先が旧ユーザーのまま残らないようにする。
    pub fn rewrite_paths(&mut self, mut f: impl FnMut(&VirtualPath) -> Option<VirtualPath>) {
        for entry in &mut self.entries {
            if let Some(new) = f(&entry.path) {
                entry.path = new;
            }
            for p in &mut entry.history {
                if let Some(new) = f(p) {
                    *p = new;
                }
            }
        }
    }

    /// 記録の件数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 記録が 1 件も無いか。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// テスト用の最小限の記録。`tab_index` だけを目印にして識別する。
    fn dummy(tab_index: usize) -> ClosedTab {
        ClosedTab {
            pane_id: PaneId(0),
            tab_index,
            path: VirtualPath::from_physical(PathBuf::from(format!("D:\\{tab_index}"))),
            name: format!("dummy{tab_index}"),
            history: Vec::new(),
            history_index: 0,
            selection: SelectionRestore::default(),
        }
    }

    /// 上限を超えて積んだら、最古の記録から落ちる。
    #[test]
    fn the_history_keeps_only_the_newest_entries() {
        let mut history = ClosedTabHistory::default();
        for i in 0..21 {
            history.push(dummy(i));
        }
        assert_eq!(history.len(), CLOSED_TAB_HISTORY_LIMIT);

        let mut popped = Vec::new();
        for _ in 0..CLOSED_TAB_HISTORY_LIMIT {
            popped.push(history.pop().unwrap().tab_index);
        }
        assert!(
            !popped.contains(&0),
            "最初に push した記録（tab_index=0）は上限超過で落ちているべき"
        );
    }

    /// 直近に閉じたものから復元される（LIFO）。
    #[test]
    fn pop_returns_the_most_recently_closed_first() {
        let mut history = ClosedTabHistory::default();
        history.push(dummy(1));
        history.push(dummy(2));
        history.push(dummy(3));

        assert_eq!(history.pop().unwrap().tab_index, 3);
        assert_eq!(history.pop().unwrap().tab_index, 2);
        assert_eq!(history.pop().unwrap().tab_index, 1);
        assert!(history.pop().is_none());
    }

    /// `remove` は指定した index の記録だけを取り出し、隣の記録は残る（タブ一覧ポップアップ
    /// #1392）。`iter_recent_first` の順序（新しい順＝末尾の entries index から）もここで固定する。
    #[test]
    fn remove_takes_exactly_that_entry() {
        let mut history = ClosedTabHistory::default();
        history.push(dummy(1));
        history.push(dummy(2));
        history.push(dummy(3));

        let recent_first: Vec<usize> = history
            .iter_recent_first()
            .map(|(_, closed)| closed.tab_index)
            .collect();
        assert_eq!(
            recent_first,
            vec![3, 2, 1],
            "新しい順（末尾から）で並ぶべき"
        );

        // entries は push 順 [dummy(1), dummy(2), dummy(3)] なので index 1 は dummy(2)。
        let removed = history.remove(1).expect("index 1 は存在するべき");
        assert_eq!(removed.tab_index, 2, "指定した index の記録が返るべき");
        assert_eq!(history.len(), 2, "取り出した 1 件だけ減るべき");

        let remaining: Vec<usize> = history
            .iter_recent_first()
            .map(|(_, closed)| closed.tab_index)
            .collect();
        assert_eq!(
            remaining,
            vec![3, 1],
            "隣の記録（dummy(1) と dummy(3)）は残るべき"
        );

        assert!(
            history.remove(5).is_none(),
            "範囲外の index は None を返すべき"
        );
    }

    /// `path` と `history` の全要素が書き換わり、`history_index` は動かない（#2886）。
    #[test]
    fn rewrite_paths_rewrites_path_and_history_of_every_record() {
        let old = |n: &str| VirtualPath::from_string(&format!("sftp://alice@nas.local/{n}"));
        let new = |n: &str| VirtualPath::from_string(&format!("sftp://bob@nas.local/{n}"));
        let mut history = ClosedTabHistory::default();
        for (i, n) in ["a", "b"].into_iter().enumerate() {
            let mut tab = dummy(i);
            tab.path = old(n);
            tab.history = vec![old("root"), old(n)];
            tab.history_index = 1;
            history.push(tab);
        }

        history.rewrite_paths(|p| p.with_connection_user("bob"));

        let got: Vec<_> = history.iter_recent_first().map(|(_, t)| t).collect();
        assert_eq!(got.len(), 2);
        for (t, n) in [(got[0], "b"), (got[1], "a")] {
            assert_eq!(t.path, new(n));
            assert_eq!(t.history, vec![new("root"), new(n)]);
            assert_eq!(t.history_index, 1);
        }
    }
}
