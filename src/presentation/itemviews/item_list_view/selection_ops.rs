//! `ItemListView` の選択 / フォーカス / チェックの公開 API。
//!
//! 元「選択 / フォーカス / チェックの公開 API」節（#480 Phase G-1）。実アプリ
//! （pane_controller / command_handler / keyboard）が現行ネイティブ ListView の
//! `ListViewOperation` 相当を呼べるよう、`SelectionManager` への操作を公開する。意味論は
//! `SelectionManager` の二系統語彙に従う（selected = ハイライト選択 / checked = チェック集合）。

use super::*;
use crate::presentation::utils::{SelectionSummary, summarize_selection};

impl ItemListView {
    /// ハイライト選択されている表示順インデックス（昇順）。
    pub fn selected_indices(&self) -> Vec<usize> {
        unsafe { state_mut(self.handle) }.map_or_else(Vec::new, |s| s.selection.selected_indices())
    }

    /// フォーカス行（現在行）。未確定なら `None`。
    pub fn focused_index(&self) -> Option<usize> {
        unsafe { state_mut(self.handle) }.and_then(|s| s.selection.current())
    }

    /// 操作対象の要約（件数 / ファイルのみのサイズ合計 / ファイルを含むか, #680 / #2424）。
    ///
    /// **数えるのは操作の対象と同じ集合**——チェック（マーク）が 1 件でもあればチェック集合、
    /// 無ければフォーカス行（カーソル行）の 1 件。コピー・削除などが実際に受け取る
    /// [`Pane::get_selected_file_items`] と同じ規則で、`..` はどちらでも数えない。かつては
    /// ハイライト選択を数えていたが、ハイライトは実質カーソル行の 1 件なので、5 行マークしても
    /// 「1 個選択」と出て、削除の確認で件数を読まずに承認する事故の一因になった（#2424）。
    ///
    /// ステータスバーが選択変更のたびに呼ぶ経路のため、次の 2 段で総件数にもマーク件数にも
    /// 引きずられないようにしている:
    ///
    /// - 集計そのものは `item_at` の複製も `checked_indices` の `Vec` 確保もせず、モデル上の
    ///   参照だけで畳み込む（走査量はマーク件数ぶんで、一覧の総件数には依存しない）。
    /// - マークがあるときはチェック集合の `check_epoch` をキーにキャッシュする。
    ///   `ILVN_COMMAND_TARGET_CHANGED` はフォーカスが動くだけでも発火するため、10 万件をマークした
    ///   まま矢印で focus だけを動かすようなケースでは、キャッシュに当たって再集計自体が起きない。
    ///   一覧の差し替え・差分適用・フィルター・並べ替えも `set_count` / `remap` でチェック集合へ
    ///   書き込むので、内容が変わったときは自然に無効化される。
    /// - マークが無いときのカーソル行 1 件は O(1) なのでキャッシュしない（フォーカスの移動を
    ///   キーに含めると、マークありの側までフォーカス移動のたびに再集計することになる）。
    ///
    /// [`Pane::get_selected_file_items`]: crate::presentation::components::pane::Pane::get_selected_file_items
    pub fn selection_summary(&self) -> SelectionSummary {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return SelectionSummary::default();
        };
        if !state.selection.has_any_checked() {
            let Some(model) = state.model.as_deref() else {
                return SelectionSummary::default();
            };
            return summarize_selection(
                state
                    .selection
                    .current()
                    .and_then(|i| model.item_at(i))
                    .into_iter(),
            );
        }
        let check_epoch = state.selection.check_epoch();
        if let Some((cached_epoch, cached)) = state.selection_summary_cache
            && cached_epoch == check_epoch
        {
            return cached;
        }
        let Some(model) = state.model.as_deref() else {
            return SelectionSummary::default();
        };
        let summary = summarize_selection(
            state
                .selection
                .checked_iter()
                .filter_map(|i| model.item_at(i)),
        );
        state.selection_summary_cache = Some((check_epoch, summary));
        summary
    }

    /// ハイライト選択されている先頭インデックス。ネイティブ ListView の
    /// `get_selected_item_index`（最初の `LVNI_SELECTED`）相当。
    pub fn selected_index(&self) -> Option<usize> {
        unsafe { state_mut(self.handle) }
            .and_then(|s| s.selection.selected_indices().first().copied())
    }

    /// `index` がハイライト選択されているか。
    pub fn is_selected(&self, index: usize) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.selection.is_selected(index))
    }

    /// `index` がチェックされているか。ネイティブ ListView の `is_selected`（実体はチェック判定）
    /// 相当。ファイル操作の対象収集（`Pane::get_selected_items`）が使う。
    pub fn is_checked(&self, index: usize) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.selection.is_checked(index))
    }

    /// アイテム総数。
    pub fn item_count(&self) -> usize {
        unsafe { state_mut(self.handle) }.map_or(0, |s| s.selection.count())
    }

    /// チェックが 1 つでもあるか。
    pub fn has_any_checked(&self) -> bool {
        unsafe { state_mut(self.handle) }.is_some_and(|s| s.selection.has_any_checked())
    }

    /// チェックがちょうど 1 件のとき、その表示順インデックス（#1501）。`Vec` を確保しない。
    pub fn single_checked_index(&self) -> Option<usize> {
        unsafe { state_mut(self.handle) }.and_then(|s| s.selection.single_checked_index())
    }

    /// チェックされている表示順インデックス（昇順）。
    pub fn checked_indices(&self) -> Vec<usize> {
        unsafe { state_mut(self.handle) }.map_or_else(Vec::new, |s| s.selection.checked_indices())
    }

    /// `index` 単独をハイライト選択し、フォーカスを置く（他の選択は解除）。
    pub fn set_selected(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.selection.select_single(index);
        self.invalidate();
    }

    /// 全チェック / 全チェック解除（トグルではない）。`..` は常にチェックしない。
    pub fn select_all(&self, select: bool) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_select_all(&mut state.selection, model, select);
        self.invalidate();
    }

    /// パターンに該当する行のチェックを `spec` の動作どおりに動かす（#860 / #1487、`G` の確定）。
    /// 既定（スイッチ無し）は加算的な付与で、既存のチェックは保持する。
    pub fn mark_by_pattern(&self, spec: &MarkPatternSpec) {
        self.with_spec(spec, ItemListController::on_mark_by_pattern);
    }

    /// パターンに該当する行のチェックをトグルする（#860、`mark-pattern-toggle`）。該当が全てチェック済みなら
    /// 解除、そうでなければ付与。`spec` の動作スイッチは見ない。
    pub fn toggle_mark_by_pattern(&self, spec: &MarkPatternSpec) {
        self.with_spec(spec, ItemListController::on_toggle_mark_by_pattern);
    }

    /// [`mark_by_pattern`](Self::mark_by_pattern) /
    /// [`toggle_mark_by_pattern`](Self::toggle_mark_by_pattern) の共通部。モデルとともに
    /// コントローラーの `op` へ渡して再描画する。
    fn with_spec(
        &self,
        spec: &MarkPatternSpec,
        op: fn(&mut SelectionManager, &dyn ItemModel, &MarkPatternSpec),
    ) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        op(&mut state.selection, model, spec);
        self.invalidate();
    }

    /// 逆ペインとの比較で `criteria` に該当する行をまとめてチェックする（#861、`compare-mark`）。
    /// 既存のチェックは保持する（付与は加算的）。
    pub fn mark_by_compare(&self, other: &FolderIndex, criteria: CompareCriteria) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_mark_by_compare(&mut state.selection, model, other, criteria);
        self.invalidate();
    }

    /// チェック中の行の実体パス（表示順, #1407）。同一フォルダーの再列挙をまたいでマークを
    /// 持ち越すための採取口で、復元は [`set_checks_by_path`](Self::set_checks_by_path) が受ける。
    ///
    /// 即時フィルター（#642）で隠れているチェックは含まない（`filter_sel_backup` にある分は
    /// モデルの表示 index を持たず、パスを引く手段が無い）。
    pub fn checked_paths(&self) -> Vec<std::path::PathBuf> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        // チェックが 1 つも無いのが通常なので、モデルを引く前に打ち切る。
        if !state.selection.has_any_checked() {
            return Vec::new();
        }
        let Some(model) = state.model.as_deref() else {
            return Vec::new();
        };
        ItemListController::checked_paths(&state.selection, model)
    }

    /// パスで指定された行だけをチェックした状態にする（#1407）。指定外の行のチェックは落とす。
    pub fn set_checks_by_path(&self, paths: &std::collections::HashSet<std::path::PathBuf>) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_set_checks_by_path(&mut state.selection, model, paths);
        self.invalidate();
    }

    /// チェック中の行の名前（表示順, #1459 M3）。逆ペインへのマーク転写用の採取口。
    pub fn checked_names(&self) -> Vec<String> {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return Vec::new();
        };
        if !state.selection.has_any_checked() {
            return Vec::new();
        }
        let Some(model) = state.model.as_deref() else {
            return Vec::new();
        };
        ItemListController::checked_names(&state.selection, model)
    }

    /// `keys` に名前キーが載っている表示中の行を加算でチェックする（#1459 M3、逆ペインへの
    /// マーク転写）。既存のチェックは保持する。戻り値は該当した行数。
    pub fn mark_by_names(
        &self,
        keys: &std::collections::HashSet<String>,
        case: crate::domain::file_system::NameEquivalence,
    ) -> usize {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return 0;
        };
        let Some(model) = state.model.as_deref() else {
            return 0;
        };
        let matched = ItemListController::on_mark_by_names(&mut state.selection, model, keys, case);
        if matched > 0 {
            self.invalidate();
        }
        matched
    }

    /// `indices` に載っている表示順インデックスの行を加算でチェックする（#2293、検索中の
    /// 全マーク）。既存のチェックは保持する。戻り値は該当した（保護行を除いた）行数。
    pub fn mark_indices(&self, indices: &[usize]) -> usize {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return 0;
        };
        let Some(model) = state.model.as_deref() else {
            return 0;
        };
        let matched = ItemListController::on_mark_indices(&mut state.selection, model, indices);
        if matched > 0 {
            self.invalidate();
        }
        matched
    }

    /// `..` を除く全行のチェックを反転する（#860、`Shift+Home`）。
    pub fn invert_checks(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_invert_checks(&mut state.selection, model);
        self.invalidate();
    }

    /// カーソル以降をマーク（#1346）。表示中の行のうちカーソル行から末尾までを加算でマーク
    /// する（`..` を除く）。既存のマークは保持する。
    pub fn mark_to_end(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_mark_to_end(&mut state.selection, model);
        self.invalidate();
    }

    /// カーソル以前をマーク（#1346）。[`Self::mark_to_end`] と逆方向。
    pub fn mark_to_start(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_mark_to_start(&mut state.selection, model);
        self.invalidate();
    }

    /// 直前のマーク位置からの範囲マーク（#1346）。起点が無ければ何もせず `false` を返す。
    pub fn mark_range_from_anchor(&self) -> bool {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return false;
        };
        let Some(model) = state.model.as_deref() else {
            return false;
        };
        let applied = ItemListController::on_mark_range_from_anchor(&mut state.selection, model);
        if applied {
            self.invalidate();
        }
        applied
    }

    /// 同種マーク（#1459 M2）。カーソル行と `kind` の基準で同種の表示中の行をまとめて加算で
    /// マークする（`..` は除外）。カーソルが無い・カーソルが `..` のときは `None`。
    pub fn mark_similar(
        &self,
        kind: crate::presentation::itemviews::controller::SimilarKind,
        case: crate::domain::file_system::NameEquivalence,
    ) -> Option<usize> {
        let state = (unsafe { state_mut(self.handle) })?;
        let model = state.model.as_deref()?;
        let matched = ItemListController::on_mark_similar(&mut state.selection, model, kind, case);
        if matched.is_some() {
            self.invalidate();
        }
        matched
    }

    /// `index` のチェックを反転する（選択は伴わない）。`..` は反転しない。
    pub fn toggle_selection(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let Some(model) = state.model.as_deref() else {
            return;
        };
        ItemListController::on_toggle_check(&mut state.selection, model, index);
        self.invalidate();
    }

    /// ハイライト選択とフォーカスをすべて解除する（チェックは保持）。
    pub fn clear_selection_and_focus(&self) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.selection.clear_selection();
        self.invalidate();
    }

    /// `index` 単独をハイライト選択・フォーカスから外す（チェックは保持）。
    pub fn remove_selection_and_focus(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        state.selection.deselect(index);
        self.invalidate();
    }

    /// `index` 行全体が見えるようにスクロールする。
    ///
    /// 親への `ILVN_VIEWPORT_CHANGED` は送らない。呼び出し側の責務は
    /// [`ListViewOperation::ensure_visible`](crate::presentation::components::specs::ListViewOperation::ensure_visible)
    /// の doc を参照（#1116）。
    pub fn ensure_visible(&self, index: usize) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        let offset = state.layouter.offset_to_reveal(index);
        if offset != state.layouter.scroll_offset() {
            state.layouter.set_scroll_offset(offset);
            sync_scroll_pos(self.handle, state); // スクロールバー反映＋再描画
        }
    }

    /// 現在のスクロール位置（px, #1407）。同一フォルダーの再列挙をまたいで見た目を保つための
    /// 採取口で、復元は [`set_scroll_offset`](Self::set_scroll_offset) が受ける。
    pub fn scroll_offset(&self) -> i32 {
        unsafe { state_mut(self.handle) }.map_or(0, |s| s.layouter.scroll_offset())
    }

    /// スクロール位置を戻す（px, #1407）。件数が減って行き過ぎになる値は `Layouter` 側で
    /// `[0, 最大]` へクランプされる。
    pub fn set_scroll_offset(&self, offset: i32) {
        let Some(state) = (unsafe { state_mut(self.handle) }) else {
            return;
        };
        if offset == state.layouter.scroll_offset() {
            return;
        }
        state.layouter.set_scroll_offset(offset);
        sync_scroll_pos(self.handle, state); // スクロールバー反映＋再描画
    }

    /// 先頭/末尾へのカーソル移動を自ビューへポストする（`Ctrl+Home` / `Ctrl+End` 等, #1390）。
    ///
    /// [`ListViewOperation::navigate_to_edge`](crate::presentation::components::specs::ListViewOperation::navigate_to_edge)
    /// / [`TreeViewOperation::navigate_to_edge`](crate::presentation::components::specs::TreeViewOperation::navigate_to_edge)
    /// の本番実装から呼ばれる。実際の適用は `ILVM_NAV_EDGE` の受け口
    /// （`input::handle_edge_nav`）が実キー押下と同じ経路で行う。
    pub fn post_nav_edge(&self, to_end: bool, extend: bool) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(self.handle),
                ILVM_NAV_EDGE,
                encode_nav_edge(to_end, extend),
                LPARAM(0),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::FileItemModel;
    use crate::domain::file_system::FileType;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
    };
    use windows::core::{PCWSTR, w};

    /// 先頭に `..`、続いて `item1`〜`item{n-1}`（サイズ = 番号）を持つ実ビューを作る。
    /// 戻り値のホストは呼び出し側で `DestroyWindow` する。
    fn view_with_items(n: usize) -> (HWND, ItemListView) {
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("検証用ウィンドウを作れない");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("一覧ビューを作れない");
        let items: Vec<FileItem> = (0..n)
            .map(|i| {
                if i == 0 {
                    FileItem::new(
                        "..".to_string(),
                        PathBuf::from(".."),
                        FileType::ParentDir,
                        0,
                        None,
                        0,
                    )
                } else {
                    FileItem::new(
                        format!("item{i}.txt"),
                        PathBuf::from(format!("item{i}.txt")),
                        FileType::File,
                        i as u64,
                        None,
                        0,
                    )
                }
            })
            .collect();
        view.set_model(Box::new(FileItemModel::new(items)));
        (host, view)
    }

    fn with_selection(view: &ItemListView, f: impl FnOnce(&mut SelectionManager)) {
        let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
        f(&mut state.selection);
    }

    /// 「N 個選択」はマーク（チェック）を数え、ハイライト（＝カーソル行）は数えない（#2424）。
    /// 旧実装（ハイライトを畳み込む）だとカーソル行の 1 件になって落ちる。
    #[test]
    fn selection_summary_counts_the_marks_not_the_highlight() {
        let (host, view) = view_with_items(30);
        with_selection(&view, |s| {
            s.select_single(25);
            s.set_checked(3, true);
            s.set_checked(5, true);
            s.set_checked(7, true);
        });
        assert_eq!(
            view.selection_summary(),
            SelectionSummary {
                count: 3,
                size: 3 + 5 + 7,
                has_file: true,
            }
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// マークが無ければ操作の対象はカーソル行 1 件（`Pane::get_selected_file_items` と同じ）。
    /// カーソルが `..` なら数えない。
    #[test]
    fn selection_summary_falls_back_to_the_cursor_row_without_marks() {
        let (host, view) = view_with_items(30);
        with_selection(&view, |s| s.set_focus(12));
        assert_eq!(
            view.selection_summary(),
            SelectionSummary {
                count: 1,
                size: 12,
                has_file: true,
            }
        );
        with_selection(&view, |s| s.set_focus(0));
        assert_eq!(view.selection_summary(), SelectionSummary::default());
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// カーソルを動かさずにマークだけを変えても、キャッシュが古い値を返さない。キャッシュキーを
    /// ハイライトの `epoch` に戻すと、マーク追加・反転が表示へ届かず落ちる。
    #[test]
    fn selection_summary_follows_mark_changes_without_moving_the_cursor() {
        let (host, view) = view_with_items(10);
        with_selection(&view, |s| {
            s.select_single(1);
            s.set_checked(2, true);
        });
        assert_eq!(view.selection_summary().count, 1);

        with_selection(&view, |s| s.set_checked(4, true));
        assert_eq!(view.selection_summary().count, 2);
        assert_eq!(view.selection_summary().size, 2 + 4);

        // マーク反転（`..` を除く 9 行のうち 2 行マーク済み → 7 行）。
        view.invert_checks();
        assert_eq!(view.selection_summary().count, 7);

        // マークを全部外すとカーソル行（1）へ戻る。
        with_selection(&view, |s| s.clear_checks());
        assert_eq!(
            view.selection_summary(),
            SelectionSummary {
                count: 1,
                size: 1,
                has_file: true,
            }
        );
        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// マークが既にあり、フォーカスもハイライト件数も変わらずにマークだけが増えたときも、
    /// コマンド対象の要約が変わる（＝`ILVN_COMMAND_TARGET_CHANGED` が飛び、ステータスバーが
    /// 追随する）。要約から `check_epoch` を外すと、`has_checked` が真のままなので落ちる。
    #[test]
    fn command_target_summary_changes_when_only_the_marks_change() {
        let (host, view) = view_with_items(10);
        let summary_now = || {
            let state = unsafe { state_mut(view.handle) }.expect("ビューの状態が無い");
            super::super::command_target_summary(state)
        };
        // マーク 0 件なら、チェック集合へ書き込むだけの件数更新（ストリーミング列挙のバッチ追加・
        // 差分適用が通る）では要約が変わらない＝通知を増やさない。
        with_selection(&view, |s| s.select_single(1));
        let before = summary_now();
        with_selection(&view, |s| s.set_count(10));
        assert_eq!(
            summary_now(),
            before,
            "マーク 0 件の件数更新で要約が変わった"
        );

        with_selection(&view, |s| s.set_checked(2, true));
        let before = summary_now();
        with_selection(&view, |s| s.set_checked(5, true));
        assert_ne!(summary_now(), before, "マークの追加で要約が変わらない");

        let before = summary_now();
        view.invert_checks();
        assert_ne!(summary_now(), before, "マーク反転で要約が変わらない");
        unsafe {
            let _ = DestroyWindow(host);
        }
    }
}
