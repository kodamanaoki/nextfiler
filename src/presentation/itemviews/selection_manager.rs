//! 選択・フォーカス状態を管理する `SelectionManager`（Dolphin の `KItemListSelectionManager` 相当）。
//!
//! オーナードロー統一ビュー（[`ItemListView`](crate::presentation::itemviews::item_list_view)）が
//! 保持する「どの行が選択／フォーカス／チェックされているか」を、Win32 にも `ItemModel` にも
//! 依存しない純粋なインデックス集合演算として表現する。入力（マウス・キー）の解釈や `..`
//! などの除外ポリシーは [`controller`](crate::presentation::itemviews::controller) が担い、本層は
//! 渡されたインデックスをそのまま状態へ反映するだけに留める（単体テスト可能にするため）。
//!
//! 現行ネイティブ ListView と同じく、状態は 2 系統を独立に持つ:
//!
//! - **ハイライト選択 / フォーカス**（`LVIS_SELECTED` / `LVIS_FOCUSED` 相当）— クリック・Shift・
//!   Ctrl・矢印キーが操作する「現在行」と範囲ハイライト。
//! - **チェック集合**（state image 相当）— Space・全選択・チェックボックスが操作する、ファイル
//!   操作の対象集合。

use std::collections::BTreeSet;

/// 行の選択・フォーカス・チェック状態を保持する。インデックスは表示順の 0 始まり連番。
#[derive(Debug, Default)]
pub struct SelectionManager {
    /// アイテム総数。範囲外インデックスの操作を弾くために保持する。
    count: usize,
    /// フォーカス行（現在行）。`None` は未確定。
    current: Option<usize>,
    /// Shift 範囲選択の起点。クリック・Ctrl クリック・修飾なし矢印で更新される。
    anchor: Option<usize>,
    /// ハイライト選択集合。**直接触らず [`Self::sel`] / [`Self::sel_mut`] を通すこと**
    /// （書き込み経路を 1 本にして `epoch` の進め忘れを防ぐため, #680）。
    selected_set: BTreeSet<usize>,
    /// チェック集合（ファイル操作の対象）。
    checked: BTreeSet<usize>,
    /// ハイライト選択集合が変わるたびに進むカウンタ（#680）。
    ///
    /// ステータスバーの選択サマリ（合計サイズ）は集計が選択件数に比例するため、フォーカスが
    /// 動いただけの再計算を避けたい。消費側はこの値をキーにキャッシュし、変わったときだけ
    /// 集計し直す。一覧の差し替え・差分適用・フィルタ・並べ替えもすべて `set_count` /
    /// `remap`（＝選択集合への書き込み）を通るため、モデル内容が変わったケースもここで捉えられる。
    epoch: u64,
    /// **並び自体**が変わるたびに進むカウンタ（#802）。[`Self::set_count`] と [`Self::remap`] だけが
    /// 進める。
    ///
    /// [`epoch`](Self::epoch) は選択集合の版数なので、選択が同じまま並びだけ変わった場合
    /// （別フォルダーへ移動して件数が偶然一致した／並べ替えた／フィルタした）を区別できない。
    /// 支援技術は「N 番目の項目」という整数 ID で行を指すため、並びが変われば同じ ID が別の項目を
    /// 指すようになる。それを伝えるイベントを送るかどうかの判定材料。
    ///
    /// 件数の比較では足りず、この 2 メソッドを通す規約にしているのは、**並びを変える側に「通知を
    /// 覚える」責務を持たせない**ため。経路が増えても、選択を追従させるためにどのみちここを通る。
    structure_epoch: u64,
}

impl SelectionManager {
    /// 空の状態を作る。
    pub fn new() -> Self {
        Self::default()
    }

    /// ハイライト選択集合の読み取り。
    fn sel(&self) -> &BTreeSet<usize> {
        &self.selected_set
    }

    /// ハイライト選択集合の書き込み。触れた時点で [`Self::epoch`] を進める。
    ///
    /// 実際に中身が変わったかは見ずに常に進める（保守的側に倒す）。取りこぼすと選択サマリが
    /// 古い値のまま残るが、余分に進めても再集計が 1 回増えるだけで正しさは損なわれない。
    fn sel_mut(&mut self) -> &mut BTreeSet<usize> {
        self.epoch = self.epoch.wrapping_add(1);
        &mut self.selected_set
    }

    /// ハイライト選択集合の版数（#680）。値が同じなら選択集合は変わっていない。
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// 並び（表示順に並んだ項目の集合）の版数（#802）。値が同じなら並びは変わっていない。
    pub fn structure_epoch(&self) -> u64 {
        self.structure_epoch
    }

    /// 並びが変わったことを記録する。[`Self::set_count`] / [`Self::remap`] から呼ぶ。
    ///
    /// `epoch` と同じく、実際に並びが変わったかは見ずに常に進める（保守的側に倒す）。取りこぼすと
    /// 支援技術が古い項目構造を保持したままになるが、余分に進めても通知が 1 回増えるだけ。
    fn bump_structure(&mut self) {
        self.structure_epoch = self.structure_epoch.wrapping_add(1);
    }

    /// アイテム総数を設定する。範囲外になった状態は破棄する。
    ///
    /// 一覧の差し替え時に呼ぶ。フォーカス・アンカー・各集合のうち新しい件数を
    /// 超えるものを取り除く。
    pub fn set_count(&mut self, count: usize) {
        self.bump_structure();
        self.count = count;
        self.current = self.current.filter(|&i| i < count);
        self.anchor = self.anchor.filter(|&i| i < count);
        self.sel_mut().retain(|&i| i < count);
        self.checked.retain(|&i| i < count);
    }

    /// 差分適用（#548）に伴う再マップ。件数と、ハイライト選択・チェック集合・フォーカス・
    /// アンカーを、呼び出し側が安定 ID で再計算した新インデックスへ一括で置き換える。
    /// `set_count` が範囲外を落とすだけなのに対し、こちらは挿入/削除で全 index がずれても
    /// 「同じアイテム」へ選択・チェックを追従させるために使う。範囲外は防御的に除外する。
    pub fn remap(
        &mut self,
        count: usize,
        selected: impl IntoIterator<Item = usize>,
        checked: impl IntoIterator<Item = usize>,
        current: Option<usize>,
        anchor: Option<usize>,
    ) {
        self.bump_structure();
        self.count = count;
        *self.sel_mut() = selected.into_iter().filter(|&i| i < count).collect();
        self.checked = checked.into_iter().filter(|&i| i < count).collect();
        self.current = current.filter(|&i| i < count);
        self.anchor = anchor.filter(|&i| i < count);
    }

    /// Shift 範囲選択の起点（アンカー）。差分再マップで安定 ID 退避に使う。
    pub fn anchor(&self) -> Option<usize> {
        self.anchor
    }

    /// 一覧の差し替えに伴い全状態を初期化する。
    pub fn reset(&mut self) {
        self.current = None;
        self.anchor = None;
        self.sel_mut().clear();
        self.checked.clear();
    }

    /// アイテム総数。
    pub fn count(&self) -> usize {
        self.count
    }

    fn in_range(&self, index: usize) -> bool {
        index < self.count
    }

    // ---- ハイライト選択 / フォーカス ----

    /// フォーカス行。
    pub fn current(&self) -> Option<usize> {
        self.current
    }

    /// `index` がハイライト選択されているか。
    pub fn is_selected(&self, index: usize) -> bool {
        self.sel().contains(&index)
    }

    /// ハイライト選択されているインデックス（昇順）。
    pub fn selected_indices(&self) -> Vec<usize> {
        self.sel().iter().copied().collect()
    }

    /// ハイライト選択インデックスを昇順で走査する（`Vec` を確保しない, #680）。
    ///
    /// ステータスバーの選択サマリは選択・フォーカスが動くたびに集計し直すため、10 万件を
    /// 全選択した状態では [`Self::selected_indices`] の `Vec` 確保だけで無視できない。
    /// 集計のように結果を持ち回らない用途はこちらを使う。
    pub fn selected_iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.sel().iter().copied()
    }

    /// ハイライト選択されている件数（`BTreeSet::len` で O(1)）。要約の差分検知に使う。
    pub fn selected_count(&self) -> usize {
        self.sel().len()
    }

    /// 修飾なしクリック相当: `index` 単独を選択し、フォーカスとアンカーを `index` に置く。
    pub fn select_single(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        self.sel_mut().clear();
        self.sel_mut().insert(index);
        self.current = Some(index);
        self.anchor = Some(index);
    }

    /// Ctrl クリック相当: `index` の選択を反転し、フォーカスとアンカーを `index` に置く。
    pub fn toggle_select(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        if !self.sel_mut().remove(&index) {
            self.sel_mut().insert(index);
        }
        self.current = Some(index);
        self.anchor = Some(index);
    }

    /// Shift クリック相当: アンカーから `index` までの範囲を選択する。
    ///
    /// アンカー未設定なら `index` を起点とみなす（単独選択と同じ）。アンカーは保持し、
    /// フォーカスのみ `index` に移す。
    pub fn select_range_to(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        let anchor = self.anchor.unwrap_or(index);
        self.sel_mut().clear();
        let (lo, hi) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        for i in lo..=hi {
            self.sel_mut().insert(i);
        }
        self.anchor = Some(anchor);
        self.current = Some(index);
    }

    /// アンカーから `index` までの範囲を、**既存の選択を保ったまま**選択へ加える（`remove` が偽）
    /// / 選択から外す（真）。フォーカスは `index` に移し、アンカーは保持する。
    ///
    /// [`select_range_to`](Self::select_range_to) が範囲で置き換える（Shift クリック相当）のに対し、
    /// こちらは Ctrl+Shift クリック相当。支援技術が `SELFLAG_EXTENDSELECTION` を
    /// `SELFLAG_ADDSELECTION` / `SELFLAG_REMOVESELECTION` と組み合わせて要求する
    /// 「範囲を選択に加える／から外す」（#802）に対応する。置き換えで代用すると、
    /// **利用者が積み上げた選択を黙って消す**ことになる。
    pub fn extend_range_to(&mut self, index: usize, remove: bool) {
        if !self.in_range(index) {
            return;
        }
        let anchor = self.anchor.unwrap_or(index);
        let (lo, hi) = if anchor <= index {
            (anchor, index)
        } else {
            (index, anchor)
        };
        let set = self.sel_mut();
        for i in lo..=hi {
            if remove {
                set.remove(&i);
            } else {
                set.insert(i);
            }
        }
        self.anchor = Some(anchor);
        self.current = Some(index);
    }

    /// 矢印・Home・End によるフォーカス移動。
    ///
    /// `extend` が真（Shift 併用）ならアンカーからの範囲選択、偽なら `index` 単独選択。
    pub fn move_to(&mut self, index: usize, extend: bool) {
        if extend {
            self.select_range_to(index);
        } else {
            self.select_single(index);
        }
    }

    /// ハイライト選択を変えずにフォーカス行（とアンカー）だけを `index` に置く（#642）。
    /// 即時フィルタで元のフォーカス行が隠れた際、可視の既存選択へフォーカスを寄せるのに使う。
    pub fn set_focus(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        self.current = Some(index);
        self.anchor = Some(index);
    }

    /// ハイライト選択とフォーカス・アンカーをすべて解除する（チェックは保持）。
    pub fn clear_selection(&mut self) {
        self.sel_mut().clear();
        self.current = None;
        self.anchor = None;
    }

    /// `index` 単独をハイライト選択から外す（チェックは保持）。
    ///
    /// `index` がフォーカス行・アンカーなら併せて解除する。ネイティブ ListView の
    /// `remove_selection_and_focus`（`LVIS_SELECTED | LVIS_FOCUSED` を 1 行ぶん落とす）相当。
    pub fn deselect(&mut self, index: usize) {
        self.sel_mut().remove(&index);
        if self.current == Some(index) {
            self.current = None;
        }
        if self.anchor == Some(index) {
            self.anchor = None;
        }
    }

    // ---- チェック集合 ----

    /// `index` がチェックされているか。
    pub fn is_checked(&self, index: usize) -> bool {
        self.checked.contains(&index)
    }

    /// チェックされているインデックス（昇順）。
    pub fn checked_indices(&self) -> Vec<usize> {
        self.checked.iter().copied().collect()
    }

    /// チェックが 1 つでもあるか。
    pub fn has_any_checked(&self) -> bool {
        !self.checked.is_empty()
    }

    /// `index` のチェック状態を設定する。
    pub fn set_checked(&mut self, index: usize, checked: bool) {
        if !self.in_range(index) {
            return;
        }
        if checked {
            self.checked.insert(index);
        } else {
            self.checked.remove(&index);
        }
    }

    /// `index` のチェックを反転する。
    pub fn toggle_check(&mut self, index: usize) {
        if !self.in_range(index) {
            return;
        }
        if !self.checked.remove(&index) {
            self.checked.insert(index);
        }
    }

    /// 全チェックを解除する。
    pub fn clear_checks(&mut self) {
        self.checked.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(count: usize) -> SelectionManager {
        let mut m = SelectionManager::new();
        m.set_count(count);
        m
    }

    #[test]
    fn select_single_replaces_and_sets_focus() {
        let mut m = manager(10);
        m.select_single(3);
        assert_eq!(m.selected_indices(), vec![3]);
        assert_eq!(m.current(), Some(3));
        // 別の行を単独選択すると前の選択は消える。
        m.select_single(5);
        assert_eq!(m.selected_indices(), vec![5]);
        assert_eq!(m.current(), Some(5));
    }

    #[test]
    fn toggle_select_adds_and_removes() {
        let mut m = manager(10);
        m.select_single(2);
        m.toggle_select(4);
        assert_eq!(m.selected_indices(), vec![2, 4]);
        // もう一度で外れる。
        m.toggle_select(4);
        assert_eq!(m.selected_indices(), vec![2]);
        assert_eq!(m.current(), Some(4));
    }

    #[test]
    fn shift_click_selects_range_from_anchor() {
        let mut m = manager(10);
        m.select_single(2); // アンカー = 2
        m.select_range_to(5);
        assert_eq!(m.selected_indices(), vec![2, 3, 4, 5]);
        assert_eq!(m.current(), Some(5));
        // アンカーは保持。逆方向にも広げられる。
        m.select_range_to(0);
        assert_eq!(m.selected_indices(), vec![0, 1, 2]);
    }

    #[test]
    fn shift_click_without_anchor_uses_index() {
        let mut m = manager(10);
        m.select_range_to(4);
        assert_eq!(m.selected_indices(), vec![4]);
        assert_eq!(m.current(), Some(4));
    }

    #[test]
    fn move_to_extends_or_replaces() {
        let mut m = manager(10);
        m.select_single(3); // アンカー = 3
        m.move_to(4, false); // 修飾なし → 単独・アンカー更新
        assert_eq!(m.selected_indices(), vec![4]);
        m.move_to(6, true); // Shift → 4..=6
        assert_eq!(m.selected_indices(), vec![4, 5, 6]);
    }

    #[test]
    fn clear_selection_keeps_checks() {
        let mut m = manager(10);
        m.select_single(1);
        m.set_checked(2, true);
        m.clear_selection();
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.current(), None);
        assert!(m.is_checked(2));
    }

    #[test]
    fn deselect_removes_index_and_clears_focus_anchor() {
        let mut m = manager(10);
        m.select_single(2); // current = anchor = 2
        m.toggle_select(4); // current = anchor = 4, selected = {2,4}
        // フォーカス・アンカーでない 2 を外す（current/anchor は 4 のまま）。
        m.deselect(2);
        assert_eq!(m.selected_indices(), vec![4]);
        assert_eq!(m.current(), Some(4));
        // フォーカス兼アンカーの 4 を外すと current/anchor も消える。
        m.deselect(4);
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.current(), None);
        // チェックは保持される。
        m.set_checked(3, true);
        m.deselect(3);
        assert!(m.is_checked(3));
    }

    #[test]
    fn check_toggle_and_query() {
        let mut m = manager(10);
        assert!(!m.has_any_checked());
        m.toggle_check(1);
        m.toggle_check(3);
        assert_eq!(m.checked_indices(), vec![1, 3]);
        assert!(m.has_any_checked());
        m.toggle_check(1);
        assert_eq!(m.checked_indices(), vec![3]);
        m.clear_checks();
        assert!(!m.has_any_checked());
    }

    #[test]
    fn out_of_range_is_ignored() {
        let mut m = manager(3);
        m.select_single(5);
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.current(), None);
        m.toggle_check(9);
        assert!(!m.has_any_checked());
    }

    #[test]
    fn remap_replaces_all_sets_and_drops_out_of_range() {
        let mut m = manager(3);
        m.select_single(2);
        m.set_checked(2, true);
        // 先頭に 1 件挿入された想定: 旧 index 2 のアイテムは新 index 3 へ（4 件）。
        m.remap(4, [3], [3], Some(3), Some(3));
        assert_eq!(m.selected_indices(), vec![3]);
        assert_eq!(m.checked_indices(), vec![3]);
        assert_eq!(m.current(), Some(3));
        assert_eq!(m.anchor(), Some(3));
        // 範囲外は防御的に除外。
        m.remap(2, [5], [1, 9], Some(5), Some(0));
        assert!(m.selected_indices().is_empty());
        assert_eq!(m.checked_indices(), vec![1]);
        assert_eq!(m.current(), None);
        assert_eq!(m.anchor(), Some(0));
    }

    #[test]
    fn set_count_drops_out_of_range_state() {
        let mut m = manager(10);
        m.select_range_to(8); // 0..=8 を選択（アンカー無 → 8 単独）
        m.select_single(2);
        m.select_range_to(8); // 2..=8
        m.set_checked(7, true);
        // 件数を 5 に縮める。
        m.set_count(5);
        assert_eq!(m.selected_indices(), vec![2, 3, 4]);
        assert!(!m.is_checked(7));
        // current(=8) は範囲外なので消える。
        assert_eq!(m.current(), None);
    }

    // ─── 選択 epoch（#680 ステータスバーの選択サマリのキャッシュキー） ─────────────
    //
    // 消費側（`ItemListView::selection_summary`）は epoch が同じ間キャッシュを返す。
    // 「選択集合が変わったのに epoch が据え置き」は表示が古いまま残る不整合になるため、
    // 変化する側／しない側の双方をここで固定する。

    #[test]
    fn epoch_advances_when_the_selection_changes() {
        let mut m = SelectionManager::new();
        m.set_count(10);

        let mut prev = m.epoch();
        let mut assert_advanced = |m: &SelectionManager, what: &str| {
            assert_ne!(m.epoch(), prev, "epoch must advance on {what}");
            prev = m.epoch();
        };

        m.select_single(1);
        assert_advanced(&m, "select_single");
        m.toggle_select(2);
        assert_advanced(&m, "toggle_select");
        m.select_range_to(5);
        assert_advanced(&m, "select_range_to");
        m.deselect(5);
        assert_advanced(&m, "deselect");
        m.clear_selection();
        assert_advanced(&m, "clear_selection");
        m.remap(10, [1, 2], [], Some(1), Some(1));
        assert_advanced(&m, "remap");
        m.set_count(3);
        assert_advanced(&m, "set_count");
        m.reset();
        assert_advanced(&m, "reset");
    }

    /// フォーカスだけの移動では epoch を進めない。ここが進むと、選択が変わっていない通知
    /// （`ILVN_COMMAND_TARGET_CHANGED` は focus 変化でも飛ぶ）のたびに選択件数ぶんの再集計が
    /// 走り、#680 のキャッシュが意味を失う。
    #[test]
    fn epoch_is_stable_for_focus_only_moves() {
        let mut m = SelectionManager::new();
        m.set_count(10);
        m.select_single(1);

        let before = m.epoch();
        m.set_focus(4);
        assert_eq!(m.current(), Some(4), "focus moved");
        assert_eq!(m.selected_indices(), vec![1], "the selection is untouched");
        assert_eq!(
            m.epoch(),
            before,
            "a focus-only move must not invalidate the selection summary"
        );
    }

    /// チェック集合だけの操作でも epoch は進めない（ハイライト選択は変わらないため）。
    /// Space のチェック切替は通知を飛ばすが、選択サマリは据え置きでよい。
    #[test]
    fn epoch_is_stable_for_check_only_changes() {
        let mut m = SelectionManager::new();
        m.set_count(10);
        m.select_single(1);

        let before = m.epoch();
        m.set_checked(3, true);
        m.toggle_check(4);
        assert_eq!(
            m.epoch(),
            before,
            "the check set is independent of the highlight selection"
        );
    }
    #[test]
    fn extend_range_to_keeps_the_existing_selection() {
        let mut m = manager(10);
        // Ctrl クリックで飛び地を作ってから、アンカーからの範囲を「加える」。
        m.select_single(8);
        m.toggle_select(1);
        assert_eq!(m.selected_indices(), vec![1, 8]);

        m.extend_range_to(3, false);
        // アンカー(1)〜3 が加わり、飛び地の 8 は残る。置き換え(select_range_to)なら消えていた。
        assert_eq!(m.selected_indices(), vec![1, 2, 3, 8]);
        assert_eq!(m.current(), Some(3));
        assert_eq!(m.anchor(), Some(1), "アンカーは保持する");
    }

    #[test]
    fn extend_range_to_can_remove_a_range() {
        let mut m = manager(10);
        m.select_single(0);
        m.select_range_to(6);
        assert_eq!(m.selected_indices(), vec![0, 1, 2, 3, 4, 5, 6]);

        // アンカーは 0 のままなので、0〜2 が外れる。
        m.extend_range_to(2, true);
        assert_eq!(m.selected_indices(), vec![3, 4, 5, 6]);
        assert_eq!(m.current(), Some(2));
    }

    #[test]
    fn extend_range_to_works_downward_and_ignores_out_of_range() {
        let mut m = manager(10);
        m.select_single(5);
        m.extend_range_to(2, false);
        assert_eq!(m.selected_indices(), vec![2, 3, 4, 5]);

        let before = m.selected_indices();
        m.extend_range_to(99, false);
        assert_eq!(m.selected_indices(), before, "範囲外は何もしない");
    }

    #[test]
    fn structure_epoch_advances_only_when_the_ordering_can_change() {
        let mut m = manager(10);
        let before = m.structure_epoch();

        // 選択・フォーカス・チェックの操作では並びは変わらない。
        m.select_single(3);
        m.toggle_select(5);
        m.set_focus(1);
        m.set_checked(2, true);
        assert_eq!(m.structure_epoch(), before);

        // 一覧の差し替え（件数が同じでも）と差分再マップは並びを変え得る。
        m.set_count(10);
        let after_set_count = m.structure_epoch();
        assert_ne!(after_set_count, before, "件数が同じでも並びは変わり得る");

        m.remap(10, [1usize], [], Some(1), Some(1));
        assert_ne!(m.structure_epoch(), after_set_count);
    }
}
