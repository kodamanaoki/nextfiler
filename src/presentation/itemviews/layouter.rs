//! `Layouter`, which computes the index ↔ pixel geometry (equivalent to Dolphin's
//! `KItemListViewLayouter`).
//!
//! It separates the geometry computation from the unified owner-draw view (Phase C onward) so that
//! it can be unit tested. This layer does not depend on Win32 and provides the following with pure
//! `i32` pixel arithmetic alone.
//!
//! - Display-order index → row rectangle / row height
//! - The column widths and column positions of details mode (cumulative x, right alignment)
//! - The indent width of tree mode (hierarchy `level` → x offset)
//! - The vertical scroll offset and the visible range `[first, last]`
//! - Hit testing (point → index)
//!
//! DPI scaling assumes the caller (the view) passes values converted with `theme.scale()` into
//! [`LayoutMetrics`], and this layer deals only with the scaled pixel values.

mod grid_groups;

use grid_groups::GridGroupGeometry;

/// A geometric rectangle that does not depend on Win32 `RECT`. Top-left origin, expressed as
/// `width`/`height`.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Builds a rectangle from 2 points and turns a negative width/height into the positive direction
/// (absorbing the drag direction of the #838 rubber band).
///
/// The width and height are at least 1px. This is so that even a drag moved only horizontally or
/// vertically (one of them being 0px) keeps the row/cell at the grabbed position as a target of the
/// intersection test.
pub fn rect_from_points(a: (i32, i32), b: (i32, i32)) -> Rect {
    normalize_rect(Rect {
        x: a.0,
        y: a.1,
        width: b.0 - a.0,
        height: b.1 - a.1,
    })
}

/// Folds a negative width/height into the positive direction and guarantees at least 1px.
fn normalize_rect(rect: Rect) -> Rect {
    let (x, width) = if rect.width < 0 {
        (rect.x + rect.width, -rect.width)
    } else {
        (rect.x, rect.width)
    };
    let (y, height) = if rect.height < 0 {
        (rect.y + rect.height, -rect.height)
    } else {
        (rect.y, rect.height)
    };
    Rect {
        x,
        y,
        width: width.max(1),
        height: height.max(1),
    }
}

pub use super::columns::ColumnId;

/// The definition of one column. The width is a scaled pixel value. The kind of column is expressed
/// by [`ColumnId`] (the column registry, #887).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct ColumnSpec {
    /// Which column it is (the ID in the column registry [`super::columns`]).
    pub column: ColumnId,
    /// The column width (px).
    pub width: i32,
    /// Whether the text is right-aligned (such as the Size column).
    pub right_aligned: bool,
}

/// The immutable configuration of the Layouter. All are scaled pixel values.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LayoutMetrics {
    /// The height of one row (px).
    pub row_height: i32,
    /// The height of the details header (px). 0 if there is no header.
    pub header_height: i32,
    /// The indent width per tree level (px).
    pub indent_per_level: i32,
    /// The list of column definitions, arranged from the left.
    pub columns: Vec<ColumnSpec>,
}

/// The geometry computation mode (#535). Row-based details/tree, or the multi-column grid (large
/// icons).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum LayoutMode {
    /// Row-based (stacked from the top in one column). The details list and the tree.
    Detail,
    /// A multi-column grid (filled along rows from the top left, with the column count decided by
    /// the client width). The large icon display (#535).
    Grid,
}

/// The cell dimensions of grid mode (#535). All are scaled pixel values.
///
/// One cell is a fixed rectangle containing the thumbnail / large icon and the file name label
/// below it, and the column count is decided by `viewport_width / cell_width` (at least 1). There
/// is no column header.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct GridMetrics {
    /// The width of one cell (px).
    pub cell_width: i32,
    /// The height of one cell (px, the icon + label area).
    pub cell_height: i32,
    /// The height of the group heading band (px, #1291). **Separate from the cell height** — a
    /// cell is as tall as one thumbnail, and fitting the heading to that would fill the screen with
    /// the band alone. It is aligned to the Details view's row height so that "a heading looks the
    /// same regardless of mode".
    pub group_header_height: i32,
}

/// The row layout of group view (#880). It corresponds one-to-one with the order in the visible
/// index space.
///
/// The visible rows are stacked in the order "the leading non-group row (`..`) → for each group,
/// '1 heading row + item rows'". **A collapsed group has already been dropped from the visible
/// indexes on the model side**, so here it appears as a group with 0 items (the heading only). The
/// point is that the geometry side does not need to reinterpret hidden indexes, and the public API
/// of [`Layouter`] can, as before, speak entirely in the model's visible index space.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct GroupLayout {
    /// The number of leading non-group rows (1 if there is a `..`, 0 otherwise).
    leading: usize,
    /// The number of visible items in each group (0 when collapsed).
    lens: Vec<usize>,
    /// The visible index of each group's first item (the cumulative sum of `lens` + `leading`).
    /// A collapsed group gets the same value as the group right after it.
    starts: Vec<usize>,
}

/// The destination of vertical movement while the grid shows groups (#1291).
///
/// The heading is the only keyboard route into collapse operations in the grid, so it is a stopping
/// point of vertical movement (the Details view has ← as its entry point = headings are skipped;
/// #1292).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum GridSpot {
    /// An item's cell. The value is the model's visible index.
    Item(usize),
    /// A group heading. The value is the group position in [`GroupLayout`].
    Header(usize),
}

/// What one visible row is (#880).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RowKind {
    /// An item row. The value is the model's visible index.
    Item(usize),
    /// A group heading row. The value is the group position in [`GroupLayout`].
    Header(usize),
}

impl GroupLayout {
    /// Builds it from the number of leading non-group rows and each group's visible item count.
    pub fn new(leading: usize, lens: Vec<usize>) -> Self {
        let mut starts = Vec::with_capacity(lens.len());
        let mut acc = leading;
        for len in &lens {
            starts.push(acc);
            acc += len;
        }
        Self {
            leading,
            lens,
            starts,
        }
    }

    /// The total number of visible indexes this layout represents (`leading` + the item counts of
    /// all groups).
    pub fn item_count(&self) -> usize {
        self.starts
            .last()
            .zip(self.lens.last())
            .map_or(self.leading, |(start, len)| start + len)
    }

    /// The number of groups (= the number of heading rows).
    pub fn group_count(&self) -> usize {
        self.lens.len()
    }

    /// The total number of rows including headings.
    pub fn total_rows(&self) -> usize {
        self.item_count() + self.lens.len()
    }

    /// The heading row number of group `g`. `None` if `g` is out of range.
    ///
    /// The rows before the heading are `starts[g]` rows of "the leading non-group rows + the items
    /// of the earlier groups", and `g` rows of "the headings of the earlier groups".
    pub fn header_row(&self, g: usize) -> Option<usize> {
        self.starts.get(g).map(|start| start + g)
    }

    /// The number of headings before visible index `index`.
    fn headers_before_index(&self, index: usize) -> usize {
        // `starts` is non-decreasing. Take the last g that satisfies `starts[g] <= index`. A
        // collapsed group has the same `starts` as the group right after it, but it has no items,
        // so this search that "takes the later one when equal" gives exactly the right heading
        // count.
        self.starts.partition_point(|&start| start <= index)
    }

    /// The row number of visible index `index`.
    pub fn row_of_index(&self, index: usize) -> usize {
        index + self.headers_before_index(index)
    }

    /// The group position that visible index `index` belongs to. `None` for the leading non-group
    /// row (`..`) and out of range.
    ///
    /// If the group `index` belongs to is g, then `starts[g] <= index < starts[g] + lens[g]`, and
    /// since `lens[g] > 0` then, the next group's `starts` exceeds `index`. So
    /// [`headers_before_index`](Self::headers_before_index) returns exactly `g + 1` (a collapsed
    /// group has the same `starts` but no items, so it does not get mixed in).
    pub fn group_of_index(&self, index: usize) -> Option<usize> {
        if index >= self.item_count() {
            return None;
        }
        self.headers_before_index(index).checked_sub(1)
    }

    /// The visible index of group `g`'s first item. When collapsed, it is "the position where an
    /// item would be if there were one" = the same value as **the visible index of the first item
    /// right after expanding** (because the item counts of the groups before `g` do not change on
    /// expanding). `None` if out of range.
    pub fn first_index_of(&self, g: usize) -> Option<usize> {
        self.starts.get(g).copied()
    }

    /// What row `row` is. `None` if out of range.
    pub fn row_kind(&self, row: usize) -> Option<RowKind> {
        if row >= self.total_rows() {
            return None;
        }
        if row < self.leading {
            return Some(RowKind::Item(row));
        }
        // The start of the row span each group occupies (= the heading row) is `starts[g] + g`,
        // which is strictly monotonically increasing in g.
        let g = self.groups_before_row(row + 1).saturating_sub(1);
        let region_start = self.starts[g] + g;
        if row == region_start {
            Some(RowKind::Header(g))
        } else {
            Some(RowKind::Item(row - g - 1))
        }
    }

    /// The number of item rows before row `row` (`[0, row)`) = the visible index that comes at that
    /// position.
    ///
    /// The visible index space is the item rows themselves, so it is used to map a range of visible
    /// rows `[r0, r1)` onto a half-open range of visible indexes (even with heading rows
    /// interleaved, the index increases monotonically, so the range stays contiguous).
    pub fn indices_before_row(&self, row: usize) -> usize {
        if row >= self.total_rows() {
            return self.item_count();
        }
        if row <= self.leading {
            return row;
        }
        // The group that the row just before `row` belongs to. The heading row position
        // `starts[g] + g` is strictly monotonically increasing.
        let g = self.groups_before_row(row).saturating_sub(1);
        let Some(&start) = self.starts.get(g) else {
            return self.item_count();
        };
        let region_start = start + g;
        // What remains after netting out 1 heading row is the number of item rows counted in this
        // group.
        let consumed = row.saturating_sub(region_start + 1);
        start + consumed.min(self.lens[g])
    }

    /// The number of groups whose heading row is above `row` (= the count of g satisfying
    /// `starts[g] + g < row`).
    ///
    /// The heading row position `starts[g] + g` is strictly monotonically increasing in g, so
    /// binary search works. `starts` itself can have runs of equal values because of collapsing, so
    /// the search must use the value with `+ g` (`starts.partition_point` would miss collapsed
    /// groups).
    pub fn groups_before_row(&self, row: usize) -> usize {
        let (mut lo, mut hi) = (0usize, self.starts.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.starts[mid] + mid < row {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

/// Computes the correspondence between indexes and pixel coordinates.
///
/// The state is three things: "item count", "viewport height" and "vertical scroll offset". Rows
/// stack from top to bottom at uniform height, shifted down by `header_height`.
pub struct Layouter {
    metrics: LayoutMetrics,
    item_count: usize,
    /// The height of the viewport (drawing area) (px). The overall height including the header.
    viewport_height: i32,
    /// The width of the viewport (drawing area) (px). Used in grid mode to compute the column count
    /// (#535).
    viewport_width: i32,
    /// The vertical scroll amount (px, 0 or more).
    scroll_offset: i32,
    /// The geometry mode (#535). The default is the row-based details/tree.
    mode: LayoutMode,
    /// The cell dimensions of grid mode (#535). Referenced only when `mode == Grid`.
    grid: GridMetrics,
    /// The row layout of group view (#880). `None` means no grouping = every row is an item row.
    groups: Option<GroupLayout>,
    /// The block geometry while the grid shows groups (#1291). A cache derived from `groups`, the
    /// column count and the cell dimensions, and `Some` only when `mode == Grid` and
    /// `groups.is_some()`.
    ///
    /// **A setter that changes a source of derivation must always go through
    /// [`Self::geometry_changed`].** If one is forgotten, blocks with the old column count remain,
    /// and the cells and hit testing are out of step only right after a resize.
    grid_groups: Option<GridGroupGeometry>,
}

impl Layouter {
    /// Creates it with the given configuration. The item count, viewport height and scroll amount
    /// are 0. The default is row-based (Detail).
    pub fn new(metrics: LayoutMetrics) -> Self {
        Self {
            metrics,
            item_count: 0,
            viewport_height: 0,
            viewport_width: 0,
            scroll_offset: 0,
            mode: LayoutMode::Detail,
            // The real values are set by `set_grid_metrics`. If left at 0, the pre-division guard
            // makes it display empty.
            grid: GridMetrics {
                cell_width: 1,
                cell_height: 1,
                group_header_height: 0,
            },
            groups: None,
            grid_groups: None,
        }
    }

    /// Sets the row layout of group view (#880). `None` returns to no grouping. It must be
    /// consistent with the item count ([`set_item_count`](Self::set_item_count)) (the caller builds
    /// both from the same model's visible index space).
    pub fn set_group_layout(&mut self, groups: Option<GroupLayout>) {
        debug_assert!(
            groups
                .as_ref()
                .is_none_or(|g| g.item_count() == self.item_count),
            "group layout item count must match the layouter's item count"
        );
        self.groups = groups;
        self.geometry_changed();
    }

    /// The current group row layout (#880). `None` if not grouped.
    ///
    /// It applies to both the Details view and the grid (#1291). **This is the mapping between
    /// visible index ↔ row number**, and the reading order that assistive technology reads
    /// (headings and items arranged in one column) is also expressed by this row number. The grid's
    /// **on-screen placement** is not a linear expression of the row, so [`Self::grid_groups`]
    /// holds it separately.
    pub fn group_layout(&self) -> Option<&GroupLayout> {
        self.groups.as_ref()
    }

    /// The total number of rows including headings (the number of rows in reading order). The same
    /// as the item count if not grouped.
    pub fn total_rows(&self) -> usize {
        self.group_layout()
            .map_or(self.item_count, |g| g.total_rows())
    }

    /// The row number of display-order `index` (a serial number including heading rows). `index`
    /// itself if not grouped.
    fn row_of_index(&self, index: usize) -> usize {
        self.group_layout().map_or(index, |g| g.row_of_index(index))
    }

    /// The number of item rows before row `row` = the display-order index that comes at that
    /// position.
    fn indices_before_row(&self, row: usize) -> usize {
        self.group_layout()
            .map_or(row.min(self.item_count), |g| g.indices_before_row(row))
    }

    /// The block geometry while the grid shows groups (#1291). `None` for any other combination.
    fn grid_groups(&self) -> Option<&GridGroupGeometry> {
        self.grid_groups.as_ref()
    }

    /// The cleanup when a source of the geometry (mode, item count, group layout, cell dimensions,
    /// viewport width) changes. Rebuild the block geometry, then round the scroll amount to the new
    /// maximum (in the reverse order, it would clamp with the old total height and the end would
    /// become invisible).
    fn geometry_changed(&mut self) {
        self.grid_groups = match (self.mode, self.groups.as_ref()) {
            (LayoutMode::Grid, Some(groups)) => Some(GridGroupGeometry::new(
                groups,
                self.columns_per_row(),
                self.grid.cell_width,
                self.grid.cell_height,
                self.grid.group_header_height,
            )),
            _ => None,
        };
        self.clamp_scroll();
    }

    /// Switches the geometry mode (#535). The scroll amount is rounded to the new mode's maximum.
    pub fn set_mode(&mut self, mode: LayoutMode) {
        self.mode = mode;
        self.geometry_changed();
    }

    /// The current geometry mode (#535).
    pub fn mode(&self) -> LayoutMode {
        self.mode
    }

    /// Sets the cell dimensions of grid mode (#535). The scroll amount is rounded to the new
    /// maximum.
    pub fn set_grid_metrics(&mut self, grid: GridMetrics) {
        self.grid = GridMetrics {
            cell_width: grid.cell_width.max(1),
            cell_height: grid.cell_height.max(1),
            group_header_height: grid.group_header_height.max(0),
        };
        self.geometry_changed();
    }

    /// Sets the viewport width (px) (#535). It affects the grid's column count, so the scroll is
    /// rounded.
    pub fn set_viewport_width(&mut self, width: i32) {
        self.viewport_width = width.max(0);
        self.geometry_changed();
    }

    /// The number of columns per row in grid mode (#535). Computed from the client width, at least
    /// 1.
    pub fn columns_per_row(&self) -> usize {
        (self.viewport_width / self.grid.cell_width).max(1) as usize
    }

    /// Sets the item count. The scroll amount is rounded to the new maximum.
    pub fn set_item_count(&mut self, count: usize) {
        self.item_count = count;
        self.geometry_changed();
    }

    /// Replaces the column definitions. Used, for example, to make the width of the single Name
    /// column follow the client width in tree mode.
    pub fn set_columns(&mut self, columns: Vec<ColumnSpec>) {
        self.metrics.columns = columns;
    }

    /// Sets the viewport height (the overall height including the header, px).
    pub fn set_viewport_height(&mut self, height: i32) {
        self.viewport_height = height.max(0);
        self.clamp_scroll();
    }

    /// Sets the vertical scroll offset (px). Rounded to `[0, max_scroll_offset]`.
    pub fn set_scroll_offset(&mut self, offset: i32) {
        self.scroll_offset = offset.clamp(0, self.max_scroll_offset());
    }

    /// The current scroll offset (px).
    pub fn scroll_offset(&self) -> i32 {
        self.scroll_offset
    }

    /// The total content height when all items are stacked (px, only the row area excluding the
    /// header). In grid mode, `ceil(item count / column count) * cell height` (#535).
    pub fn content_height(&self) -> i32 {
        match self.mode {
            // In group view (#880), a heading row also occupies the height of one row.
            LayoutMode::Detail => (self.total_rows() as i32) * self.metrics.row_height,
            // Grid group view (#1291) has different heights for heading bands and cell rows, so use
            // the precomputed value.
            LayoutMode::Grid => match self.grid_groups() {
                Some(grid) => grid.content_height(),
                None => (self.grid_row_count() as i32) * self.grid.cell_height,
            },
        }
    }

    /// The total number of rows in grid mode (`ceil(item count / column count)`, #535).
    fn grid_row_count(&self) -> usize {
        let cols = self.columns_per_row();
        self.item_count.div_ceil(cols)
    }

    /// The displayable height of the row area (the viewport height minus the header, px).
    fn rows_viewport_height(&self) -> i32 {
        (self.viewport_height - self.metrics.header_height).max(0)
    }

    /// The maximum scrollable amount (px). 0 if the content fits entirely.
    pub fn max_scroll_offset(&self) -> i32 {
        (self.content_height() - self.rows_viewport_height()).max(0)
    }

    /// Rounds the current scroll amount into the valid range.
    fn clamp_scroll(&mut self) {
        self.scroll_offset = self.scroll_offset.clamp(0, self.max_scroll_offset());
    }

    /// Returns the rectangle of the whole row (all columns) at display-order `index`. `None` if out
    /// of range.
    ///
    /// `x` is 0 (the left edge) and `width` is the total of all column widths. `y` is the value
    /// with the scroll amount subtracted, taking just below the header as 0, and can be off-screen
    /// (negative or below).
    ///
    /// **For row-based (Detail/Tree) only.** A grid item is a cell, not a row, so with
    /// `mode == Grid` use [`cell_rect`](Self::cell_rect) (this one keeps returning the row model's
    /// position, so mixing them up does not give `None` and quietly points to a different place).
    pub fn row_rect(&self, index: usize) -> Option<Rect> {
        if index >= self.item_count {
            return None;
        }
        Some(self.rect_of_row(self.row_of_index(index)))
    }

    /// The rectangle of row number `row` (a serial number including heading rows).
    fn rect_of_row(&self, row: usize) -> Rect {
        let y = self.metrics.header_height + (row as i32) * self.metrics.row_height
            - self.scroll_offset;
        Rect {
            x: 0,
            y,
            width: self.total_columns_width(),
            height: self.metrics.row_height,
        }
    }

    /// The rectangle of group `g`'s heading row (#880 / for the grid, #1291). `None` if not grouped
    /// or out of range.
    ///
    /// The width is the total column width in the Details view and the viewport width in the grid,
    /// but the heading is meant to be drawn across the full client width, as in Explorer, and the
    /// horizontal hit test ([`hit_test_group_header`](Self::hit_test_group_header)) does not look
    /// at x.
    pub fn header_rect(&self, g: usize) -> Option<Rect> {
        if let Some(grid) = self.grid_groups() {
            let rect = grid.header_rect(g)?;
            return Some(Rect {
                y: rect.y - self.scroll_offset,
                width: self.viewport_width,
                ..rect
            });
        }
        let row = self.group_layout()?.header_row(g)?;
        Some(self.rect_of_row(row))
    }

    /// The half-open range `[first, last)` of group positions whose headings are visible in the
    /// current scroll state (#880). `(0, 0)` if not grouped.
    pub fn visible_group_range(&self) -> (usize, usize) {
        if let Some(grid) = self.grid_groups() {
            let top = self.scroll_offset;
            let bottom = top + self.rows_viewport_height();
            return if bottom > top {
                grid.visible_group_range(top, bottom)
            } else {
                (0, 0)
            };
        }
        let Some(groups) = self.group_layout() else {
            return (0, 0);
        };
        let (first_row, last_row) = self.visible_row_range();
        if first_row >= last_row {
            return (0, 0);
        }
        // The heading row `starts[g] + g` is strictly monotonically increasing in g, so the g that
        // fall in the visible row span are also contiguous.
        (
            groups.groups_before_row(first_row),
            groups.groups_before_row(last_row),
        )
    }

    /// The half-open range `[first, last)` of **row numbers** (including heading rows) that are
    /// visible in the current scroll state. When not grouped, it has the same value as the
    /// display-order index range.
    fn visible_row_range(&self) -> (usize, usize) {
        let row_h = self.metrics.row_height;
        let total = self.total_rows();
        // Without a row drawing area, `bottom - 1` becomes negative and the first row would be
        // wrongly treated as visible, so reject that case.
        if total == 0 || row_h <= 0 || self.rows_viewport_height() <= 0 {
            return (0, 0);
        }
        let first = (self.scroll_offset / row_h).max(0) as usize;
        let bottom = self.scroll_offset + self.rows_viewport_height();
        // Include up to the row that the pixel just before bottom belongs to.
        let last_inclusive = ((bottom - 1) / row_h) as usize;
        ((first).min(total), (last_inclusive + 1).min(total))
    }

    /// The total width of all columns (px).
    pub fn total_columns_width(&self) -> i32 {
        self.metrics.columns.iter().map(|c| c.width).sum()
    }

    /// The left edge x (px) of the `col_index`-th column from the left. `None` if out of range.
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

    /// Returns the rectangle of the `col_index`-th column cell within the row at display-order
    /// `index`. `None` if either the row or the column is out of range.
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

    /// The indent x offset (px) of tree level `level`.
    pub fn indent_x(&self, level: u16) -> i32 {
        (level as i32) * self.metrics.indent_per_level
    }

    /// Returns the cell rectangle of display-order `index` in grid mode (#535). `None` if out of
    /// range.
    ///
    /// `x`/`y` take the viewport's top left as the origin, and `y` is the value with the scroll
    /// amount subtracted and can be off-screen. The grid has no column header, so the reference for
    /// `y` is the top of the viewport (0).
    ///
    /// In group view (#1291), it returns the position with each group's heading band and cell rows
    /// stacked.
    pub fn cell_rect(&self, index: usize) -> Option<Rect> {
        if index >= self.item_count {
            return None;
        }
        if let Some(grid) = self.grid_groups() {
            let rect = grid.cell_rect(index)?;
            return Some(Rect {
                y: rect.y - self.scroll_offset,
                ..rect
            });
        }
        let cols = self.columns_per_row();
        let row = (index / cols) as i32;
        let col = (index % cols) as i32;
        Some(Rect {
            x: col * self.grid.cell_width,
            y: row * self.grid.cell_height - self.scroll_offset,
            width: self.grid.cell_width,
            height: self.grid.cell_height,
        })
    }

    /// The vertical position `(top, height)` of display-order `index` in content coordinates (#2294
    /// scroll marker).
    ///
    /// Coordinates based on the whole content, independent of the scroll amount and the column
    /// header height. Whereas [`row_rect`](Self::row_rect) / [`cell_rect`](Self::cell_rect) return
    /// screen coordinates that account for scrolling and the header, this is the material for
    /// mapping a marker onto the scroll bar track as "a ratio to the total content height". `None`
    /// if out of range.
    pub fn content_span(&self, index: usize) -> Option<(i32, i32)> {
        if index >= self.item_count {
            return None;
        }
        match self.mode {
            LayoutMode::Detail => {
                let row = self.row_of_index(index) as i32;
                Some((row * self.metrics.row_height, self.metrics.row_height))
            }
            LayoutMode::Grid => {
                if let Some(grid) = self.grid_groups() {
                    let rect = grid.cell_rect(index)?;
                    Some((rect.y, rect.height))
                } else {
                    let cols = self.columns_per_row();
                    let row = (index / cols) as i32;
                    Some((row * self.grid.cell_height, self.grid.cell_height))
                }
            }
        }
    }

    /// The half-open range `[first, last)` of display-order indexes that are visible in the current
    /// scroll state.
    ///
    /// Includes any row that touches the viewport even by one line. `(0, 0)` when the item count is
    /// 0, the row height is 0, or the row drawing area is 0px (`viewport_height <= header_height`).
    pub fn visible_range(&self) -> (usize, usize) {
        match self.mode {
            LayoutMode::Detail => self.visible_range_detail(),
            LayoutMode::Grid => self.visible_range_grid(),
        }
    }

    /// The visible range for row-based (Detail/Tree).
    ///
    /// In group view (#880), headings are mixed into the visible rows, but **collapsed items do not
    /// exist in the visible index space in the first place**, so the display-order indexes
    /// corresponding to the visible row span stay contiguous. The visible row span is mapped onto
    /// the serial numbers of item rows (= display-order indexes) and returned.
    fn visible_range_detail(&self) -> (usize, usize) {
        if self.item_count == 0 {
            return (0, 0);
        }
        let (first_row, last_row) = self.visible_row_range();
        if first_row >= last_row {
            return (0, 0);
        }
        (
            self.indices_before_row(first_row),
            self.indices_before_row(last_row),
        )
    }

    /// The grid's visible range (#535). Returns the half-open range of display-order indexes
    /// belonging to the visible cell rows. Each cell row has `columns_per_row()` cells, and any
    /// cell row that touches the viewport even by one line is included.
    ///
    /// The range stays contiguous in group view (#1291) too. Visible indexes increase from the
    /// leading block, and y is also monotonic in the index, so it is not broken even across heading
    /// bands.
    fn visible_range_grid(&self) -> (usize, usize) {
        let cell_h = self.grid.cell_height;
        if self.item_count == 0 || cell_h <= 0 || self.rows_viewport_height() <= 0 {
            return (0, 0);
        }
        if let Some(grid) = self.grid_groups() {
            let top = self.scroll_offset;
            return grid.visible_index_range(top, top + self.rows_viewport_height());
        }
        let cols = self.columns_per_row();
        let first_row = (self.scroll_offset / cell_h).max(0) as usize;
        let bottom = self.scroll_offset + self.rows_viewport_height();
        let last_row_inclusive = ((bottom - 1) / cell_h) as usize;
        let first = (first_row * cols).min(self.item_count);
        let last = ((last_row_inclusive + 1) * cols).min(self.item_count);
        (first, last)
    }

    /// Returns the display-order index corresponding to viewport coordinates `(x, y)` (top-left
    /// origin).
    ///
    /// `None` for the header area, a margin with no row, and outside the column widths
    /// horizontally.
    pub fn hit_test(&self, x: i32, y: i32) -> Option<usize> {
        match self.mode {
            LayoutMode::Detail => self.hit_test_detail(x, y),
            LayoutMode::Grid => self.hit_test_grid(x, y),
        }
    }

    /// The hit test for row-based (Detail/Tree). A group heading row is "not an item", so `None`
    /// (the heading's hit test is [`hit_test_group_header`](Self::hit_test_group_header)).
    fn hit_test_detail(&self, x: i32, y: i32) -> Option<usize> {
        // The header area and outside the column widths are not targets.
        if x < 0 || x >= self.total_columns_width() {
            return None;
        }
        match self.row_at(y)? {
            RowKind::Item(index) => Some(index),
            RowKind::Header(_) => None,
        }
    }

    /// What the row at viewport coordinate `y` is. `None` for the column header area and a margin
    /// with no row. Always [`RowKind::Item`] when not grouped.
    fn row_at(&self, y: i32) -> Option<RowKind> {
        if y < self.metrics.header_height {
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
        let row = (content_y / row_h) as usize;
        match self.group_layout() {
            Some(groups) => groups.row_kind(row),
            None => (row < self.item_count).then_some(RowKind::Item(row)),
        }
    }

    /// Returns the position of the group heading at viewport coordinates `(x, y)` (#880). `None` if
    /// it is not a heading row.
    ///
    /// **x is not looked at.** The heading is drawn across the full client width, so clicking the
    /// margin to the right of the total column width also makes collapsing work (the same reason
    /// that the Detail decision of [`indices_in_rect`](Self::indices_in_rect) does not look at x).
    pub fn hit_test_group_header(&self, _x: i32, y: i32) -> Option<usize> {
        if let Some(grid) = self.grid_groups() {
            // The grid has no column header, so `y` can be mapped to content coordinates as is.
            if y < 0 {
                return None;
            }
            return grid.header_at(y + self.scroll_offset);
        }
        match self.row_at(y)? {
            RowKind::Header(g) => Some(g),
            RowKind::Item(_) => None,
        }
    }

    /// The grid's hit test (#535). The right margin of the columns (when the width is not an
    /// integer multiple of the cell width) is `None`. In group view (#1291) a heading band is also
    /// `None` (headings are the domain of [`hit_test_group_header`](Self::hit_test_group_header)).
    fn hit_test_grid(&self, x: i32, y: i32) -> Option<usize> {
        // The grid has no column header. Outside the top/left edges is not a target.
        if x < 0 || y < 0 {
            return None;
        }
        if let Some(grid) = self.grid_groups() {
            return grid.hit_test(x, y + self.scroll_offset);
        }
        let cell_w = self.grid.cell_width;
        let cell_h = self.grid.cell_height;
        if cell_h <= 0 {
            return None;
        }
        let cols = self.columns_per_row();
        let col = (x / cell_w) as usize;
        // To the right of the last column (the right margin when the width is not divisible by the
        // cell width) there is no item.
        if col >= cols {
            return None;
        }
        let content_y = y + self.scroll_offset;
        let row = (content_y / cell_h) as usize;
        let index = row * cols + col;
        if index < self.item_count {
            Some(index)
        } else {
            None
        }
    }

    /// Returns the minimum scroll offset (px) at which the whole `index` row is visible.
    ///
    /// If the whole row is already visible at the current position, returns it as is. Used for
    /// scroll following on focus movement (equivalent to `ensure_visible`).
    pub fn offset_to_reveal(&self, index: usize) -> i32 {
        // For each mode, find "the top/height of the cell row that index belongs to"; the rest is
        // common logic.
        let (row_top, row_h) = match self.mode {
            // In group view (#880), it shifts down by the heading rows.
            LayoutMode::Detail => (
                (self.row_of_index(index) as i32) * self.metrics.row_height,
                self.metrics.row_height,
            ),
            // In group view (#1291), it shifts down by the heading bands.
            LayoutMode::Grid => match self.grid_groups().and_then(|g| g.cell_rect(index)) {
                Some(rect) => (rect.y, rect.height),
                None => {
                    let cols = self.columns_per_row();
                    (
                        (index / cols) as i32 * self.grid.cell_height,
                        self.grid.cell_height,
                    )
                }
            },
        };
        self.offset_revealing(row_top, row_h)
    }

    /// The minimum scroll offset (px, #1292) at which the whole heading of group `g` is visible.
    /// `None` if not grouped or out of range.
    ///
    /// A heading can hold keyboard focus (`focus_group`), so, like items, it must scroll to follow
    /// focus.
    pub fn offset_to_reveal_header(&self, g: usize) -> Option<i32> {
        if let Some(grid) = self.grid_groups() {
            let rect = grid.header_rect(g)?;
            return Some(self.offset_revealing(rect.y, rect.height));
        }
        let row = self.group_layout()?.header_row(g)?;
        Some(self.offset_revealing(
            (row as i32) * self.metrics.row_height,
            self.metrics.row_height,
        ))
    }

    /// The destination of vertical movement while the grid shows groups (#1291). `None` if not the
    /// grid, not grouped, or out of range (the caller falls back to the `±column count` arithmetic
    /// as before).
    ///
    /// In group view the last cell row has fewer items than the column count, so with `±column
    /// count`, the moment it crosses a collapsed group it jumps into the middle of another group.
    /// This is the one point where it must be looked up again from the geometry.
    pub fn grid_neighbor(&self, index: usize, down: bool) -> Option<GridSpot> {
        let grid = self.grid_groups()?;
        if down {
            grid.neighbor_down(index)
        } else {
            grid.neighbor_up(index)
        }
    }

    /// While the grid shows groups, the destination after moving one step up or down **from heading
    /// `g`** (#1291). `None` if not the grid, not grouped, or out of range.
    ///
    /// Movement from a heading is also solved by the geometry. Arithmetic in the visible index
    /// space ([`GroupLayout::first_index_of`]) would skip the heading after a collapsed group, and
    /// with every group collapsed the visible items run out and you could not go anywhere.
    pub fn grid_neighbor_of_header(&self, g: usize, down: bool) -> Option<GridSpot> {
        let grid = self.grid_groups()?;
        if down {
            grid.neighbor_down_from_header(g)
        } else {
            grid.neighbor_up_from_header(g)
        }
    }

    /// The version of [`grid_neighbor`](Self::grid_neighbor) that **does not step on headings**
    /// (#1291).
    ///
    /// Used for range extension with Shift and for page movement. A heading cannot be selected, so
    /// stopping there would mean "the selection does not extend even when Shift+↓ is held down" and
    /// "the number of presses does not match the distance moved".
    ///
    /// The landing point after crossing is "the item directly below / above the heading", the same
    /// as the heading key operations of #1292. The heading of a collapsed group occupies no visible
    /// index at all, so crossing it naturally passes through to the next group.
    pub fn grid_neighbor_item(&self, index: usize, down: bool) -> Option<usize> {
        match self.grid_neighbor(index, down)? {
            GridSpot::Item(target) => Some(target),
            GridSpot::Header(g) => {
                let first = self.group_layout()?.first_index_of(g)?;
                if down {
                    (first < self.item_count).then_some(first)
                } else {
                    first.checked_sub(1)
                }
            }
        }
    }

    /// The minimum scroll offset (px) at which the whole row with top `row_top` and height `row_h`
    /// is visible.
    fn offset_revealing(&self, row_top: i32, row_h: i32) -> i32 {
        let row_bottom = row_top + row_h;
        let view = self.rows_viewport_height();
        let mut offset = self.scroll_offset;
        if row_top < offset {
            offset = row_top;
        } else if row_bottom > offset + view {
            offset = row_bottom - view;
        }
        offset.clamp(0, self.max_scroll_offset())
    }

    /// Returns the display-order indexes that intersect the viewport-coordinate rectangle `rect`,
    /// in ascending order (#838 rubber band).
    ///
    /// `rect` tolerates a negative `width`/`height` (a drag from bottom right to top left) and is
    /// normalized internally. The width and height are treated as at least 1px, so even a drag
    /// moved only horizontally or vertically picks up the row at the grabbed position.
    ///
    /// The decision per mode:
    ///
    /// - **Detail**: decided by the y-direction intersection alone, without looking at x. The
    ///   Details view looks like rows occupy the full width (the selection highlight is also the
    ///   whole row), and Explorer selects the row even for a drag that starts in the margin to the
    ///   right of the column widths. The header area has no rows, so it drops out naturally.
    /// - **Grid**: the intersection with cell rectangles (both x and y). The right margin that is
    ///   less than an integer multiple of the cell width is clamped by the column count
    ///   [`Self::columns_per_row`], so cells that do not exist are not picked.
    pub fn indices_in_rect(&self, rect: Rect) -> Vec<usize> {
        let rect = normalize_rect(rect);
        match self.mode {
            LayoutMode::Detail => self.indices_in_rect_detail(rect),
            LayoutMode::Grid => self.indices_in_rect_grid(rect),
        }
    }

    /// Rectangle intersection for row-based (Detail/Tree). Decided by the y direction only.
    fn indices_in_rect_detail(&self, rect: Rect) -> Vec<usize> {
        let row_h = self.metrics.row_height;
        if self.item_count == 0 || row_h <= 0 {
            return Vec::new();
        }
        // Viewport coordinates → content coordinates with just below the header as 0. No rows are
        // drawn in the header area, so first clamp to the header's bottom edge in viewport
        // coordinates (if mapped to content coordinates before clamping, then while scrolled it
        // would pick up the rows above that are hidden behind the header).
        let header_h = self.metrics.header_height;
        let top_client = rect.y.max(header_h);
        let bottom_client = (rect.y + rect.height).max(header_h);
        if bottom_client <= top_client {
            return Vec::new();
        }
        let top = top_client - header_h + self.scroll_offset;
        let bottom = bottom_client - header_h + self.scroll_offset;
        let first_row = (top / row_h) as usize;
        let last_row_inclusive = ((bottom - 1) / row_h) as usize;
        // In group view (#880), pick only the item rows among the rows touched. Row → display-order
        // index is "the number of item rows before that row", and the index stays contiguous even
        // across headings.
        let first = self.indices_before_row(first_row);
        let last = self.indices_before_row(last_row_inclusive + 1);
        if first >= self.item_count || first >= last {
            return Vec::new();
        }
        (first..last.min(self.item_count)).collect()
    }

    /// Rectangle intersection for the grid. Of the Cartesian product of cell rows × cell columns,
    /// returns the indexes within the item count in ascending order. In group view (#1291) a
    /// heading band has no cells, so even when spanning one, only cells are picked.
    fn indices_in_rect_grid(&self, rect: Rect) -> Vec<usize> {
        let (cell_w, cell_h) = (self.grid.cell_width, self.grid.cell_height);
        if self.item_count == 0 || cell_w <= 0 || cell_h <= 0 {
            return Vec::new();
        }
        if let Some(grid) = self.grid_groups() {
            return grid.indices_in_rect(Rect {
                y: rect.y + self.scroll_offset,
                ..rect
            });
        }
        let top = rect.y + self.scroll_offset;
        let bottom = top + rect.height;
        let right = rect.x + rect.width;
        if bottom <= 0 || right <= 0 {
            return Vec::new();
        }
        let cols = self.columns_per_row();
        let first_row = (top.max(0) / cell_h) as usize;
        let last_row = ((bottom - 1) / cell_h) as usize;
        let first_col = (rect.x.max(0) / cell_w) as usize;
        let last_col = ((right - 1) / cell_w) as usize;
        if first_col >= cols {
            return Vec::new();
        }
        let last_col = last_col.min(cols - 1);
        let mut out = Vec::new();
        for row in first_row..=last_row {
            for col in first_col..=last_col {
                let index = row * cols + col;
                if index < self.item_count {
                    out.push(index);
                }
            }
        }
        out
    }

    /// Returns which column viewport coordinate `x` belongs to. `None` if outside the column
    /// widths.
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
                    column: super::super::columns::NAME,
                    width: 200,
                    right_aligned: false,
                },
                ColumnSpec {
                    column: super::super::columns::SIZE,
                    width: 100,
                    right_aligned: true,
                },
                ColumnSpec {
                    column: super::super::columns::TYPE,
                    width: 100,
                    right_aligned: false,
                },
                ColumnSpec {
                    column: super::super::columns::MODIFIED,
                    width: 150,
                    right_aligned: false,
                },
            ],
        }
    }

    fn layouter() -> Layouter {
        let mut l = Layouter::new(metrics());
        l.set_item_count(100);
        l.set_viewport_height(224); // header 24 + row area 200 (= 10 rows)
        l
    }

    #[test]
    fn row_rect_stacks_below_header() {
        let l = layouter();
        // index 0: just below the header, scroll 0.
        assert_eq!(
            l.row_rect(0),
            Some(Rect {
                x: 0,
                y: 24,
                width: 550,
                height: 20
            })
        );
        // index 3: 24 + 3*20 = 84.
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
        // index 0: 24 - 50 = -26 (hidden above the screen).
        assert_eq!(l.row_rect(0).unwrap().y, -26);
    }

    #[test]
    fn column_x_is_cumulative() {
        let l = layouter();
        assert_eq!(l.column_x(0), Some(0));
        assert_eq!(l.column_x(1), Some(200));
        assert_eq!(l.column_x(2), Some(300));
        assert_eq!(l.column_x(3), Some(400));
        // Allowed up to one past the end (the total width).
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
        // Row area 200 → max scroll 1800.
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

    /// **Growing** the viewport moves the scroll position (#1967).
    ///
    /// Growing is not just "the visible range increases". `max_scroll_offset` shrinks, so
    /// `clamp_scroll` takes effect, and **the same row is no longer drawn at the same y**. This is
    /// why the view side (`WM_SIZE`) must invalidate the whole surface — the correct appearance of
    /// the retained pixels has changed.
    #[test]
    fn growing_the_viewport_moves_the_scroll_offset() {
        let mut l = layouter(); // 100 rows × 20px, row area 200px → max_scroll 1800
        l.set_scroll_offset(1800);
        assert_eq!(l.scroll_offset(), 1800);

        // Grow to a row area of 1000px → max_scroll shrinks to 2000 - 1000 = 1000.
        l.set_viewport_height(24 + 1000);
        assert_eq!(l.max_scroll_offset(), 1000);
        assert_eq!(l.scroll_offset(), 1000);

        // Growing until all rows fit rounds it to 0.
        l.set_viewport_height(24 + 2000);
        assert_eq!(l.max_scroll_offset(), 0);
        assert_eq!(l.scroll_offset(), 0);
    }

    #[test]
    fn max_scroll_zero_when_content_fits() {
        let mut l = Layouter::new(metrics());
        l.set_item_count(3);
        l.set_viewport_height(224); // row area 200 > 3 rows (60)
        assert_eq!(l.max_scroll_offset(), 0);
    }

    #[test]
    fn visible_range_at_top() {
        let l = layouter();
        // Row area 200 / row height 20 = exactly 10 rows.
        assert_eq!(l.visible_range(), (0, 10));
    }

    #[test]
    fn visible_range_with_partial_rows() {
        let mut l = layouter();
        l.set_scroll_offset(10); // the 1st row is half hidden
        let (first, last) = l.visible_range();
        // first: 10/20 = 0. bottom = 10+200 = 210 → (210-1)/20 = 10 → last = 11.
        assert_eq!((first, last), (0, 11));
    }

    #[test]
    fn visible_range_scrolled_to_bottom() {
        let mut l = layouter();
        l.set_scroll_offset(1800); // the end
        let (first, last) = l.visible_range();
        // first = 1800/20 = 90. Up to the end, 100.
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
        // The viewport is at most the header → the row drawing area is 0px.
        l.set_viewport_height(24);
        assert_eq!(l.visible_range(), (0, 0));
        l.set_viewport_height(10);
        assert_eq!(l.visible_range(), (0, 0));
    }

    #[test]
    fn hit_test_maps_point_to_index() {
        let l = layouter();
        // The first row just below the header.
        assert_eq!(l.hit_test(10, 24), Some(0));
        // Just before the bottom edge of the index 0 row.
        assert_eq!(l.hit_test(10, 43), Some(0));
        // The top of the index 1 row.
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
        assert!(l.hit_test(550, 24).is_none()); // the total width is exclusive
        assert!(l.hit_test(600, 24).is_none());
    }

    #[test]
    fn hit_test_below_last_row_is_none() {
        let mut l = Layouter::new(metrics());
        l.set_item_count(3);
        l.set_viewport_height(224);
        // Below 3 rows (60px), a margin with no rows.
        assert!(l.hit_test(10, 24 + 60).is_none());
    }

    #[test]
    fn hit_test_respects_scroll() {
        let mut l = layouter();
        l.set_scroll_offset(40); // scrolled by 2 rows
        // Just below the header becomes index 2.
        assert_eq!(l.hit_test(10, 24), Some(2));
    }

    #[test]
    fn offset_to_reveal_scrolls_into_view() {
        let mut l = layouter(); // 100 items, row area 200px (= 10 rows), row height 20
        // Near the top is already visible, so it does not move.
        assert_eq!(l.offset_to_reveal(0), 0);
        assert_eq!(l.offset_to_reveal(9), 0);
        // index 10 overflows below → align to the bottom edge. bottom=11*20=220, view=200 → 20.
        assert_eq!(l.offset_to_reveal(10), 20);
        // To a row above while scrolled down → align to the top edge.
        l.set_scroll_offset(400);
        assert_eq!(l.offset_to_reveal(5), 100); // row_top = 5*20
        // The end stops at the max scroll amount.
        assert_eq!(l.offset_to_reveal(99), 1800);
    }

    // The verification of the column config string round trip and the sort role mapping was moved
    // to the tests on the column registry side (`super::super::columns`) (#887: the Column enum was
    // removed).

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

    // ============================================================
    // Rectangle intersection (#838 rubber band selection)
    // ============================================================

    #[test]
    fn rect_from_points_normalizes_drag_direction() {
        // Top left → bottom right.
        assert_eq!(
            rect_from_points((10, 20), (50, 80)),
            Rect {
                x: 10,
                y: 20,
                width: 40,
                height: 60
            }
        );
        // Bottom right → top left (negative width/height) gives the same rectangle.
        assert_eq!(
            rect_from_points((50, 80), (10, 20)),
            Rect {
                x: 10,
                y: 20,
                width: 40,
                height: 60
            }
        );
        // The direction that did not move also keeps 1px (so a horizontal drag does not miss the
        // grabbed row).
        assert_eq!(
            rect_from_points((30, 40), (90, 40)),
            Rect {
                x: 30,
                y: 40,
                width: 60,
                height: 1
            }
        );
    }

    #[test]
    fn indices_in_rect_detail_covers_crossed_rows() {
        let l = layouter(); // header 24, row height 20, 100 items
        // 2 rows from just below the header (y 24..64).
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 24), (100, 63))),
            vec![0, 1]
        );
        // Spanning from the middle of a row to the middle of another includes every row touched.
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 35), (100, 70))),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn indices_in_rect_detail_ignores_x() {
        let l = layouter();
        // The total column width is 550. Dragging vertically only in the margin to its right still
        // picks up rows (following Explorer).
        assert!(
            l.hit_test(700, 30).is_none(),
            "it is a margin, so the hit test is None"
        );
        assert_eq!(
            l.indices_in_rect(rect_from_points((600, 24), (700, 63))),
            vec![0, 1]
        );
    }

    #[test]
    fn indices_in_rect_detail_respects_scroll_and_header() {
        let mut l = layouter();
        l.set_scroll_offset(40); // scrolled by 2 rows
        // Just below the header is index 2.
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 24), (100, 43))),
            vec![2]
        );
        // The part over the header has no rows, so only the part inside the row area is a target.
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 0), (100, 43))),
            vec![2]
        );
    }

    #[test]
    fn indices_in_rect_detail_clamps_to_item_count() {
        let mut l = Layouter::new(metrics());
        l.set_item_count(3);
        l.set_viewport_height(224);
        // Even when stretched below 3 rows (60px), it stops at the end.
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 24), (100, 500))),
            vec![0, 1, 2]
        );
        // Enclosing only the area below with no rows gives empty.
        assert!(
            l.indices_in_rect(rect_from_points((10, 200), (100, 300)))
                .is_empty()
        );
    }

    #[test]
    fn indices_in_rect_detail_empty_when_no_items() {
        let mut l = Layouter::new(metrics());
        l.set_viewport_height(224);
        assert!(
            l.indices_in_rect(rect_from_points((0, 0), (500, 500)))
                .is_empty()
        );
    }

    #[test]
    fn indices_in_rect_grid_covers_crossed_cells() {
        let l = grid_layouter(); // cells 100x120, 3 columns, 10 items
        // Enclose only the 1st cell.
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 10), (90, 100))),
            vec![0]
        );
        // The 4 cells of columns 0..1 × rows 0..1.
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 10), (110, 130))),
            vec![0, 1, 3, 4]
        );
    }

    #[test]
    fn indices_in_rect_grid_excludes_untouched_columns() {
        let l = grid_layouter();
        // Cut vertically through column 2 only (rows 0..1).
        assert_eq!(
            l.indices_in_rect(rect_from_points((210, 10), (290, 130))),
            vec![2, 5]
        );
        // The right margin beyond an integer multiple of the cell width (x >= 300) alone picks
        // nothing.
        assert!(
            l.indices_in_rect(rect_from_points((310, 10), (340, 130)))
                .is_empty()
        );
    }

    #[test]
    fn indices_in_rect_grid_respects_scroll_and_item_count() {
        let mut l = grid_layouter();
        l.set_scroll_offset(120); // 1 cell row
        // The top of the viewport is the 2nd cell row (index 3..5).
        assert_eq!(
            l.indices_in_rect(rect_from_points((0, 0), (299, 10))),
            vec![3, 4, 5]
        );
        // The last cell row is capped at 10 items (up to index 9; row 3 has only col 0).
        assert_eq!(
            l.indices_in_rect(rect_from_points((0, 0), (299, 300))),
            vec![3, 4, 5, 6, 7, 8, 9]
        );
    }

    // ============================================================
    // Grid mode (#535)
    // ============================================================

    /// A grid of 100x120 cells, width 350 (→ 3 columns), height 240 (no header, 2 cell rows), and
    /// 10 items.
    fn grid_layouter() -> Layouter {
        let mut m = metrics();
        m.header_height = 0; // the grid has no header
        let mut l = Layouter::new(m);
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        l.set_viewport_width(350);
        l.set_viewport_height(240);
        l.set_item_count(10);
        l
    }

    #[test]
    fn grid_columns_from_viewport_width() {
        let l = grid_layouter();
        assert_eq!(l.columns_per_row(), 3); // 350 / 100
    }

    #[test]
    fn grid_columns_never_zero_on_narrow_viewport() {
        let mut l = grid_layouter();
        l.set_viewport_width(40); // at least 1 column even below the cell width
        assert_eq!(l.columns_per_row(), 1);
        l.set_viewport_width(0);
        assert_eq!(l.columns_per_row(), 1);
    }

    #[test]
    fn grid_cell_rect_places_row_major() {
        let l = grid_layouter();
        // index 0: top left.
        assert_eq!(
            l.cell_rect(0),
            Some(Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 120
            })
        );
        // index 1: the next column in the same row.
        assert_eq!(l.cell_rect(1).unwrap().x, 100);
        assert_eq!(l.cell_rect(1).unwrap().y, 0);
        // index 3: with 3 columns, the first column of the next cell row.
        assert_eq!(
            l.cell_rect(3).unwrap(),
            Rect {
                x: 0,
                y: 120,
                width: 100,
                height: 120
            }
        );
        // Out of range.
        assert!(l.cell_rect(10).is_none());
    }

    #[test]
    fn grid_cell_rect_shifts_with_scroll() {
        let mut l = grid_layouter();
        l.set_scroll_offset(50);
        // index 0's y moves up by the scroll amount.
        assert_eq!(l.cell_rect(0).unwrap().y, -50);
        // index 3 (the 2nd cell row): 120 - 50 = 70.
        assert_eq!(l.cell_rect(3).unwrap().y, 70);
    }

    #[test]
    fn grid_content_and_max_scroll() {
        let l = grid_layouter();
        // 10 items / 3 columns = ceil 4 cell rows. 4 * 120 = 480.
        assert_eq!(l.content_height(), 480);
        // Row area 240 → max scroll 240.
        assert_eq!(l.max_scroll_offset(), 240);
    }

    #[test]
    fn grid_visible_range_at_top() {
        let l = grid_layouter();
        // 240 / 120 = 2 cell rows → 2 * 3 = 6 cells.
        assert_eq!(l.visible_range(), (0, 6));
    }

    #[test]
    fn grid_visible_range_scrolled() {
        let mut l = grid_layouter();
        l.set_scroll_offset(120); // 1 cell row
        // first_row = 1 → first = 3. bottom = 120 + 240 = 360 → (360-1)/120 = 2 → last_row_incl 2
        // → last = 3 * 3 = 9.
        assert_eq!(l.visible_range(), (3, 9));
    }

    #[test]
    fn grid_visible_range_clamps_last_to_item_count() {
        let mut l = grid_layouter();
        l.set_scroll_offset(240); // the end (2 cell rows)
        // first_row = 2 → first = 6. The end is capped at 10 items.
        assert_eq!(l.visible_range(), (6, 10));
    }

    #[test]
    fn grid_visible_range_empty_when_no_items() {
        let mut l = grid_layouter();
        l.set_item_count(0);
        assert_eq!(l.visible_range(), (0, 0));
    }

    #[test]
    fn grid_hit_test_maps_point_to_index() {
        let l = grid_layouter();
        assert_eq!(l.hit_test(10, 10), Some(0)); // row 0 col 0
        assert_eq!(l.hit_test(110, 10), Some(1)); // row 0 col 1
        assert_eq!(l.hit_test(210, 10), Some(2)); // row 0 col 2
        assert_eq!(l.hit_test(10, 130), Some(3)); // row 1 col 0
    }

    #[test]
    fn grid_hit_test_right_margin_is_none() {
        let l = grid_layouter();
        // Width 350, 3 columns * 100 = 300. x ∈ [300, 350) is column 3 (out of range) = the right
        // margin.
        assert_eq!(l.hit_test(320, 10), None);
    }

    #[test]
    fn grid_hit_test_below_last_item_is_none() {
        let l = grid_layouter();
        // 10 items, 3 columns → cell rows 0..3 (up to index 9). A y equivalent to row 4 is not
        // reached even at max scroll, but poking below the bottom edge of the last cell row at the
        // end of the scroll gives None.
        let mut l2 = l;
        l2.set_scroll_offset(240);
        // content_y = 200 + 240 = 440 → row 3. col 1 → index 10 (out of range).
        assert_eq!(l2.hit_test(110, 200), None);
    }

    #[test]
    fn grid_offset_to_reveal_scrolls_cell_row_into_view() {
        let mut l = grid_layouter();
        // The first cell row is visible.
        assert_eq!(l.offset_to_reveal(0), 0);
        assert_eq!(l.offset_to_reveal(5), 0); // cell row 1 also fits in the 240 frame
        // index 6 (cell row 2) overflows below → align to the bottom edge. bottom=3*120=360,
        // view=240 → 120.
        assert_eq!(l.offset_to_reveal(6), 120);
        // To an upper cell row while scrolled down → align to the top edge.
        l.set_scroll_offset(240);
        assert_eq!(l.offset_to_reveal(0), 0);
    }

    // ============================================================
    // Group view (#880)
    // ============================================================

    /// The layout of `..` (1 row) plus 3 groups (2 items / collapsed / 1 item). The row order is
    ///
    /// ```text
    /// row 0: ..            (index 0)
    /// row 1: [heading 0]
    /// row 2: index 1
    /// row 3: index 2
    /// row 4: [heading 1]   ← collapsed (0 items)
    /// row 5: [heading 2]
    /// row 6: index 3
    /// ```
    fn grouped_layouter() -> Layouter {
        let mut l = Layouter::new(metrics());
        l.set_item_count(4);
        l.set_group_layout(Some(GroupLayout::new(1, vec![2, 0, 1])));
        l.set_viewport_height(24 + 200); // header 24 + row area 200 (= 10 rows) → all 7 rows visible
        l
    }

    #[test]
    fn group_layout_maps_indices_to_rows_across_headers() {
        let g = GroupLayout::new(1, vec![2, 0, 1]);
        assert_eq!(g.item_count(), 4);
        assert_eq!(g.total_rows(), 7);
        assert_eq!(g.row_of_index(0), 0, "`..` comes before the headings");
        assert_eq!(g.row_of_index(1), 2);
        assert_eq!(g.row_of_index(2), 3);
        // It crosses the 1 heading row of the collapsed group, so index 3 jumps by 2 rows.
        assert_eq!(g.row_of_index(3), 6);
        assert_eq!(g.header_row(0), Some(1));
        assert_eq!(g.header_row(1), Some(4));
        assert_eq!(g.header_row(2), Some(5));
        assert_eq!(g.header_row(3), None);
    }

    #[test]
    fn group_layout_row_kind_identifies_every_row() {
        let g = GroupLayout::new(1, vec![2, 0, 1]);
        let kinds: Vec<Option<RowKind>> = (0..8).map(|r| g.row_kind(r)).collect();
        assert_eq!(
            kinds,
            vec![
                Some(RowKind::Item(0)),
                Some(RowKind::Header(0)),
                Some(RowKind::Item(1)),
                Some(RowKind::Item(2)),
                Some(RowKind::Header(1)),
                Some(RowKind::Header(2)),
                Some(RowKind::Item(3)),
                None,
            ]
        );
    }

    #[test]
    fn group_layout_row_kind_and_row_of_index_are_inverse() {
        // If the mappings disagree, the clicked row and the selected row are out of step. Pin the
        // round trip for every row.
        let g = GroupLayout::new(1, vec![2, 0, 1]);
        for row in 0..g.total_rows() {
            if let Some(RowKind::Item(index)) = g.row_kind(row) {
                assert_eq!(g.row_of_index(index), row, "round trip of row {row}");
            }
        }
    }

    /// Visible index → group position. `..` belongs to no group (the convention of #880).
    ///
    /// If this is off by one, ← ends up "collapsing the neighboring group" (#1292).
    #[test]
    fn group_layout_maps_each_index_to_the_group_that_contains_it() {
        let g = GroupLayout::new(1, vec![2, 0, 1]);
        // 0 = `..`, 1,2 = group 0, (group 1 is collapsed with 0 items), 3 = group 2.
        let owners: Vec<Option<usize>> = (0..5).map(|i| g.group_of_index(i)).collect();
        assert_eq!(owners, vec![None, Some(0), Some(0), Some(2), None]);
        // Check against the reverse direction (group → the visible index of its first item). A
        // collapsed group's `first_index_of` is "the position it would come to if expanded" = the
        // same value as the next group's first.
        assert_eq!(g.first_index_of(0), Some(1));
        assert_eq!(g.first_index_of(1), Some(3));
        assert_eq!(g.first_index_of(2), Some(3));
        assert_eq!(g.first_index_of(3), None);
        for i in 0..g.item_count() {
            if let Some(owner) = g.group_of_index(i) {
                assert!(
                    g.first_index_of(owner).is_some_and(|first| first <= i),
                    "index {i} is after the start of group {owner}"
                );
            }
        }
    }

    /// In a list without `..`, visible index 0 is the first item of the first group.
    #[test]
    fn group_of_index_without_a_leading_row() {
        let g = GroupLayout::new(0, vec![2, 3]);
        assert_eq!(g.group_of_index(0), Some(0));
        assert_eq!(g.group_of_index(1), Some(0));
        assert_eq!(g.group_of_index(2), Some(1));
        assert_eq!(g.group_of_index(5), None, "beyond the item count");
        assert_eq!(g.first_index_of(0), Some(0));
    }

    #[test]
    fn group_layout_without_leading_row() {
        // Even in a list without `..` (such as search results other than directly under a drive),
        // the first group's heading is row 0.
        let g = GroupLayout::new(0, vec![2, 3]);
        assert_eq!(g.header_row(0), Some(0));
        assert_eq!(g.row_of_index(0), 1);
        assert_eq!(g.header_row(1), Some(3));
        assert_eq!(g.row_of_index(2), 4);
        assert_eq!(g.total_rows(), 7);
    }

    #[test]
    fn grouped_row_rect_leaves_room_for_headers() {
        let l = grouped_layouter();
        // index 0 (`..`) is just below the header.
        assert_eq!(l.row_rect(0).unwrap().y, 24);
        // index 1 is row 2, with 1 heading row in between.
        assert_eq!(l.row_rect(1).unwrap().y, 24 + 2 * 20);
        assert_eq!(l.row_rect(3).unwrap().y, 24 + 6 * 20);
        assert!(l.row_rect(4).is_none(), "beyond the item count");
        // A heading's rectangle has the same height as a row and fits in the gap between rows.
        assert_eq!(l.header_rect(0).unwrap().y, 24 + 20);
        assert_eq!(l.header_rect(2).unwrap().y, 24 + 5 * 20);
        assert!(l.header_rect(3).is_none());
    }

    #[test]
    fn grouped_content_height_counts_header_rows() {
        let l = grouped_layouter();
        // 4 item rows + 3 heading rows = 7 rows. If the headings were left out of the count, you
        // could not scroll to the end.
        assert_eq!(l.content_height(), 140);
    }

    #[test]
    fn grouped_hit_test_returns_none_on_a_header_row() {
        let l = grouped_layouter();
        assert_eq!(l.hit_test(10, 24), Some(0), "row 0 is `..`");
        assert_eq!(l.hit_test(10, 24 + 20), None, "row 1 is a heading");
        assert_eq!(l.hit_test(10, 24 + 2 * 20), Some(1));
        assert_eq!(
            l.hit_test(10, 24 + 4 * 20),
            None,
            "the heading of a collapsed group"
        );
        assert_eq!(l.hit_test(10, 24 + 6 * 20), Some(3));
    }

    #[test]
    fn grouped_hit_test_group_header_ignores_x() {
        let l = grouped_layouter();
        assert_eq!(l.hit_test_group_header(10, 24 + 20), Some(0));
        assert_eq!(l.hit_test_group_header(10, 24 + 4 * 20), Some(1));
        assert_eq!(l.hit_test_group_header(10, 24), None, "an item row");
        // The heading can be grabbed even in the margin to the right of the total column width
        // (550) (because headings are drawn at full width).
        assert!(
            l.hit_test(700, 24 + 20).is_none(),
            "the item hit test does not pick up outside the column widths"
        );
        assert_eq!(l.hit_test_group_header(700, 24 + 20), Some(0));
    }

    #[test]
    fn grouped_visible_range_skips_header_rows() {
        let mut l = grouped_layouter();
        l.set_viewport_height(24 + 60); // row area 60px = 3 rows
        // row 0..3 = `..`, heading 0, index1 → display-order indexes are 0..2.
        assert_eq!(l.visible_range(), (0, 2));
        // Only the heading at row 1 is visible.
        assert_eq!(l.visible_group_range(), (0, 1));

        l.set_scroll_offset(4 * 20); // from row 4
        // row 4..7 = heading 1, heading 2, index3 → display-order indexes are 3..4.
        assert_eq!(l.visible_range(), (3, 4));
        assert_eq!(l.visible_group_range(), (1, 3));
    }

    #[test]
    fn grouped_indices_in_rect_excludes_headers() {
        let l = grouped_layouter();
        // Enclosing only row 1 (a heading) gives empty.
        assert!(
            l.indices_in_rect(rect_from_points((10, 24 + 20), (100, 24 + 39)))
                .is_empty()
        );
        // Enclosing row 0..3 (`..` to index 2) gives 3 items, excluding the heading.
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 24), (100, 24 + 79))),
            vec![0, 1, 2]
        );
        // Even when spanning the 2 heading rows of collapsed groups, only item rows are picked (row
        // 3..=6).
        assert_eq!(
            l.indices_in_rect(rect_from_points((10, 24 + 3 * 20), (100, 24 + 7 * 20 - 1))),
            vec![2, 3]
        );
        // A range touching only the 2 heading rows (row 4..=5) is empty.
        assert!(
            l.indices_in_rect(rect_from_points((10, 24 + 4 * 20), (100, 24 + 6 * 20 - 1)))
                .is_empty()
        );
    }

    #[test]
    fn grouped_offset_to_reveal_accounts_for_headers() {
        let mut l = grouped_layouter();
        l.set_viewport_height(24 + 60); // a row area of 3 rows
        // index 3 is row 6. bottom = 7*20 = 140, view = 60 → 80.
        assert_eq!(l.offset_to_reveal(3), 80);
        // Going back up is also based on the row number. index 1 is row 2 → aligned to the top: 40.
        l.set_scroll_offset(80);
        assert_eq!(l.offset_to_reveal(1), 40);
    }

    /// Scroll following when focus moves to a heading (#1292). The same arithmetic as item rows;
    /// only the row used as the reference changes to the heading row.
    #[test]
    fn offset_to_reveal_header_scrolls_the_header_row_into_view() {
        let mut l = grouped_layouter();
        l.set_viewport_height(24 + 60); // a row area of 3 rows
        // Group 2's heading is row 5. bottom = 6*20 = 120, view = 60 → 60.
        assert_eq!(l.offset_to_reveal_header(2), Some(60));
        // Going back up is also based on the row number. Group 0's heading is row 1 → aligned to
        // the top: 20.
        l.set_scroll_offset(60);
        assert_eq!(l.offset_to_reveal_header(0), Some(20));
        // If the whole is already visible, do not scroll.
        l.set_scroll_offset(20);
        assert_eq!(l.offset_to_reveal_header(0), Some(20));
        assert_eq!(l.offset_to_reveal_header(3), None, "out of range");
        // If not grouped, headings do not exist.
        l.set_group_layout(None);
        assert_eq!(l.offset_to_reveal_header(0), None);
    }

    /// The same group layout takes effect when switching to the grid (#1291). It is not the Details
    /// view's uniform-height row model but a geometry stacking "heading band + `ceil(item count /
    /// column count)` cell rows".
    #[test]
    fn grid_mode_lays_the_groups_out_as_header_bands_and_cell_rows() {
        let mut l = grouped_layouter();
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        l.set_viewport_width(350); // 3 columns
        // The number of rows in reading order (4 items + 3 headings) does not depend on the mode.
        assert_eq!(l.total_rows(), 7);
        // `..` 1 cell row + heading + group 0 (2 items = 1 cell row) + heading (collapsed) +
        // heading + 1 cell row.
        assert_eq!(l.content_height(), 120 + 20 + 120 + 20 + 20 + 120);
        assert_eq!(l.header_rect(0).unwrap().y, 120);
        assert_eq!(
            l.header_rect(0).unwrap().width,
            350,
            "the heading is full width"
        );
        assert_eq!(l.cell_rect(1).unwrap().y, 140);
        assert_eq!(l.cell_rect(2).unwrap().x, 100);
        assert_eq!(
            l.header_rect(1).unwrap().y,
            260,
            "when collapsed, only the band"
        );
        assert_eq!(l.cell_rect(3).unwrap().y, 300);
        // A heading band is not caught by the item hit test and can be grabbed only as a heading.
        assert_eq!(l.hit_test(10, 130), None);
        assert_eq!(l.hit_test_group_header(10, 130), Some(0));
        assert_eq!(l.hit_test(10, 150), Some(1));
        assert_eq!(l.hit_test_group_header(10, 150), None);
    }

    /// In the grid's group view, the visible range, rectangle selection, scroll following and
    /// vertical movement are all derived from the geometry that accounts for heading bands (#1291).
    #[test]
    fn grid_groups_drive_visibility_selection_and_navigation() {
        let mut l = grouped_layouter();
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        l.set_viewport_width(350); // 3 columns
        l.set_viewport_height(24 + 140); // row area 140px
        // 140px from the top covers `..` (0..120) and group 0's heading band (120..140).
        assert_eq!(l.visible_range(), (0, 1));
        assert_eq!(l.visible_group_range(), (0, 1));
        // Scrolling to the last group brings the collapsed group's heading into the drawing targets
        // too (it has not a single cell row, so it does not appear on the visible index side).
        l.set_scroll_offset(260);
        assert_eq!(l.visible_range(), (3, 4));
        assert_eq!(l.visible_group_range(), (1, 3));
        // Rectangle selection picks only cells even when spanning heading bands.
        l.set_scroll_offset(0);
        assert_eq!(
            l.indices_in_rect(rect_from_points((0, 0), (299, 419))),
            vec![0, 1, 2, 3]
        );
        // Scroll following uses the position shifted down by the heading bands as its reference.
        assert_eq!(l.offset_to_reveal(3), 420 - 140);
        assert_eq!(l.offset_to_reveal_header(2), Some(300 - 140));
        // Vertical movement lands on a heading at the edge of a block.
        assert_eq!(l.grid_neighbor(1, false), Some(GridSpot::Header(0)));
        assert_eq!(l.grid_neighbor(2, true), Some(GridSpot::Header(1)));
        assert_eq!(
            l.grid_neighbor(3, true),
            None,
            "the last row of the final block"
        );
    }

    /// The vertical movement that "does not step on headings", used by range extension with Shift
    /// and by page movement (#1291). The heading of a collapsed group occupies no visible index, so
    /// crossing it passes through to the next group.
    #[test]
    fn grid_navigation_can_step_over_headers_for_range_selection() {
        let mut l = grouped_layouter();
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        l.set_viewport_width(350); // 3 columns
        // The contrast between the version that makes headings stopping points and the one that
        // crosses them.
        assert_eq!(l.grid_neighbor(1, false), Some(GridSpot::Header(0)));
        assert_eq!(
            l.grid_neighbor_item(1, false),
            Some(0),
            "passes through to `..`"
        );
        assert_eq!(l.grid_neighbor(2, true), Some(GridSpot::Header(1)));
        assert_eq!(
            l.grid_neighbor_item(2, true),
            Some(3),
            "crosses collapsed group 1 to the first of group 2"
        );
        // At the start and end there is no landing point after crossing.
        assert_eq!(l.grid_neighbor_item(0, false), None);
        assert_eq!(l.grid_neighbor_item(3, true), None);
    }

    /// When the column count changes, the grid's block heights change. If `set_viewport_width` did
    /// not rebuild the geometry, hit testing would stay out of step with the old column count only
    /// right after a resize.
    #[test]
    fn grid_groups_reflow_when_the_viewport_width_changes() {
        let mut l = grouped_layouter();
        l.set_mode(LayoutMode::Grid);
        l.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        l.set_viewport_width(350); // 3 columns → group 0 (2 items) is 1 cell row
        assert_eq!(l.header_rect(1).unwrap().y, 260);
        l.set_viewport_width(100); // 1 column → group 0 is 2 cell rows
        assert_eq!(l.header_rect(1).unwrap().y, 380);
        assert_eq!(l.cell_rect(2).unwrap().y, 260);
    }

    #[test]
    fn clearing_the_group_layout_restores_flat_geometry() {
        let mut l = grouped_layouter();
        l.set_group_layout(None);
        assert_eq!(l.total_rows(), 4);
        assert_eq!(l.content_height(), 80);
        assert_eq!(l.row_rect(1).unwrap().y, 24 + 20);
        assert_eq!(l.hit_test(10, 24 + 20), Some(1));
        assert_eq!(l.visible_group_range(), (0, 0));
    }

    /// A grid that is not grouped keeps the flat cell layout as before (#535).
    #[test]
    fn grid_without_groups_keeps_the_flat_cell_geometry() {
        let mut l = grid_layouter();
        l.set_group_layout(None);
        assert_eq!(l.content_height(), 480); // 10 items / 3 columns = 4 cell rows
        assert_eq!(l.cell_rect(3).unwrap().y, 120);
        assert_eq!(l.visible_group_range(), (0, 0));
        assert!(l.header_rect(0).is_none());
        assert_eq!(
            l.grid_neighbor(3, false),
            None,
            "with no geometry, fall back to the old arithmetic"
        );
    }

    #[test]
    fn set_mode_switches_geometry() {
        let mut l = grid_layouter();
        // In the grid, content_height is cell-based.
        assert_eq!(l.content_height(), 480);
        // Returning to Detail makes it row-based (10 items * row_height 20 = 200).
        l.set_mode(LayoutMode::Detail);
        assert_eq!(l.content_height(), 200);
        assert_eq!(l.mode(), LayoutMode::Detail);
    }

    // ============================================================
    // content_span (#2294 scroll marker)
    // ============================================================

    #[test]
    fn content_span_matches_row_rect_plus_scroll() {
        // No groups.
        let mut l = layouter();
        for &scroll in &[0, 50] {
            l.set_scroll_offset(scroll);
            for i in [0usize, 3, 99] {
                let row = l.row_rect(i).unwrap();
                let span = l.content_span(i).unwrap();
                assert_eq!(
                    row.y + l.scroll_offset() - 24,
                    span.0,
                    "index {i} scroll {scroll}"
                );
                assert_eq!(row.height, span.1);
            }
        }
        assert!(l.content_span(100).is_none());

        // With group view.
        let mut g = grouped_layouter();
        for &scroll in &[0, 40] {
            g.set_scroll_offset(scroll);
            for i in 0..4usize {
                let row = g.row_rect(i).unwrap();
                let span = g.content_span(i).unwrap();
                assert_eq!(
                    row.y + g.scroll_offset() - 24,
                    span.0,
                    "index {i} scroll {scroll}"
                );
                assert_eq!(row.height, span.1);
            }
        }
        assert!(g.content_span(4).is_none());
    }

    #[test]
    fn content_span_matches_cell_rect() {
        // A flat grid.
        let mut l = grid_layouter();
        for &scroll in &[0, 120] {
            l.set_scroll_offset(scroll);
            for i in 0..10usize {
                let cell = l.cell_rect(i).unwrap();
                let span = l.content_span(i).unwrap();
                assert_eq!(
                    cell.y + l.scroll_offset(),
                    span.0,
                    "index {i} scroll {scroll}"
                );
                assert_eq!(cell.height, span.1);
            }
        }
        assert!(l.content_span(10).is_none());

        // A grid with group view.
        let mut g = grouped_layouter();
        g.set_mode(LayoutMode::Grid);
        g.set_grid_metrics(GridMetrics {
            cell_width: 100,
            cell_height: 120,
            group_header_height: 20,
        });
        g.set_viewport_width(350);
        for &scroll in &[0, 200] {
            g.set_scroll_offset(scroll);
            for i in 0..4usize {
                let cell = g.cell_rect(i).unwrap();
                let span = g.content_span(i).unwrap();
                assert_eq!(
                    cell.y + g.scroll_offset(),
                    span.0,
                    "index {i} scroll {scroll}"
                );
                assert_eq!(cell.height, span.1);
            }
        }
        assert!(g.content_span(4).is_none());
    }
}
