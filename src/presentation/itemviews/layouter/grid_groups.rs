//! The vertical geometry used when group headings are interleaved in the grid view (#535) (#1291).
//!
//! # Why [`GroupLayout`] cannot be used as is
//!
//! The Details view's [`GroupLayout`] is a **uniform-height row model** of "1 row = 1 item, and a
//! heading is also 1 row", so row number → y needs only the linear expression `row * row_height`.
//! The grid does not work that way:
//!
//! - One cell row holds `cols` items, so one group occupies `ceil(item count / cols)` cell rows.
//! - The height of the heading band differs from the cell height (a cell is as tall as one
//!   thumbnail).
//!
//! So a linear expression through the row number does not hold, and the **top y is precomputed for
//! each group** and kept. The number of groups is at most a few dozen, so rebuilding all blocks on
//! every layout does not become dominant.
//!
//! # Invariants
//!
//! - Blocks are stacked **with no gaps** in the order "the leading non-group block (`..`; omitted
//!   if absent) → for each group, 'heading band + cell rows'". `top` is strictly monotonically
//!   increasing.
//! - Visible indexes increase consecutively from the leading block. y is also monotonic in the
//!   index, so the visible indexes that fall within a given y span form a **contiguous half-open
//!   range** ([`Self::visible_index_range`]).
//! - A collapsed group has 0 visible items = 0 cell rows, and occupies only the heading band. The
//!   #880 design of not creating hidden indexes applies to the grid as it is.

use super::{GridSpot, GroupLayout, Rect};

/// One block (the leading non-group items, or one group).
#[derive(Clone, PartialEq, Eq, Debug)]
struct Block {
    /// The visible index of this block's first item.
    start: usize,
    /// The number of visible items (0 for a collapsed group).
    len: usize,
    /// The number of cell rows (`ceil(len / cols)`).
    rows: usize,
    /// The block's top y (the top of the heading band if it has a heading).
    top: i32,
    /// The top y of the cell area (`top + header_height` if it has a heading).
    cells_top: i32,
    /// Whether it has a heading band. Only the leading non-group block is `false`.
    header: bool,
}

impl Block {
    /// The bottom y of the cell area (= the bottom of the block).
    fn bottom(&self, cell_height: i32) -> i32 {
        self.cells_top + self.rows as i32 * cell_height
    }
}

/// The geometry while the grid is showing groups. All coordinates are **content coordinates**
/// (before scrolling, with the top as 0), and subtracting the scroll amount is done by the caller
/// ([`Layouter`](super::Layouter)).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct GridGroupGeometry {
    /// The number of columns per cell row (1 or more).
    cols: usize,
    /// The cell width (px, 1 or more).
    cell_width: i32,
    /// The cell height (px, 1 or more).
    cell_height: i32,
    /// The height of the heading band (px).
    header_height: i32,
    /// The position of the first block that has a heading. 1 if there is a leading non-group block,
    /// otherwise 0. Group position `g` ↔ block position `g + first_group_block`.
    first_group_block: usize,
    blocks: Vec<Block>,
    /// The total height with all blocks stacked (px).
    total_height: i32,
}

impl GridGroupGeometry {
    /// Builds the grid's block geometry from the same group row layout as the Details view.
    ///
    /// `cols` / `cell_width` / `cell_height` are rounded up to 1 (to avoid division by zero and
    /// zero-height blocks).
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
        // The leading non-group row (`..`) is an independent block with no heading. The same
        // treatment as in the Details view, where `..` is a standalone row belonging to no group
        // (the ordering convention of #880).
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

    /// The total height with all blocks stacked (px).
    pub(super) fn content_height(&self) -> i32 {
        self.total_height
    }

    /// The cell rectangle of visible index `index` (content coordinates). `None` if out of range.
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

    /// The rectangle of group `g`'s heading band (content coordinates). `width` is replaced by the
    /// caller.
    pub(super) fn header_rect(&self, g: usize) -> Option<Rect> {
        let block = self.blocks.get(g.checked_add(self.first_group_block)?)?;
        Some(Rect {
            x: 0,
            y: block.top,
            width: 0,
            height: self.header_height,
        })
    }

    /// The visible index at content coordinates `(x, y)`. `None` for a heading band or a margin
    /// with no cell.
    pub(super) fn hit_test(&self, x: i32, y: i32) -> Option<usize> {
        if x < 0 || y < 0 {
            return None;
        }
        let col = (x / self.cell_width) as usize;
        // There is no cell to the right of the last column (the right margin when the width is not
        // divisible by the cell width).
        if col >= self.cols {
            return None;
        }
        let block = self.blocks.get(self.block_index_at_y(y)?)?;
        if y < block.cells_top {
            return None; // The heading band (the domain of `header_at`)
        }
        let row = ((y - block.cells_top) / self.cell_height) as usize;
        let local = row.checked_mul(self.cols)?.checked_add(col)?;
        (local < block.len).then(|| block.start + local)
    }

    /// The group position of the heading at content coordinate `y`. `None` if it is not a heading
    /// band.
    ///
    /// **x is not looked at** (as with the Details view's
    /// [`hit_test_group_header`](super::Layouter::hit_test_group_header), because the heading is
    /// drawn across the full client width).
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

    /// The half-open range of visible indexes that fall within the vertical span `[top, bottom)` in
    /// content coordinates.
    ///
    /// Visible indexes are contiguous because y is monotonic in the index (see "Invariants" at the
    /// top of the module).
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

    /// The half-open range of group positions that fall within the vertical span `[top, bottom)` in
    /// content coordinates.
    ///
    /// Groups of which only the heading band falls in the span are included (this is the range for
    /// drawing headings, and a heading must be drawn even when not a single cell row is visible).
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

    /// Returns the visible indexes that intersect the content-coordinate rectangle `rect`, in
    /// ascending order (#838 rubber band). A heading band has no items, so it drops out naturally.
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

    /// The destination one step up from visible index `index` (#1291).
    ///
    /// Goes up one cell row keeping the same column, and on reaching the block's first row **lands
    /// on its heading**. The heading is the only keyboard route into collapse operations in the
    /// grid, so it is made a stopping point of vertical movement (the Details view skips headings
    /// because ← is its entry point; #1292). There is no destination above the first row of the
    /// leading non-group block.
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

    /// The destination one step down from visible index `index` (#1291). The mirror of
    /// [`Self::neighbor_up`].
    ///
    /// Goes down one cell row in the same column, and when the block's last row is incomplete (has
    /// fewer items than the column count), clamps to the last item. On leaving the block, lands on
    /// the next group's heading.
    pub(super) fn neighbor_down(&self, index: usize) -> Option<GridSpot> {
        let bi = self.block_index_of(index)?;
        let block = self.blocks.get(bi)?;
        let local = index - block.start;
        let below = local + self.cols;
        if below / self.cols < block.rows {
            // Even if the last row is incomplete, it falls as far as that row's last item.
            return Some(GridSpot::Item(block.start + below.min(block.len - 1)));
        }
        let next = self.blocks.get(bi + 1)?;
        if next.header {
            Some(GridSpot::Header(bi + 1 - self.first_group_block))
        } else {
            // Only the leading block has no heading, so we never get here. Even if we do, do not
            // break.
            (next.len > 0).then_some(GridSpot::Item(next.start))
        }
    }

    /// The destination one step down from heading `g` (#1291).
    ///
    /// If expanded, its own first cell; if collapsed and having no cell rows, **the next group's
    /// heading**. If the next heading were skipped here and sent on to "the item beyond it", a
    /// heading unreachable with ↓ would appear, and **with every group collapsed, you could not go
    /// down from the first heading** (because there is not a single visible item).
    pub(super) fn neighbor_down_from_header(&self, g: usize) -> Option<GridSpot> {
        let bi = g.checked_add(self.first_group_block)?;
        let block = self.blocks.get(bi)?;
        if block.rows > 0 {
            return Some(GridSpot::Item(block.start));
        }
        // Only the leading block has no heading, so `bi + 1` is always a group's block.
        self.blocks.get(bi + 1).map(|_| GridSpot::Header(g + 1))
    }

    /// The destination one step up from heading `g` (#1291). The mirror of
    /// [`Self::neighbor_down_from_header`].
    ///
    /// If the previous block has items, its last item; if not (a collapsed group), its heading.
    /// There is no destination above the leading block.
    pub(super) fn neighbor_up_from_header(&self, g: usize) -> Option<GridSpot> {
        let bi = g.checked_add(self.first_group_block)?;
        if bi >= self.blocks.len() {
            return None;
        }
        let prev = self.blocks.get(bi.checked_sub(1)?)?;
        if prev.len > 0 {
            return Some(GridSpot::Item(prev.start + prev.len - 1));
        }
        // The only blocks with no items are collapsed groups (the leading block is created only
        // when `leading > 0`).
        g.checked_sub(1).map(GridSpot::Header)
    }

    /// The position of the block that visible index `index` belongs to. `None` if out of range.
    ///
    /// `start` is non-decreasing, and a collapsed block has the same value as the block right after
    /// it. By "taking the later one when equal", a block with no items is never chosen (the same
    /// reasoning as [`GroupLayout::group_of_index`]).
    fn block_index_of(&self, index: usize) -> Option<usize> {
        let bi = self
            .blocks
            .partition_point(|b| b.start <= index)
            .checked_sub(1)?;
        let block = &self.blocks[bi];
        (index < block.start + block.len).then_some(bi)
    }

    /// The position of the block at content coordinate `y`. `None` if outside the total height.
    fn block_index_at_y(&self, y: i32) -> Option<usize> {
        if y < 0 || y >= self.total_height {
            return None;
        }
        // `top` is strictly monotonically increasing, so binary search works.
        self.blocks.partition_point(|b| b.top <= y).checked_sub(1)
    }

    /// Of block `block`'s cell rows, the closed range of row numbers that fall within the vertical
    /// span `[top, bottom)`. `None` if no row falls in it (including a block with 0 cell rows).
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

    /// The geometry of `..` (1 item) plus 3 groups (5 items / 0 items collapsed / 3 items), stacked
    /// with 3 columns, 100x120 cells and 20px headings.
    ///
    /// ```text
    /// y=  0  [ .. ]                        leading block (1 cell row)
    /// y=120  === group 0 heading ===       20px
    /// y=140  [1][2][3]                     cell row
    /// y=260  [4][5]                        cell row (the last one is incomplete)
    /// y=380  === group 1 heading ===       collapsed = no cell rows
    /// y=400  === group 2 heading ===
    /// y=420  [6][7][8]
    /// y=540  total height
    /// ```
    fn geometry() -> GridGroupGeometry {
        GridGroupGeometry::new(&GroupLayout::new(1, vec![5, 0, 3]), 3, 100, 120, 20)
    }

    #[test]
    fn blocks_stack_headers_and_cell_rows_without_gaps() {
        let g = geometry();
        assert_eq!(g.content_height(), 540);
        // The leading `..` occupies one cell row (it has no heading).
        assert_eq!(g.cell_rect(0).unwrap().y, 0);
        assert_eq!(g.header_rect(0).unwrap().y, 120);
        assert_eq!(g.cell_rect(1).unwrap().y, 140);
        assert_eq!(
            g.cell_rect(3).unwrap().x,
            200,
            "the 3rd column of the cell row"
        );
        assert_eq!(g.cell_rect(4).unwrap().y, 260, "wraps to the 2nd cell row");
        assert_eq!(g.cell_rect(4).unwrap().x, 0);
        // A collapsed group occupies only the heading band, and the next group follows right away.
        assert_eq!(g.header_rect(1).unwrap().y, 380);
        assert_eq!(g.header_rect(2).unwrap().y, 400);
        assert_eq!(g.cell_rect(6).unwrap().y, 420);
        assert!(g.cell_rect(9).is_none(), "beyond the item count");
        assert!(g.header_rect(3).is_none(), "outside the group range");
    }

    #[test]
    fn hit_test_separates_cells_from_header_bands() {
        let g = geometry();
        assert_eq!(g.hit_test(10, 10), Some(0), "`..`");
        assert_eq!(g.hit_test(10, 125), None, "group 0's heading band");
        assert_eq!(g.hit_test(10, 145), Some(1));
        assert_eq!(g.hit_test(210, 145), Some(3), "the 3rd column");
        assert_eq!(
            g.hit_test(210, 265),
            None,
            "a column missing from the last row"
        );
        assert_eq!(
            g.hit_test(10, 385),
            None,
            "the heading band of a collapsed group"
        );
        assert_eq!(g.hit_test(10, 425), Some(6));
        assert_eq!(g.hit_test(10, 540), None, "outside the total height");
        assert_eq!(
            g.hit_test(310, 145),
            None,
            "the margin to the right of the last column"
        );
    }

    #[test]
    fn header_hit_test_ignores_x_and_only_matches_the_band() {
        let g = geometry();
        assert_eq!(g.header_at(120), Some(0));
        assert_eq!(g.header_at(139), Some(0));
        assert_eq!(g.header_at(140), None, "the top of the cell row");
        assert_eq!(
            g.header_at(385),
            Some(1),
            "can be grabbed even when collapsed"
        );
        assert_eq!(g.header_at(405), Some(2));
        assert_eq!(g.header_at(10), None, "the leading block has no heading");
    }

    #[test]
    fn visible_index_range_is_contiguous_across_blocks() {
        let g = geometry();
        // Only the leading block's cell row.
        assert_eq!(g.visible_index_range(0, 120), (0, 1));
        // From the `..` row to group 0's 1st cell row. Heading bands have no index, so they are
        // skipped.
        assert_eq!(g.visible_index_range(0, 260), (0, 4));
        // A span covering only the 2 heading bands is empty.
        assert_eq!(g.visible_index_range(380, 420), (0, 0));
        // From group 0's 2nd cell row (indexes 4, 5) to the end of group 2.
        assert_eq!(g.visible_index_range(260, 540), (4, 9));
    }

    #[test]
    fn visible_group_range_covers_headers_even_without_cells() {
        let g = geometry();
        assert_eq!(
            g.visible_group_range(0, 120),
            (0, 0),
            "only the leading block"
        );
        assert_eq!(g.visible_group_range(0, 200), (0, 1));
        // A collapsed group is also in the range because it draws its heading.
        assert_eq!(g.visible_group_range(380, 400), (1, 2));
        assert_eq!(g.visible_group_range(300, 540), (0, 3));
    }

    #[test]
    fn indices_in_rect_picks_cells_and_skips_header_bands() {
        let g = geometry();
        // Enclosing only a heading band gives empty.
        assert!(
            g.indices_in_rect(Rect {
                x: 0,
                y: 120,
                width: 300,
                height: 20
            })
            .is_empty()
        );
        // Enclose group 0's 2 cell rows entirely.
        assert_eq!(
            g.indices_in_rect(Rect {
                x: 0,
                y: 140,
                width: 300,
                height: 240
            }),
            vec![1, 2, 3, 4, 5]
        );
        // Cutting through only the leftmost column vertically picks only each block's 1st column.
        assert_eq!(
            g.indices_in_rect(Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 540
            }),
            vec![0, 1, 4, 6]
        );
        // Even when spanning a collapsed heading, only cells are picked.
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
        // Going down from group 0's 1st cell row stays in the same column even if the last row is
        // incomplete → if there is nowhere to fall, to the last item.
        assert_eq!(g.neighbor_down(1), Some(GridSpot::Item(4)));
        assert_eq!(g.neighbor_down(2), Some(GridSpot::Item(5)));
        assert_eq!(
            g.neighbor_down(3),
            Some(GridSpot::Item(5)),
            "below the 3rd column is missing, so clamp to the last item"
        );
        // Going up from the block's first row goes to its own heading.
        assert_eq!(g.neighbor_up(1), Some(GridSpot::Header(0)));
        assert_eq!(g.neighbor_up(4), Some(GridSpot::Item(1)));
        // Going down from the block's last row goes to the next group's heading (a collapsed group
        // is also a stopping point).
        assert_eq!(g.neighbor_down(4), Some(GridSpot::Header(1)));
        assert_eq!(g.neighbor_down(8), None, "the last row of the final block");
        // The leading block (`..`) has no heading, so you cannot go up.
        assert_eq!(g.neighbor_up(0), None);
        assert_eq!(g.neighbor_down(0), Some(GridSpot::Header(0)));
    }

    /// Moving up and down from a heading also **traverses headings as stopping points**. If it
    /// jumped across a collapsed group to "the item beyond it", a heading unreachable with ↓ would
    /// appear.
    #[test]
    fn vertical_navigation_from_a_header_visits_every_header() {
        let g = geometry();
        // Expanded group 0: ↓ goes to its own first cell, ↑ to the end of the leading block (`..`).
        assert_eq!(g.neighbor_down_from_header(0), Some(GridSpot::Item(1)));
        assert_eq!(g.neighbor_up_from_header(0), Some(GridSpot::Item(0)));
        // Collapsed group 1: ↓ goes to the next group's heading (not its first cell).
        assert_eq!(g.neighbor_down_from_header(1), Some(GridSpot::Header(2)));
        // ↑ goes to the last item of the preceding group 0.
        assert_eq!(g.neighbor_up_from_header(1), Some(GridSpot::Item(5)));
        // ↑ from the heading right after a collapsed group goes back to that collapsed heading (the
        // round trip holds).
        assert_eq!(g.neighbor_up_from_header(2), Some(GridSpot::Header(1)));
        assert_eq!(g.neighbor_down_from_header(2), Some(GridSpot::Item(6)));
        // Below the last group, or out of range, there is no destination.
        assert_eq!(g.neighbor_down_from_header(3), None);
        assert_eq!(g.neighbor_up_from_header(3), None);
    }

    /// Collapsing every group leaves only `..` as a visible item. If the headings were not
    /// connected to each other, you could not go past the first heading here.
    #[test]
    fn headers_stay_reachable_when_every_group_is_collapsed() {
        let g = GridGroupGeometry::new(&GroupLayout::new(1, vec![0, 0, 0]), 3, 100, 120, 20);
        assert_eq!(g.neighbor_down_from_header(0), Some(GridSpot::Header(1)));
        assert_eq!(g.neighbor_down_from_header(1), Some(GridSpot::Header(2)));
        assert_eq!(g.neighbor_down_from_header(2), None, "the end");
        assert_eq!(g.neighbor_up_from_header(2), Some(GridSpot::Header(1)));
        assert_eq!(g.neighbor_up_from_header(1), Some(GridSpot::Header(0)));
        assert_eq!(
            g.neighbor_up_from_header(0),
            Some(GridSpot::Item(0)),
            "`..`"
        );
        // If there is not even a `..`, there is nothing above the first heading.
        let bare = GridGroupGeometry::new(&GroupLayout::new(0, vec![0, 0]), 3, 100, 120, 20);
        assert_eq!(bare.neighbor_up_from_header(0), None);
        assert_eq!(bare.neighbor_down_from_header(0), Some(GridSpot::Header(1)));
    }

    /// When the column count changes, the block heights change = the same index lands in a
    /// different position.
    #[test]
    fn changing_the_column_count_reflows_every_block() {
        let wide = GridGroupGeometry::new(&GroupLayout::new(1, vec![5, 0, 3]), 5, 100, 120, 20);
        // Group 0's 5 items fit in 1 cell row.
        assert_eq!(wide.cell_rect(5).unwrap().y, 140);
        assert_eq!(wide.header_rect(1).unwrap().y, 260);
        assert_eq!(wide.content_height(), 420);
        // It does not break even when squeezed to 1 column.
        let narrow = GridGroupGeometry::new(&GroupLayout::new(1, vec![5, 0, 3]), 1, 100, 120, 20);
        assert_eq!(
            narrow.content_height(),
            120 + 20 + 5 * 120 + 20 + 20 + 3 * 120
        );
    }

    /// In a list without `..` (such as search results), there is no leading block and row 0 is the
    /// heading.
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

    /// When every group is collapsed, only heading bands are stacked and there are no items
    /// anywhere.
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
