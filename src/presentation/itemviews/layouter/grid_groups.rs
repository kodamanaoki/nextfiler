//! グリッド表示（#535）にグループ見出しを挟むときの縦方向の幾何（#1291）。
//!
//! # なぜ [`GroupLayout`] をそのまま使えないのか
//!
//! 詳細表示の [`GroupLayout`] は「1 行 = 1 アイテム、見出しも 1 行」という**等高の行モデル**で、
//! 行番号 → y は `row * row_height` の一次式で済む。グリッドはそうならない:
//!
//! - 1 セル行に `cols` 件が載るので、グループ 1 つが占めるのは `ceil(件数 / cols)` セル行。
//! - 見出し帯の高さはセル高と違う（セルはサムネイル 1 枚ぶんの高さがある）。
//!
//! つまり行番号を通した一次式が成立しないので、**グループごとに上端 y を前計算**して持つ。
//! グループ数は高々数十なので、構成のたびに全ブロックを組み直しても支配的にはならない。
//!
//! # 不変条件
//!
//! - ブロックは「先頭の非グループブロック（`..`。無ければ省略）→ グループごとに
//!   『見出し帯 + セル行群』」の順に**隙間なく**積む。`top` は狭義単調増加。
//! - 可視 index は先頭ブロックから順に連続して増える。y も index について単調なので、
//!   ある y 区間に掛かる可視 index は**連続した半開区間**になる（[`Self::visible_index_range`]）。
//! - 折りたたみ中のグループは可視アイテム 0 件＝セル行 0 で、見出し帯だけを占める。
//!   隠れた index を作らない #880 の設計はグリッドでもそのまま効く。

use super::{GridSpot, GroupLayout, Rect};

/// ブロック 1 つ（先頭の非グループ群、またはグループ 1 つ）。
#[derive(Clone, PartialEq, Eq, Debug)]
struct Block {
    /// このブロックの先頭アイテムの可視 index。
    start: usize,
    /// 可視アイテム数（折りたたみ中のグループは 0）。
    len: usize,
    /// セル行数（`ceil(len / cols)`）。
    rows: usize,
    /// ブロック上端 y（見出しを持つなら見出し帯の上端）。
    top: i32,
    /// セル領域の上端 y（見出しを持つなら `top + header_height`）。
    cells_top: i32,
    /// 見出し帯を持つか。先頭の非グループブロックだけが `false`。
    header: bool,
}

impl Block {
    /// セル領域の下端 y（＝ブロックの下端）。
    fn bottom(&self, cell_height: i32) -> i32 {
        self.cells_top + self.rows as i32 * cell_height
    }
}

/// グリッドでグループ表示中の幾何。座標はすべて**コンテンツ座標**（スクロール前・上端 0 起点）で、
/// スクロール量の減算は呼び出し側（[`Layouter`](super::Layouter)）が行う。
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct GridGroupGeometry {
    /// 1 セル行あたりの列数（1 以上）。
    cols: usize,
    /// セル幅（px, 1 以上）。
    cell_width: i32,
    /// セル高（px, 1 以上）。
    cell_height: i32,
    /// 見出し帯の高さ（px）。
    header_height: i32,
    /// 見出しを持つ最初のブロックの位置。先頭の非グループブロックがあれば 1、無ければ 0。
    /// グループ位置 `g` ↔ ブロック位置 `g + first_group_block`。
    first_group_block: usize,
    blocks: Vec<Block>,
    /// 全ブロックを積んだ総高（px）。
    total_height: i32,
}

impl GridGroupGeometry {
    /// 詳細表示と同じグループ行構成から、グリッドのブロック幾何を組む。
    ///
    /// `cols` / `cell_width` / `cell_height` は 1 以上へ丸める（0 除算とゼロ高ブロックの回避）。
    pub(super) fn new(
        groups: &GroupLayout,
        cols: usize,
        cell_width: i32,
        cell_height: i32,
        header_height: i32,
    ) -> Self {
        let cols = cols.max(1);
        let cell_width = cell_width.max(1);
        let cell_height = cell_height.max(1);
        let header_height = header_height.max(0);

        let mut blocks = Vec::with_capacity(groups.lens.len() + 1);
        let mut y = 0;
        // 先頭の非グループ行（`..`）は見出しを持たない独立ブロック。詳細表示で `..` が
        // どのグループにも属さない単独行なのと同じ扱い（#880 の並び順の規約）。
        if groups.leading > 0 {
            let rows = groups.leading.div_ceil(cols);
            blocks.push(Block {
                start: 0,
                len: groups.leading,
                rows,
                top: 0,
                cells_top: 0,
                header: false,
            });
            y = rows as i32 * cell_height;
        }
        let first_group_block = blocks.len();
        for (g, &len) in groups.lens.iter().enumerate() {
            let rows = len.div_ceil(cols);
            blocks.push(Block {
                start: groups.starts[g],
                len,
                rows,
                top: y,
                cells_top: y + header_height,
                header: true,
            });
            y += header_height + rows as i32 * cell_height;
        }

        Self {
            cols,
            cell_width,
            cell_height,
            header_height,
            first_group_block,
            blocks,
            total_height: y,
        }
    }

    /// 全ブロックを積んだ総高（px）。
    pub(super) fn content_height(&self) -> i32 {
        self.total_height
    }

    /// 可視 index `index` のセル矩形（コンテンツ座標）。範囲外なら `None`。
    pub(super) fn cell_rect(&self, index: usize) -> Option<Rect> {
        let block = self.blocks.get(self.block_index_of(index)?)?;
        let local = index - block.start;
        Some(Rect {
            x: (local % self.cols) as i32 * self.cell_width,
            y: block.cells_top + (local / self.cols) as i32 * self.cell_height,
            width: self.cell_width,
            height: self.cell_height,
        })
    }

    /// グループ `g` の見出し帯の矩形（コンテンツ座標）。`width` は呼び出し側が差し替える。
    pub(super) fn header_rect(&self, g: usize) -> Option<Rect> {
        let block = self.blocks.get(g.checked_add(self.first_group_block)?)?;
        Some(Rect {
            x: 0,
            y: block.top,
            width: 0,
            height: self.header_height,
        })
    }

    /// コンテンツ座標 `(x, y)` にある可視 index。見出し帯・セルの無い余白は `None`。
    pub(super) fn hit_test(&self, x: i32, y: i32) -> Option<usize> {
        if x < 0 || y < 0 {
            return None;
        }
        let col = (x / self.cell_width) as usize;
        // 最終列より右（幅がセル幅で割り切れないときの右余白）にセルは無い。
        if col >= self.cols {
            return None;
        }
        let block = self.blocks.get(self.block_index_at_y(y)?)?;
        if y < block.cells_top {
            return None; // 見出し帯（`header_at` の領分）
        }
        let row = ((y - block.cells_top) / self.cell_height) as usize;
        let local = row.checked_mul(self.cols)?.checked_add(col)?;
        (local < block.len).then(|| block.start + local)
    }

    /// コンテンツ座標 `y` にある見出しのグループ位置。見出し帯でなければ `None`。
    ///
    /// **x は見ない**（詳細表示の [`hit_test_group_header`](super::Layouter::hit_test_group_header)
    /// と同じく、見出しはクライアント幅いっぱいに描くため）。
    pub(super) fn header_at(&self, y: i32) -> Option<usize> {
        if y < 0 {
            return None;
        }
        let bi = self.block_index_at_y(y)?;
        let block = self.blocks.get(bi)?;
        if !block.header || y >= block.cells_top {
            return None;
        }
        bi.checked_sub(self.first_group_block)
    }

    /// コンテンツ座標の縦区間 `[top, bottom)` に掛かる可視 index の半開区間。
    ///
    /// 可視 index は index について y が単調なので連続する（モジュール冒頭「不変条件」）。
    pub(super) fn visible_index_range(&self, top: i32, bottom: i32) -> (usize, usize) {
        let mut range: Option<(usize, usize)> = None;
        for block in &self.blocks {
            let Some((first_row, last_row)) = self.rows_in_span(block, top, bottom) else {
                continue;
            };
            let first = block.start + first_row * self.cols;
            let last = (block.start + (last_row + 1) * self.cols).min(block.start + block.len);
            range = Some(match range {
                Some((f, _)) => (f, last),
                None => (first, last),
            });
        }
        range.unwrap_or((0, 0))
    }

    /// コンテンツ座標の縦区間 `[top, bottom)` に掛かるグループ位置の半開区間。
    ///
    /// 見出し帯だけが掛かるグループも含める（見出しを描くための範囲なので、
    /// セル行が 1 行も見えていなくても見出しは描く必要がある）。
    pub(super) fn visible_group_range(&self, top: i32, bottom: i32) -> (usize, usize) {
        let mut range: Option<(usize, usize)> = None;
        for (bi, block) in self.blocks.iter().enumerate().skip(self.first_group_block) {
            if block.bottom(self.cell_height) <= top || block.top >= bottom {
                continue;
            }
            let g = bi - self.first_group_block;
            range = Some(match range {
                Some((first, _)) => (first, g + 1),
                None => (g, g + 1),
            });
        }
        range.unwrap_or((0, 0))
    }

    /// コンテンツ座標の矩形 `rect` と交差する可視 index を昇順で返す（#838 ラバーバンド）。
    /// 見出し帯には項目が無いので自然に外れる。
    pub(super) fn indices_in_rect(&self, rect: Rect) -> Vec<usize> {
        let right = rect.x.saturating_add(rect.width);
        let bottom = rect.y.saturating_add(rect.height);
        if right <= 0 || bottom <= 0 {
            return Vec::new();
        }
        let first_col = (rect.x.max(0) / self.cell_width) as usize;
        if first_col >= self.cols {
            return Vec::new();
        }
        let last_col = (((right - 1) / self.cell_width) as usize).min(self.cols - 1);

        let mut out = Vec::new();
        for block in &self.blocks {
            let Some((first_row, last_row)) = self.rows_in_span(block, rect.y, bottom) else {
                continue;
            };
            for row in first_row..=last_row {
                for col in first_col..=last_col {
                    let local = row * self.cols + col;
                    if local < block.len {
                        out.push(block.start + local);
                    }
                }
            }
        }
        out
    }

    /// 可視 index `index` の 1 つ上の行き先（#1291）。
    ///
    /// 同じ列を保ったまま 1 セル行ぶん上がり、ブロックの先頭行まで来たら**その見出しへ乗る**。
    /// 見出しはグリッドで折りたたみ操作へ入る唯一のキーボード経路なので、上下移動の停留点にする
    /// （詳細表示は ← が入口なので見出しを飛ばす。#1292）。先頭の非グループブロックの先頭行より
    /// 上には行き先が無い。
    pub(super) fn neighbor_up(&self, index: usize) -> Option<GridSpot> {
        let bi = self.block_index_of(index)?;
        let block = self.blocks.get(bi)?;
        let local = index - block.start;
        match local.checked_sub(self.cols) {
            Some(above) => Some(GridSpot::Item(block.start + above)),
            None if block.header => Some(GridSpot::Header(bi - self.first_group_block)),
            None => None,
        }
    }

    /// 可視 index `index` の 1 つ下の行き先（#1291）。[`Self::neighbor_up`] の対称。
    ///
    /// 同じ列の 1 セル行下へ進み、そのブロックの末尾行が欠けている（列数に満たない）ときは
    /// 末尾アイテムへ丸める。ブロックを出るときは次のグループの見出しへ乗る。
    pub(super) fn neighbor_down(&self, index: usize) -> Option<GridSpot> {
        let bi = self.block_index_of(index)?;
        let block = self.blocks.get(bi)?;
        let local = index - block.start;
        let below = local + self.cols;
        if below / self.cols < block.rows {
            // 末尾行が欠けていても、その行の最後のアイテムまでは落ちる。
            return Some(GridSpot::Item(block.start + below.min(block.len - 1)));
        }
        let next = self.blocks.get(bi + 1)?;
        if next.header {
            Some(GridSpot::Header(bi + 1 - self.first_group_block))
        } else {
            // 見出しを持たないのは先頭ブロックだけなので、ここへは来ない。届いても破綻させない。
            (next.len > 0).then_some(GridSpot::Item(next.start))
        }
    }

    /// 見出し `g` の 1 つ下の行き先（#1291）。
    ///
    /// 展開中なら自分の先頭セル、畳んでいてセル行を持たないなら**次のグループの見出し**。
    /// ここで次の見出しを飛ばして「その先のアイテム」へ送ると、↓ で辿れない見出しができ、
    /// **全グループを畳んだ状態では 1 つ目の見出しから下へ進めなくなる**（可視アイテムが
    /// 1 件も無いため）。
    pub(super) fn neighbor_down_from_header(&self, g: usize) -> Option<GridSpot> {
        let bi = g.checked_add(self.first_group_block)?;
        let block = self.blocks.get(bi)?;
        if block.rows > 0 {
            return Some(GridSpot::Item(block.start));
        }
        // 見出しを持たないのは先頭ブロックだけなので、`bi + 1` は必ずグループのブロック。
        self.blocks.get(bi + 1).map(|_| GridSpot::Header(g + 1))
    }

    /// 見出し `g` の 1 つ上の行き先（#1291）。[`Self::neighbor_down_from_header`] の対称。
    ///
    /// 直前のブロックにアイテムがあればその末尾アイテム、無ければ（畳んだグループなら）その見出し。
    /// 先頭ブロックより上には行き先が無い。
    pub(super) fn neighbor_up_from_header(&self, g: usize) -> Option<GridSpot> {
        let bi = g.checked_add(self.first_group_block)?;
        if bi >= self.blocks.len() {
            return None;
        }
        let prev = self.blocks.get(bi.checked_sub(1)?)?;
        if prev.len > 0 {
            return Some(GridSpot::Item(prev.start + prev.len - 1));
        }
        // アイテムを持たないブロックは畳んだグループだけ（先頭ブロックは `leading > 0` の
        // ときしか作らない）。
        g.checked_sub(1).map(GridSpot::Header)
    }

    /// 可視 index `index` が属するブロックの位置。範囲外なら `None`。
    ///
    /// `start` は非減少で、折りたたみ中のブロックは直後のブロックと同値になる。「同値なら後ろを
    /// 採る」ことで、アイテムを持たないブロックを選ばずに済む（[`GroupLayout::group_of_index`] と
    /// 同じ理屈）。
    fn block_index_of(&self, index: usize) -> Option<usize> {
        let bi = self
            .blocks
            .partition_point(|b| b.start <= index)
            .checked_sub(1)?;
        let block = &self.blocks[bi];
        (index < block.start + block.len).then_some(bi)
    }

    /// コンテンツ座標 `y` にあるブロックの位置。総高の外なら `None`。
    fn block_index_at_y(&self, y: i32) -> Option<usize> {
        if y < 0 || y >= self.total_height {
            return None;
        }
        // `top` は狭義単調増加なので二分探索できる。
        self.blocks.partition_point(|b| b.top <= y).checked_sub(1)
    }

    /// ブロック `block` のセル行のうち、縦区間 `[top, bottom)` に掛かる行番号の閉区間。
    /// 1 行も掛からない（セル行 0 のブロックを含む）なら `None`。
    fn rows_in_span(&self, block: &Block, top: i32, bottom: i32) -> Option<(usize, usize)> {
        if block.rows == 0 {
            return None;
        }
        let cells_bottom = block.bottom(self.cell_height);
        if cells_bottom <= top || block.cells_top >= bottom {
            return None;
        }
        let first = (((top - block.cells_top).max(0)) / self.cell_height) as usize;
        let last = ((((bottom - 1).min(cells_bottom - 1) - block.cells_top) / self.cell_height)
            as usize)
            .min(block.rows - 1);
        (first <= last).then_some((first, last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `..` 1 件 ＋ 3 グループ（5 件 / 折りたたみ 0 件 / 3 件）を 3 列・セル 100x120・
    /// 見出し 20px で積んだ幾何。
    ///
    /// ```text
    /// y=  0  [ .. ]                        先頭ブロック（1 セル行）
    /// y=120  === グループ0 見出し ===        20px
    /// y=140  [1][2][3]                     セル行
    /// y=260  [4][5]                        セル行（末尾は欠け）
    /// y=380  === グループ1 見出し ===        折りたたみ中＝セル行なし
    /// y=400  === グループ2 見出し ===
    /// y=420  [6][7][8]
    /// y=540  総高
    /// ```
    fn geometry() -> GridGroupGeometry {
        GridGroupGeometry::new(&GroupLayout::new(1, vec![5, 0, 3]), 3, 100, 120, 20)
    }

    #[test]
    fn blocks_stack_headers_and_cell_rows_without_gaps() {
        let g = geometry();
        assert_eq!(g.content_height(), 540);
        // 先頭の `..` はセル行 1 行ぶんを占める（見出しは持たない）。
        assert_eq!(g.cell_rect(0).unwrap().y, 0);
        assert_eq!(g.header_rect(0).unwrap().y, 120);
        assert_eq!(g.cell_rect(1).unwrap().y, 140);
        assert_eq!(g.cell_rect(3).unwrap().x, 200, "セル行の 3 列目");
        assert_eq!(g.cell_rect(4).unwrap().y, 260, "2 セル行目へ折り返す");
        assert_eq!(g.cell_rect(4).unwrap().x, 0);
        // 折りたたみ中のグループは見出し帯だけを占め、直後のグループがすぐ続く。
        assert_eq!(g.header_rect(1).unwrap().y, 380);
        assert_eq!(g.header_rect(2).unwrap().y, 400);
        assert_eq!(g.cell_rect(6).unwrap().y, 420);
        assert!(g.cell_rect(9).is_none(), "件数外");
        assert!(g.header_rect(3).is_none(), "グループ範囲外");
    }

    #[test]
    fn hit_test_separates_cells_from_header_bands() {
        let g = geometry();
        assert_eq!(g.hit_test(10, 10), Some(0), "`..`");
        assert_eq!(g.hit_test(10, 125), None, "グループ0の見出し帯");
        assert_eq!(g.hit_test(10, 145), Some(1));
        assert_eq!(g.hit_test(210, 145), Some(3), "3 列目");
        assert_eq!(g.hit_test(210, 265), None, "末尾行の欠けた列");
        assert_eq!(g.hit_test(10, 385), None, "折りたたみ中の見出し帯");
        assert_eq!(g.hit_test(10, 425), Some(6));
        assert_eq!(g.hit_test(10, 540), None, "総高の外");
        assert_eq!(g.hit_test(310, 145), None, "最終列より右の余白");
    }

    #[test]
    fn header_hit_test_ignores_x_and_only_matches_the_band() {
        let g = geometry();
        assert_eq!(g.header_at(120), Some(0));
        assert_eq!(g.header_at(139), Some(0));
        assert_eq!(g.header_at(140), None, "セル行の先頭");
        assert_eq!(g.header_at(385), Some(1), "折りたたみ中でも掴める");
        assert_eq!(g.header_at(405), Some(2));
        assert_eq!(g.header_at(10), None, "先頭ブロックに見出しは無い");
    }

    #[test]
    fn visible_index_range_is_contiguous_across_blocks() {
        let g = geometry();
        // 先頭ブロックのセル行だけ。
        assert_eq!(g.visible_index_range(0, 120), (0, 1));
        // `..` の行 〜 グループ0 の 1 セル行目。見出し帯は index を持たないので飛ばされる。
        assert_eq!(g.visible_index_range(0, 260), (0, 4));
        // 見出し帯 2 本だけに掛かる区間は空。
        assert_eq!(g.visible_index_range(380, 420), (0, 0));
        // グループ0 の 2 セル行目（index 4, 5）からグループ2 の末尾まで。
        assert_eq!(g.visible_index_range(260, 540), (4, 9));
    }

    #[test]
    fn visible_group_range_covers_headers_even_without_cells() {
        let g = geometry();
        assert_eq!(g.visible_group_range(0, 120), (0, 0), "先頭ブロックのみ");
        assert_eq!(g.visible_group_range(0, 200), (0, 1));
        // 折りたたみ中のグループも見出しを描くため範囲に入る。
        assert_eq!(g.visible_group_range(380, 400), (1, 2));
        assert_eq!(g.visible_group_range(300, 540), (0, 3));
    }

    #[test]
    fn indices_in_rect_picks_cells_and_skips_header_bands() {
        let g = geometry();
        // 見出し帯だけを囲むと空。
        assert!(
            g.indices_in_rect(Rect {
                x: 0,
                y: 120,
                width: 300,
                height: 20
            })
            .is_empty()
        );
        // グループ0 の 2 セル行を丸ごと囲む。
        assert_eq!(
            g.indices_in_rect(Rect {
                x: 0,
                y: 140,
                width: 300,
                height: 240
            }),
            vec![1, 2, 3, 4, 5]
        );
        // 左端 1 列だけを縦に貫くと、各ブロックの 1 列目だけが取れる。
        assert_eq!(
            g.indices_in_rect(Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 540
            }),
            vec![0, 1, 4, 6]
        );
        // 折りたたみ中の見出しを跨いでも、拾うのはセルだけ。
        assert_eq!(
            g.indices_in_rect(Rect {
                x: 0,
                y: 260,
                width: 300,
                height: 280
            }),
            vec![4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn vertical_navigation_stops_at_headers_and_clamps_short_rows() {
        let g = geometry();
        // グループ0 の 1 セル行目から下は、末尾行が欠けていても同じ列 → 落ちる先が無ければ末尾へ。
        assert_eq!(g.neighbor_down(1), Some(GridSpot::Item(4)));
        assert_eq!(g.neighbor_down(2), Some(GridSpot::Item(5)));
        assert_eq!(
            g.neighbor_down(3),
            Some(GridSpot::Item(5)),
            "3 列目の下は欠けているので末尾アイテムへ丸める"
        );
        // ブロックの先頭行から上は自分の見出しへ。
        assert_eq!(g.neighbor_up(1), Some(GridSpot::Header(0)));
        assert_eq!(g.neighbor_up(4), Some(GridSpot::Item(1)));
        // ブロックの末尾行から下は次のグループの見出しへ（畳んだグループも停留点になる）。
        assert_eq!(g.neighbor_down(4), Some(GridSpot::Header(1)));
        assert_eq!(g.neighbor_down(8), None, "最終ブロックの末尾行");
        // 先頭ブロック（`..`）は見出しを持たないので上には行けない。
        assert_eq!(g.neighbor_up(0), None);
        assert_eq!(g.neighbor_down(0), Some(GridSpot::Header(0)));
    }

    /// 見出しからの上下も**見出しを停留点として辿る**。畳んだグループを跨いで
    /// 「その先のアイテム」へ飛ぶと、↓ で辿り着けない見出しができる。
    #[test]
    fn vertical_navigation_from_a_header_visits_every_header() {
        let g = geometry();
        // 展開中のグループ 0: ↓ は自分の先頭セル、↑ は先頭ブロック（`..`）の末尾。
        assert_eq!(g.neighbor_down_from_header(0), Some(GridSpot::Item(1)));
        assert_eq!(g.neighbor_up_from_header(0), Some(GridSpot::Item(0)));
        // 畳んだグループ 1: ↓ は次のグループの見出し（その先頭セルではない）。
        assert_eq!(g.neighbor_down_from_header(1), Some(GridSpot::Header(2)));
        // ↑ は直前のグループ 0 の末尾アイテム。
        assert_eq!(g.neighbor_up_from_header(1), Some(GridSpot::Item(5)));
        // 畳んだグループの直後の見出しから ↑ は、その畳んだ見出しへ戻る（往復が成立する）。
        assert_eq!(g.neighbor_up_from_header(2), Some(GridSpot::Header(1)));
        assert_eq!(g.neighbor_down_from_header(2), Some(GridSpot::Item(6)));
        // 末尾のグループより下、範囲外は行き先無し。
        assert_eq!(g.neighbor_down_from_header(3), None);
        assert_eq!(g.neighbor_up_from_header(3), None);
    }

    /// 全グループを畳むと可視アイテムは `..` だけになる。見出しどうしが繋がっていないと、
    /// ここで 1 つ目の見出しから先へ進めなくなる。
    #[test]
    fn headers_stay_reachable_when_every_group_is_collapsed() {
        let g = GridGroupGeometry::new(&GroupLayout::new(1, vec![0, 0, 0]), 3, 100, 120, 20);
        assert_eq!(g.neighbor_down_from_header(0), Some(GridSpot::Header(1)));
        assert_eq!(g.neighbor_down_from_header(1), Some(GridSpot::Header(2)));
        assert_eq!(g.neighbor_down_from_header(2), None, "末尾");
        assert_eq!(g.neighbor_up_from_header(2), Some(GridSpot::Header(1)));
        assert_eq!(g.neighbor_up_from_header(1), Some(GridSpot::Header(0)));
        assert_eq!(
            g.neighbor_up_from_header(0),
            Some(GridSpot::Item(0)),
            "`..`"
        );
        // `..` すら無ければ先頭の見出しより上には何も無い。
        let bare = GridGroupGeometry::new(&GroupLayout::new(0, vec![0, 0]), 3, 100, 120, 20);
        assert_eq!(bare.neighbor_up_from_header(0), None);
        assert_eq!(bare.neighbor_down_from_header(0), Some(GridSpot::Header(1)));
    }

    /// 列数が変わるとブロックの高さが変わる＝同じ index でも別の位置に来る。
    #[test]
    fn changing_the_column_count_reflows_every_block() {
        let wide = GridGroupGeometry::new(&GroupLayout::new(1, vec![5, 0, 3]), 5, 100, 120, 20);
        // グループ0 は 5 件が 1 セル行に収まる。
        assert_eq!(wide.cell_rect(5).unwrap().y, 140);
        assert_eq!(wide.header_rect(1).unwrap().y, 260);
        assert_eq!(wide.content_height(), 420);
        // 1 列に潰しても破綻しない。
        let narrow = GridGroupGeometry::new(&GroupLayout::new(1, vec![5, 0, 3]), 1, 100, 120, 20);
        assert_eq!(
            narrow.content_height(),
            120 + 20 + 5 * 120 + 20 + 20 + 3 * 120
        );
    }

    /// `..` の無い一覧（検索結果など）では、先頭ブロックが無く row 0 が見出し。
    #[test]
    fn without_a_leading_block_the_first_header_sits_at_the_top() {
        let g = GridGroupGeometry::new(&GroupLayout::new(0, vec![2, 2]), 2, 100, 120, 20);
        assert_eq!(g.header_rect(0).unwrap().y, 0);
        assert_eq!(g.cell_rect(0).unwrap().y, 20);
        assert_eq!(g.header_rect(1).unwrap().y, 140);
        assert_eq!(g.neighbor_up(0), Some(GridSpot::Header(0)));
        assert_eq!(g.neighbor_down(1), Some(GridSpot::Header(1)));
        assert_eq!(g.content_height(), 280);
    }

    /// 全グループが畳まれると見出し帯だけが積まれ、アイテムはどこにも無い。
    #[test]
    fn fully_collapsed_groups_leave_only_header_bands() {
        let g = GridGroupGeometry::new(&GroupLayout::new(0, vec![0, 0]), 3, 100, 120, 20);
        assert_eq!(g.content_height(), 40);
        assert_eq!(g.visible_index_range(0, 40), (0, 0));
        assert_eq!(g.visible_group_range(0, 40), (0, 2));
        assert_eq!(g.header_at(0), Some(0));
        assert_eq!(g.header_at(20), Some(1));
        assert!(g.hit_test(10, 10).is_none());
        assert!(
            g.indices_in_rect(Rect {
                x: 0,
                y: 0,
                width: 300,
                height: 40
            })
            .is_empty()
        );
    }
}
