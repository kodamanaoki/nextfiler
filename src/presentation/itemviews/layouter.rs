//! インデックス↔ピクセル幾何を計算する `Layouter`（Dolphin の `KItemListViewLayouter` 相当）。
//!
//! オーナードロー統一ビュー（Phase C 以降）から幾何計算を切り離し、単体テスト可能にする。
//! 本層は Win32 に依存せず、純粋な `i32` ピクセル演算だけで以下を提供する。
//!
//! - 表示順インデックス → 行矩形 / 行高
//! - details モードの列幅・列位置（累積 x・右寄せ）
//! - ツリーモードのインデント幅（階層 `level` → x オフセット）
//! - 縦スクロールオフセットと可視範囲 `[first, last]`
//! - ヒットテスト（point → index）
//!
//! DPI スケーリングは呼び出し側（ビュー）が `theme.scale()` で換算した値を
//! [`LayoutMetrics`] に渡す前提で、本層はスケール後のピクセル値だけを扱う。

/// Win32 `RECT` に依存しない幾何矩形。左上原点・`width`/`height` 表現。
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// details モードの列。`ItemRoles` の各テキストフィールドに対応する。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Column {
    /// 表示名（`ItemRoles.name`）。
    Name,
    /// サイズ（`ItemRoles.size_text`）。
    Size,
    /// 種別（`ItemRoles.type_text`）。
    Type,
    /// 更新日時（`ItemRoles.modified_text`）。
    Modified,
    /// 場所（`ItemRoles.location_text`）。検索結果（`search://`）表示時のみ現れる（#653）。
    Location,
}

impl Column {
    /// この列のクリックで適用するソートロール（#540 Phase 2）。ソート非対応の列は `None`。
    /// 場所列（#653）は path ソートロールが未定義のため `None`（ヘッダークリックは無効）。
    pub fn sort_role(self) -> Option<crate::application::item_model::SortRole> {
        use crate::application::item_model::SortRole;
        match self {
            Column::Name => Some(SortRole::Name),
            Column::Size => Some(SortRole::Size),
            Column::Type => Some(SortRole::Type),
            Column::Modified => Some(SortRole::ModifiedTime),
            Column::Location => None,
        }
    }

    /// ソートロールに対応する列（ソートインジケータの描画位置決定に使う, #540 Phase 2）。
    pub fn from_sort_role(role: crate::application::item_model::SortRole) -> Self {
        use crate::application::item_model::SortRole;
        match role {
            SortRole::Name => Column::Name,
            SortRole::Size => Column::Size,
            SortRole::Type => Column::Type,
            SortRole::ModifiedTime => Column::Modified,
        }
    }
}

/// 1 列の定義。幅はスケール後のピクセル値。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct ColumnSpec {
    /// どのロールを表示する列か。
    pub column: Column,
    /// 列幅（px）。
    pub width: i32,
    /// テキストを右寄せするか（サイズ列など）。
    pub right_aligned: bool,
}

/// Layouter の不変な構成。すべてスケール後のピクセル値。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LayoutMetrics {
    /// 1 行の高さ（px）。
    pub row_height: i32,
    /// details ヘッダーの高さ（px）。ヘッダーを持たないなら 0。
    pub header_height: i32,
    /// ツリー 1 階層あたりのインデント幅（px）。
    pub indent_per_level: i32,
    /// 左から並ぶ列の定義列。
    pub columns: Vec<ColumnSpec>,
}

/// インデックスとピクセル座標の対応を計算する。
///
/// 状態は「アイテム件数」「ビューポート高」「縦スクロールオフセット」の 3 つ。
/// 行は上から下へ等高で積み上がり、`header_height` 分だけ下にずれる。
pub struct Layouter {
    metrics: LayoutMetrics,
    item_count: usize,
    /// ビューポート（描画領域）の高さ（px）。ヘッダーを含む全体高。
    viewport_height: i32,
    /// 縦スクロール量（px, 0 以上）。
    scroll_offset: i32,
}

impl Layouter {
    /// 構成を指定して生成する。件数・ビューポート高・スクロール量は 0。
    pub fn new(metrics: LayoutMetrics) -> Self {
        Self {
            metrics,
            item_count: 0,
            viewport_height: 0,
            scroll_offset: 0,
        }
    }

    /// アイテム件数を設定する。スクロール量は新しい最大値に丸められる。
    pub fn set_item_count(&mut self, count: usize) {
        self.item_count = count;
        self.clamp_scroll();
    }

    /// 列定義を差し替える。ツリーモードで唯一の名前列幅をクライアント幅へ追従させる等に使う。
    pub fn set_columns(&mut self, columns: Vec<ColumnSpec>) {
        self.metrics.columns = columns;
    }

    /// ビューポート高（ヘッダー込みの全体高, px）を設定する。
    pub fn set_viewport_height(&mut self, height: i32) {
        self.viewport_height = height.max(0);
        self.clamp_scroll();
    }

    /// 縦スクロールオフセット（px）を設定する。`[0, max_scroll_offset]` に丸める。
    pub fn set_scroll_offset(&mut self, offset: i32) {
        self.scroll_offset = offset.clamp(0, self.max_scroll_offset());
    }

    /// 現在のスクロールオフセット（px）。
    pub fn scroll_offset(&self) -> i32 {
        self.scroll_offset
    }

    /// 全アイテムを積んだときの総コンテンツ高（px, ヘッダーを除く行領域のみ）。
    pub fn content_height(&self) -> i32 {
        (self.item_count as i32) * self.metrics.row_height
    }

    /// 行領域の表示可能高（ビューポート高からヘッダーを除いた分, px）。
    fn rows_viewport_height(&self) -> i32 {
        (self.viewport_height - self.metrics.header_height).max(0)
    }

    /// スクロール可能な最大量（px）。コンテンツが収まりきるなら 0。
    pub fn max_scroll_offset(&self) -> i32 {
        (self.content_height() - self.rows_viewport_height()).max(0)
    }

    /// 現在のスクロール量を有効範囲に丸める。
    fn clamp_scroll(&mut self) {
        self.scroll_offset = self.scroll_offset.clamp(0, self.max_scroll_offset());
    }

    /// 表示順 `index` の行全体（全列）の矩形を返す。範囲外なら `None`。
    ///
    /// `x` は 0（左端）、`width` は全列幅の合計。`y` はヘッダー直下を 0 起点に
    /// スクロール量を引いた値で、画面外（負や下方）になり得る。
    pub fn row_rect(&self, index: usize) -> Option<Rect> {
        if index >= self.item_count {
            return None;
        }
        let y = self.metrics.header_height + (index as i32) * self.metrics.row_height
            - self.scroll_offset;
        Some(Rect {
            x: 0,
            y,
            width: self.total_columns_width(),
            height: self.metrics.row_height,
        })
    }

    /// 全列の合計幅（px）。
    pub fn total_columns_width(&self) -> i32 {
        self.metrics.columns.iter().map(|c| c.width).sum()
    }

    /// 左から `col_index` 番目の列の左端 x（px）。範囲外なら `None`。
    pub fn column_x(&self, col_index: usize) -> Option<i32> {
        if col_index > self.metrics.columns.len() {
            return None;
        }
        Some(
            self.metrics.columns[..col_index]
                .iter()
                .map(|c| c.width)
                .sum(),
        )
    }

    /// 表示順 `index` の行内の `col_index` 番目の列セルの矩形を返す。
    /// 行・列いずれかが範囲外なら `None`。
    pub fn column_rect(&self, index: usize, col_index: usize) -> Option<Rect> {
        let row = self.row_rect(index)?;
        let spec = self.metrics.columns.get(col_index)?;
        let x = self.column_x(col_index)?;
        Some(Rect {
            x,
            y: row.y,
            width: spec.width,
            height: row.height,
        })
    }

    /// ツリー階層 `level` のインデント x オフセット（px）。
    pub fn indent_x(&self, level: u16) -> i32 {
        (level as i32) * self.metrics.indent_per_level
    }

    /// 現在のスクロール状態で可視となる表示順インデックスの半開区間 `[first, last)`。
    ///
    /// 1 行でもビューポートに掛かる行を含む。件数 0、行高 0、
    /// または行描画領域が 0px（`viewport_height <= header_height`）のときは `(0, 0)`。
    pub fn visible_range(&self) -> (usize, usize) {
        let row_h = self.metrics.row_height;
        // 行描画領域が無いと `bottom - 1` が負になり先頭行を誤って可視扱いするため弾く。
        if self.item_count == 0 || row_h <= 0 || self.rows_viewport_height() <= 0 {
            return (0, 0);
        }
        let first = (self.scroll_offset / row_h).max(0) as usize;
        let bottom = self.scroll_offset + self.rows_viewport_height();
        // bottom 直前のピクセルが属する行までを含める。
        let last_inclusive = ((bottom - 1) / row_h) as usize;
        let last = (last_inclusive + 1).min(self.item_count);
        (first.min(self.item_count), last)
    }

    /// ビューポート座標 `(x, y)`（左上原点）に対応する表示順インデックスを返す。
    ///
    /// ヘッダー領域・行のない余白・横方向の列幅外は `None`。
    pub fn hit_test(&self, x: i32, y: i32) -> Option<usize> {
        // ヘッダー領域や列幅の外は対象外。
        if y < self.metrics.header_height || x < 0 || x >= self.total_columns_width() {
            return None;
        }
        let row_h = self.metrics.row_height;
        if row_h <= 0 {
            return None;
        }
        let content_y = y - self.metrics.header_height + self.scroll_offset;
        if content_y < 0 {
            return None;
        }
        let index = (content_y / row_h) as usize;
        if index < self.item_count {
            Some(index)
        } else {
            None
        }
    }

    /// `index` 行全体が見えるための最小スクロールオフセット（px）を返す。
    ///
    /// 現在位置で既に全体が見えているならそのまま返す。フォーカス移動時の
    /// スクロール追従（`ensure_visible` 相当）に使う。
    pub fn offset_to_reveal(&self, index: usize) -> i32 {
        let row_top = (index as i32) * self.metrics.row_height;
        let row_bottom = row_top + self.metrics.row_height;
        let view = self.rows_viewport_height();
        let mut offset = self.scroll_offset;
        if row_top < offset {
            offset = row_top;
        } else if row_bottom > offset + view {
            offset = row_bottom - view;
        }
        offset.clamp(0, self.max_scroll_offset())
    }

    /// ビューポート座標 `x` がどの列に属するかを返す。列幅外なら `None`。
    pub fn hit_test_column(&self, x: i32) -> Option<usize> {
        if x < 0 {
            return None;
        }
        let mut left = 0;
        for (i, spec) in self.metrics.columns.iter().enumerate() {
            if x < left + spec.width {
                return Some(i);
            }
            left += spec.width;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics() -> LayoutMetrics {
        LayoutMetrics {
            row_height: 20,
            header_height: 24,
            indent_per_level: 16,
            columns: vec![
                ColumnSpec {
                    column: Column::Name,
                    width: 200,
                    right_aligned: false,
                },
                ColumnSpec {
                    column: Column::Size,
                    width: 100,
                    right_aligned: true,
                },
                ColumnSpec {
                    column: Column::Type,
                    width: 100,
                    right_aligned: false,
                },
                ColumnSpec {
                    column: Column::Modified,
                    width: 150,
                    right_aligned: false,
                },
            ],
        }
    }

    fn layouter() -> Layouter {
        let mut l = Layouter::new(metrics());
        l.set_item_count(100);
        l.set_viewport_height(224); // ヘッダー24 + 行領域200(=10行)
        l
    }

    #[test]
    fn row_rect_stacks_below_header() {
        let l = layouter();
        // index 0: ヘッダー直下、スクロール 0。
        assert_eq!(
            l.row_rect(0),
            Some(Rect {
                x: 0,
                y: 24,
                width: 550,
                height: 20
            })
        );
        // index 3: 24 + 3*20 = 84。
        assert_eq!(l.row_rect(3).unwrap().y, 84);
    }

    #[test]
    fn row_rect_out_of_range_is_none() {
        let l = layouter();
        assert!(l.row_rect(100).is_none());
        assert!(l.row_rect(999).is_none());
    }

    #[test]
    fn row_rect_shifts_with_scroll() {
        let mut l = layouter();
        l.set_scroll_offset(50);
        // index 0: 24 - 50 = -26（画面上方に隠れる）。
        assert_eq!(l.row_rect(0).unwrap().y, -26);
    }

    #[test]
    fn column_x_is_cumulative() {
        let l = layouter();
        assert_eq!(l.column_x(0), Some(0));
        assert_eq!(l.column_x(1), Some(200));
        assert_eq!(l.column_x(2), Some(300));
        assert_eq!(l.column_x(3), Some(400));
        // 末尾の次（合計幅）まで許容。
        assert_eq!(l.column_x(4), Some(550));
        assert_eq!(l.column_x(5), None);
    }

    #[test]
    fn column_rect_matches_row_and_column() {
        let l = layouter();
        let size_cell = l.column_rect(0, 1).unwrap();
        assert_eq!(
            size_cell,
            Rect {
                x: 200,
                y: 24,
                width: 100,
                height: 20
            }
        );
        assert!(l.column_rect(0, 4).is_none());
    }

    #[test]
    fn indent_scales_with_level() {
        let l = layouter();
        assert_eq!(l.indent_x(0), 0);
        assert_eq!(l.indent_x(1), 16);
        assert_eq!(l.indent_x(3), 48);
    }

    #[test]
    fn content_and_max_scroll() {
        let l = layouter();
        assert_eq!(l.content_height(), 2000); // 100 * 20
        // 行領域 200 → 最大スクロール 1800。
        assert_eq!(l.max_scroll_offset(), 1800);
    }

    #[test]
    fn scroll_is_clamped() {
        let mut l = layouter();
        l.set_scroll_offset(99999);
        assert_eq!(l.scroll_offset(), 1800);
        l.set_scroll_offset(-10);
        assert_eq!(l.scroll_offset(), 0);
    }

    #[test]
    fn max_scroll_zero_when_content_fits() {
        let mut l = Layouter::new(metrics());
        l.set_item_count(3);
        l.set_viewport_height(224); // 行領域200 > 3行(60)
        assert_eq!(l.max_scroll_offset(), 0);
    }

    #[test]
    fn visible_range_at_top() {
        let l = layouter();
        // 行領域200 / 行高20 = 10 行ちょうど。
        assert_eq!(l.visible_range(), (0, 10));
    }

    #[test]
    fn visible_range_with_partial_rows() {
        let mut l = layouter();
        l.set_scroll_offset(10); // 1行目が半分隠れる
        let (first, last) = l.visible_range();
        // first: 10/20 = 0。bottom = 10+200 = 210 → (210-1)/20 = 10 → last = 11。
        assert_eq!((first, last), (0, 11));
    }

    #[test]
    fn visible_range_scrolled_to_bottom() {
        let mut l = layouter();
        l.set_scroll_offset(1800); // 末尾
        let (first, last) = l.visible_range();
        // first = 1800/20 = 90。末尾 100 まで。
        assert_eq!((first, last), (90, 100));
    }

    #[test]
    fn visible_range_empty_when_no_items() {
        let mut l = Layouter::new(metrics());
        l.set_viewport_height(224);
        assert_eq!(l.visible_range(), (0, 0));
    }

    #[test]
    fn visible_range_empty_when_no_row_area() {
        let mut l = Layouter::new(metrics());
        l.set_item_count(100);
        // ビューポートがヘッダー以下 → 行描画領域 0px。
        l.set_viewport_height(24);
        assert_eq!(l.visible_range(), (0, 0));
        l.set_viewport_height(10);
        assert_eq!(l.visible_range(), (0, 0));
    }

    #[test]
    fn hit_test_maps_point_to_index() {
        let l = layouter();
        // ヘッダー直下の最初の行。
        assert_eq!(l.hit_test(10, 24), Some(0));
        // index 0 行の下端直前。
        assert_eq!(l.hit_test(10, 43), Some(0));
        // index 1 行の先頭。
        assert_eq!(l.hit_test(10, 44), Some(1));
    }

    #[test]
    fn hit_test_in_header_is_none() {
        let l = layouter();
        assert!(l.hit_test(10, 0).is_none());
        assert!(l.hit_test(10, 23).is_none());
    }

    #[test]
    fn hit_test_outside_columns_is_none() {
        let l = layouter();
        assert!(l.hit_test(-1, 24).is_none());
        assert!(l.hit_test(550, 24).is_none()); // 合計幅は排他
        assert!(l.hit_test(600, 24).is_none());
    }

    #[test]
    fn hit_test_below_last_row_is_none() {
        let mut l = Layouter::new(metrics());
        l.set_item_count(3);
        l.set_viewport_height(224);
        // 3 行(60px) の下、行のない余白。
        assert!(l.hit_test(10, 24 + 60).is_none());
    }

    #[test]
    fn hit_test_respects_scroll() {
        let mut l = layouter();
        l.set_scroll_offset(40); // 2行分スクロール
        // ヘッダー直下は index 2 になる。
        assert_eq!(l.hit_test(10, 24), Some(2));
    }

    #[test]
    fn offset_to_reveal_scrolls_into_view() {
        let mut l = layouter(); // 100件, 行領域200px(=10行), 行高20
        // 先頭付近は既に見えているので動かない。
        assert_eq!(l.offset_to_reveal(0), 0);
        assert_eq!(l.offset_to_reveal(9), 0);
        // index 10 は下にはみ出す → 下端に合わせる。bottom=11*20=220, view=200 → 20。
        assert_eq!(l.offset_to_reveal(10), 20);
        // 下方スクロール中に上方の行へ → 上端に合わせる。
        l.set_scroll_offset(400);
        assert_eq!(l.offset_to_reveal(5), 100); // row_top = 5*20
        // 末尾は最大スクロール量で止まる。
        assert_eq!(l.offset_to_reveal(99), 1800);
    }

    #[test]
    fn location_column_is_not_sortable() {
        use crate::application::item_model::SortRole;
        // 場所列（#653）はソートロールを持たない（ヘッダークリック無効）。他4列は Some。
        assert_eq!(Column::Location.sort_role(), None);
        assert_eq!(Column::Name.sort_role(), Some(SortRole::Name));
        assert_eq!(Column::Size.sort_role(), Some(SortRole::Size));
        assert_eq!(Column::Type.sort_role(), Some(SortRole::Type));
        assert_eq!(Column::Modified.sort_role(), Some(SortRole::ModifiedTime));
    }

    #[test]
    fn hit_test_column_maps_x_to_column() {
        let l = layouter();
        assert_eq!(l.hit_test_column(0), Some(0));
        assert_eq!(l.hit_test_column(199), Some(0));
        assert_eq!(l.hit_test_column(200), Some(1));
        assert_eq!(l.hit_test_column(300), Some(2));
        assert_eq!(l.hit_test_column(549), Some(3));
        assert_eq!(l.hit_test_column(550), None);
        assert_eq!(l.hit_test_column(-1), None);
    }
}
