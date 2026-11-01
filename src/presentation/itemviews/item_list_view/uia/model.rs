//! The pure logic of the UIA provider (#1223).
//!
//! Only the parts that touch neither an HWND nor COM are gathered here. The identity of elements
//! ([`Element`]) and the encoding of runtime IDs, the control types per mode, the shape of the
//! tree (whose child is whose) and the arithmetic of scroll percentages are all completed in this
//! module and made the target of unit tests. The COM side ([`root`](super::root) /
//! [`row`](super::row) / [`cell`](super::cell) / [`header`](super::header)) only reads the
//! `ViewState`, passes it here, and returns the answer that comes back as is.
//!
//! # The shape of the tree
//!
//! Only the Details view (List) is tabular, with column headers and cells.
//!
//! ```text
//! Root (List / Tree)
//! ├─ Header            ← List only
//! │  └─ HeaderItem × number of columns
//! ├─ GroupHeader       ← only while grouped (#880). Sits in the sequence of rows
//! └─ Row × number of items
//!    └─ Cell × number of columns     ← List only
//! ```
//!
//! The header is exposed as an element because `ITableProvider::GetColumnHeaders` /
//! `ITableItemProvider::GetColumnHeaderItems` have a contract to return **the header elements
//! themselves**. If these were left empty, then even while claiming the Table pattern, assistive
//! technology could not give columns names, and "12 KB" would be read aloud without saying which
//! column the value belongs to.
//!
//! # A group heading is a sibling of the rows (#1292)
//!
//! A group heading does **not contain** the rows under it. As a child of Root, it mixes into the
//! same sequence as the rows. The common UIA representation of a group is the nesting
//! `List → Group → ListItem`, but it is not adopted here.
//!
//! - The headings of this view are nothing but "a kind of row" in both geometry and input (#880:
//!   collapsing is a projection that drops items from the visible indexes, and a heading is an
//!   extra row that only the `Layouter` knows), and nesting would make the parent of a Row change
//!   dynamically as "the leading `..` is Root, the others are headings". As the branches of the
//!   walk grow, so do the routes by which a stale provider answers a different parent right after
//!   a sort.
//! - The MSAA side ([`accessible`](crate::presentation::itemviews::item_list_view::accessible))
//!   **cannot nest**, since a simple element cannot have children. If the shape of the tree were
//!   changed on one of the two, the same heading of the same view would be seen with a different
//!   structure by each assistive technology.
//!
//! The control type a heading takes is `Group`, which has a name (label and count) and
//! ExpandCollapse.

use crate::presentation::itemviews::item_list_view::ViewMode;
use crate::presentation::itemviews::layouter::{GroupLayout, RowKind};
use windows::Win32::UI::Accessibility::{
    ExpandCollapseState, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
    ExpandCollapseState_LeafNode, NavigateDirection, NavigateDirection_FirstChild,
    NavigateDirection_LastChild, NavigateDirection_NextSibling, NavigateDirection_Parent,
    NavigateDirection_PreviousSibling, ScrollAmount, ScrollAmount_LargeDecrement,
    ScrollAmount_LargeIncrement, ScrollAmount_NoAmount, ScrollAmount_SmallDecrement,
    ScrollAmount_SmallIncrement, UIA_CONTROLTYPE_ID, UIA_GroupControlTypeId,
    UIA_HeaderControlTypeId, UIA_HeaderItemControlTypeId, UIA_ListControlTypeId,
    UIA_ListItemControlTypeId, UIA_ScrollPatternNoScroll, UIA_TextControlTypeId,
    UIA_TreeControlTypeId, UIA_TreeItemControlTypeId, UiaAppendRuntimeId,
};

// ============================================================
// The identity of elements
// ============================================================

/// An element exposed to UIA.
///
/// It corresponds to MSAA's child id (display order + 1), but UIA requires a provider object per
/// element, so "which element" has to be carried around as a value. This enum is **the only
/// coordinate system**, and each provider on the COM side holds only this and the HWND.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum Element {
    /// The view itself (the fragment root).
    Root,
    /// The band of column headers.
    Header,
    /// A column header item, 0-based from the left.
    HeaderItem(usize),
    /// A row, 0-based in display order.
    Row(usize),
    /// A group heading (#1292). The value is the group position in [`GroupLayout`].
    GroupHeader(usize),
    /// A column cell inside a row.
    Cell { row: usize, column: usize },
}

/// The kind tag of a runtime ID. Each kind of element gets its own namespace.
const KIND_HEADER: i32 = 1;
/// The item version of [`KIND_HEADER`].
const KIND_HEADER_ITEM: i32 = 2;
/// A row.
const KIND_ROW: i32 = 3;
/// A cell.
const KIND_CELL: i32 = 4;
/// A group heading (#1292).
const KIND_GROUP: i32 = 5;

impl Element {
    /// Builds the UIA runtime ID. The root is `None` (it uses the host's HWND-based ID).
    ///
    /// The leading [`UiaAppendRuntimeId`] is a reserved value meaning "append the host's (HWND)
    /// ID in front of this array". Without it, the ID would collide with the same row of another
    /// window.
    ///
    /// The element mixes in **the generation of the axes on which its meaning can change**
    /// ([`Generation`]): a row the generation of the order, a header item the generation of the
    /// column layout, a cell both. Without this, "different things would have the same ID", and
    /// the client would operate them believing they are the same element. With it mixed in, the
    /// ID changes at the moment what it points at changes, and UIA treats it as a different
    /// element (in addition, the matching of `Generation` invalidates stale providers).
    pub(super) fn runtime_id(self, generation: Generation) -> Option<Vec<i32>> {
        let rows = generation.rows_tag();
        let cols = generation.columns_tag();
        let tail = match self {
            Element::Root => return None,
            Element::Header => vec![KIND_HEADER, cols],
            Element::HeaderItem(column) => vec![KIND_HEADER_ITEM, cols, column as i32],
            Element::Row(index) => vec![KIND_ROW, rows, index as i32],
            Element::GroupHeader(g) => vec![KIND_GROUP, rows, g as i32],
            Element::Cell { row, column } => {
                vec![KIND_CELL, rows, cols, row as i32, column as i32]
            }
        };
        let mut id = vec![UiaAppendRuntimeId as i32];
        id.extend(tail);
        Some(id)
    }

    /// On which of the row order and the column layout the meaning of this element depends.
    ///
    /// A provider matches only these axes. Looking at unrelated axes as well causes excessive
    /// rebuilding, such as every row's element becoming invalid just because one column was
    /// hidden.
    pub(super) fn depends_on(self) -> Depends {
        match self {
            // The root is the window itself. Its meaning changes with neither.
            Element::Root => Depends {
                rows: false,
                columns: false,
            },
            Element::Header | Element::HeaderItem(_) => Depends {
                rows: false,
                columns: true,
            },
            // A heading is rebuilt together with the row order (changing the group criterion,
            // toggling collapse).
            Element::Row(_) | Element::GroupHeader(_) => Depends {
                rows: true,
                columns: false,
            },
            Element::Cell { .. } => Depends {
                rows: true,
                columns: true,
            },
        }
    }
}

/// On which axes the meaning of an element depends ([`Element::depends_on`]).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) struct Depends {
    pub rows: bool,
    pub columns: bool,
}

/// The two version numbers that decide the meaning of an element.
///
/// - `rows`: the row order (`SelectionManager::structure_epoch`). A sort, a filter or a swap to
///   the same count makes the same display index point at a different item.
/// - `columns`: the column layout (`column_signature`). Switching the visible columns (#836) or
///   adding or removing the "Location" column (#653) makes the same column number point at a
///   different column.
///
/// A provider remembers the values from its creation and matches them against the current values
/// on every call. This prevents "operating a stale element after a sort and opening a different
/// file" and "a stale cell returning the value of a different column after a column was hidden".
///
/// Re-resolution by stable ID is not adopted. `ItemModel::visible_index_of` is a linear scan, so
/// in a folder of tens of thousands of items it costs O(n) per element and the whole walk drops
/// to O(n²). The tree model does not override `ItemModel::stable_id` in the first place (the
/// default display index is returned).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) struct Generation {
    rows: u64,
    columns: u64,
}

impl Generation {
    pub(super) fn new(rows: u64, columns: u64) -> Self {
        Generation { rows, columns }
    }

    /// Whether `other` matches `self` on the axes of `depends`.
    pub(super) fn matches(self, other: Generation, depends: Depends) -> bool {
        (!depends.rows || self.rows == other.rows)
            && (!depends.columns || self.columns == other.columns)
    }

    /// The value mixed into the runtime ID. It wraps around because it is narrowed to `i32`, but
    /// only adjacent generations need to be told apart, so there is no real harm.
    fn rows_tag(self) -> i32 {
        self.rows as u32 as i32
    }

    /// The column-layout version of [`Self::rows_tag`].
    fn columns_tag(self) -> i32 {
        self.columns as u32 as i32
    }
}

// ============================================================
// The shape of the tree
// ============================================================

/// The material that decides the shape of the tree. It is taken from the `ViewState` each time
/// (not held).
///
/// The group row layout (#1292) is borrowed from what the view holds. In a folder of tens of
/// thousands of items, copying it on every walk would be an unaffordable cost, so the tree is
/// walked while the `ViewState` is being read.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) struct Shape<'a> {
    /// The number of items being displayed (headings not included).
    pub count: usize,
    /// The number of columns. 0 in modes that do not expose columns.
    pub columns: usize,
    /// The group row layout. `None` when not grouped, or in a geometry that has no headings.
    pub groups: Option<&'a GroupLayout>,
}

impl<'a> Shape<'a> {
    /// Whether it is a shape that exposes columns (header items and cells).
    pub(super) fn has_columns(&self) -> bool {
        self.columns > 0
    }

    /// The number of rows including headings. It is also the number of Root's children (column
    /// headers excluded).
    pub(super) fn total_rows(&self) -> usize {
        self.groups.map_or(self.count, |g| g.total_rows())
    }

    /// Builds, from the values of the `ViewState`, the shape that is meaningful in this mode.
    ///
    /// `columns` takes effect only when [`mode_has_columns`] is true, and otherwise is reduced to
    /// 0. Confining the decision to this one place lets the side that walks the tree
    /// ([`navigate`]) not know the mode. The group row layout is in **reading order** (headings
    /// and items lined up in one column) and has the same shape in the Details view and the grid
    /// (#1291), so it is taken as is. Even when the on-screen arrangement becomes multi-column in
    /// the grid, the shape of the tree does not change.
    pub(super) fn new(
        mode: ViewMode,
        count: usize,
        columns: usize,
        groups: Option<&'a GroupLayout>,
    ) -> Self {
        let columns = if mode_has_columns(mode) { columns } else { 0 };
        Shape {
            count,
            columns,
            groups,
        }
    }

    /// The element at row number `row`. `None` if out of range.
    fn element_at_row(&self, row: usize) -> Option<Element> {
        match self.groups {
            None => (row < self.count).then_some(Element::Row(row)),
            Some(groups) => match groups.row_kind(row)? {
                RowKind::Item(index) => Some(Element::Row(index)),
                RowKind::Header(g) => Some(Element::GroupHeader(g)),
            },
        }
    }

    /// The row number an element occupies. Elements that occupy no row (the root, column headers,
    /// cells) give `None`.
    fn row_of_element(&self, element: Element) -> Option<usize> {
        match (element, self.groups) {
            (Element::Row(index), None) => Some(index),
            (Element::Row(index), Some(groups)) => Some(groups.row_of_index(index)),
            // A view that is not grouped has no headings.
            (Element::GroupHeader(g), Some(groups)) => groups.header_row(g),
            _ => None,
        }
    }
}

/// Whether this mode has columns (header items, cells).
///
/// Only List is tabular; Tree has a single Name column and Grid has no columns at all
/// (`build_tree_metrics` / `build_grid_metrics`). Exposing the tree's Name column as cells would
/// line up the same value as the row's name twice, so this is decided by the mode rather than by
/// the number of columns.
pub(super) fn mode_has_columns(mode: ViewMode) -> bool {
    match mode {
        ViewMode::List => true,
        ViewMode::Tree | ViewMode::Grid => false,
    }
}

/// The element reached by walking from `from` in `direction`. `None` if there is no destination.
///
/// The root's parent is not returned (UIA walks to the window via the host provider). In modes
/// that have no columns, no header-type element is returned at all — some clients keep holding a
/// stale provider after a mode switch, so walking from a header goes through the same decision.
pub(super) fn navigate(
    shape: &Shape,
    from: Element,
    direction: NavigateDirection,
) -> Option<Element> {
    /// The first child of the root: the header if there is one, otherwise the first row.
    fn first_child_of_root(shape: &Shape) -> Option<Element> {
        if shape.has_columns() {
            Some(Element::Header)
        } else {
            shape.element_at_row(0)
        }
    }

    /// A sibling of an element that occupies a row (a row, a group heading). The row number is
    /// shifted by ±1 and reinterpreted.
    fn sibling(shape: &Shape, from: Element, direction: NavigateDirection) -> Option<Element> {
        let row = shape.row_of_element(from)?;
        match direction {
            NavigateDirection_NextSibling => shape.element_at_row(row + 1),
            NavigateDirection_PreviousSibling => match row.checked_sub(1) {
                Some(prev) => shape.element_at_row(prev),
                // Before the first row comes the header (the header is also a child of the root, so
                // it connects as a sibling).
                None => shape.has_columns().then_some(Element::Header),
            },
            _ => None,
        }
    }

    let rows = shape.total_rows();
    match from {
        Element::Root => match direction {
            NavigateDirection_FirstChild => first_child_of_root(shape),
            // When there are no rows at all, the last child is the header (if there is one).
            NavigateDirection_LastChild if rows > 0 => shape.element_at_row(rows - 1),
            NavigateDirection_LastChild => shape.has_columns().then_some(Element::Header),
            _ => None,
        },
        Element::Header => match direction {
            NavigateDirection_Parent => Some(Element::Root),
            // The header is the first child of the root. There is no previous sibling, and the next
            // is the start of the row area.
            NavigateDirection_NextSibling if rows > 0 => shape.element_at_row(0),
            NavigateDirection_FirstChild if shape.has_columns() => Some(Element::HeaderItem(0)),
            NavigateDirection_LastChild if shape.has_columns() => {
                Some(Element::HeaderItem(shape.columns - 1))
            }
            _ => None,
        },
        Element::HeaderItem(column) => match direction {
            NavigateDirection_Parent => Some(Element::Header),
            NavigateDirection_NextSibling if column + 1 < shape.columns => {
                Some(Element::HeaderItem(column + 1))
            }
            NavigateDirection_PreviousSibling if column > 0 => {
                Some(Element::HeaderItem(column - 1))
            }
            _ => None,
        },
        Element::Row(index) => match direction {
            NavigateDirection_Parent => Some(Element::Root),
            NavigateDirection_FirstChild if shape.has_columns() => Some(Element::Cell {
                row: index,
                column: 0,
            }),
            NavigateDirection_LastChild if shape.has_columns() => Some(Element::Cell {
                row: index,
                column: shape.columns - 1,
            }),
            _ => sibling(shape, from, direction),
        },
        // A heading does not contain the rows under it (see "A group heading is a sibling of the
        // rows" at the top of the module), so it has no children.
        Element::GroupHeader(_) => match direction {
            NavigateDirection_Parent => Some(Element::Root),
            _ => sibling(shape, from, direction),
        },
        Element::Cell { row, column } => match direction {
            NavigateDirection_Parent => Some(Element::Row(row)),
            NavigateDirection_NextSibling if column + 1 < shape.columns => Some(Element::Cell {
                row,
                column: column + 1,
            }),
            NavigateDirection_PreviousSibling if column > 0 => Some(Element::Cell {
                row,
                column: column - 1,
            }),
            _ => None,
        },
    }
}

// ============================================================
// Control types
// ============================================================

/// The control type of the container itself: Tree for the tree, List for the file list (List /
/// Grid).
///
/// Even the Details view claims `List` rather than `DataGrid`. By the UIA specification List can
/// have the Grid / Table / Selection / Scroll patterns, so there is no need to change the type in
/// order to expose columns.
pub(super) fn container_control_type(mode: ViewMode) -> UIA_CONTROLTYPE_ID {
    match mode {
        ViewMode::Tree => UIA_TreeControlTypeId,
        ViewMode::List | ViewMode::Grid => UIA_ListControlTypeId,
    }
}

/// The control type of a row. It is decided as a pair with the container's type.
pub(super) fn item_control_type(mode: ViewMode) -> UIA_CONTROLTYPE_ID {
    match mode {
        ViewMode::Tree => UIA_TreeItemControlTypeId,
        ViewMode::List | ViewMode::Grid => UIA_ListItemControlTypeId,
    }
}

/// The control type of an element. Rows and the container are decided by the mode.
pub(super) fn control_type(mode: ViewMode, element: Element) -> UIA_CONTROLTYPE_ID {
    match element {
        Element::Root => container_control_type(mode),
        Element::Header => UIA_HeaderControlTypeId,
        Element::HeaderItem(_) => UIA_HeaderItemControlTypeId,
        Element::Row(_) => item_control_type(mode),
        // A group heading (#1292). A divider with a name (label and count) and ExpandCollapse.
        Element::GroupHeader(_) => UIA_GroupControlTypeId,
        // A cell is an element that only has its value read.
        Element::Cell { .. } => UIA_TextControlTypeId,
    }
}

/// Whether an element appears in assistive technology's "content view".
///
/// Column headers are the **structure** of the table, not its contents (the convention for the
/// Header / HeaderItem control types of UIA is `IsContentElement = false`). Exposing them as
/// content would make the column names read aloud as items every time you read on through the
/// list. They remain in the control view, so the route walked from `GetColumnHeaders` and the
/// resolution of "which column the value belongs to" are not affected.
pub(super) fn is_content_element(element: Element) -> bool {
    !matches!(element, Element::Header | Element::HeaderItem(_))
}

/// Whether an element can receive the keyboard focus.
///
/// The units of focus are only the view itself, rows and group headings. Column headers and cells
/// cannot be reached by Tab or by the arrow keys, so setting it would make assistive technology
/// misunderstand that "the focus can be moved there" and create a dead end. A heading can
/// actually be reached with ← (#1292).
pub(super) fn is_keyboard_focusable(element: Element) -> bool {
    matches!(
        element,
        Element::Root | Element::Row(_) | Element::GroupHeader(_)
    )
}

/// Whether to put the supplementary information of a row (type, size, modified time) in as
/// `FullDescription`.
///
/// It is not put in the mode that exposes columns (List). The same values also line up as column
/// cells, so putting them in would make assistive technology read them twice, once in the row's
/// description and once in each cell. In Tree / Grid, which have no cells, the same content as
/// MSAA's `accDescription` is put in here to equalize the amount of information.
pub(super) fn wants_full_description(mode: ViewMode) -> bool {
    !mode_has_columns(mode)
}

/// The expand state. A node that cannot expand (a file) is `LeafNode`.
pub(super) fn expand_collapse_state(expandable: bool, expanded: bool) -> ExpandCollapseState {
    if !expandable {
        ExpandCollapseState_LeafNode
    } else if expanded {
        ExpandCollapseState_Expanded
    } else {
        ExpandCollapseState_Collapsed
    }
}

// ============================================================
// Scrolling
// ============================================================

/// The vertical scroll percentage (0.0 to 100.0). [`UIA_ScrollPatternNoScroll`] if it cannot
/// scroll.
pub(super) fn scroll_percent(offset: i32, max_offset: i32) -> f64 {
    if max_offset <= 0 {
        return UIA_ScrollPatternNoScroll;
    }
    (offset.clamp(0, max_offset) as f64 / max_offset as f64) * 100.0
}

/// The proportion of the whole content that the viewport covers (0.0 to 100.0).
///
/// If the content is empty or fits entirely in the viewport, 100 (everything is visible).
pub(super) fn view_size_percent(viewport: i32, content: i32) -> f64 {
    if content <= 0 {
        return 100.0;
    }
    ((viewport.max(0) as f64 / content as f64) * 100.0).min(100.0)
}

/// Maps the requested value of `SetScrollPercent` to a scroll offset (px).
///
/// [`UIA_ScrollPatternNoScroll`] means "leave this axis unchanged", so `None`. A percentage out of
/// range also returns `None`, and the caller turns it into `E_INVALIDARG` (if it were silently
/// rounded, the client would interpret the request as accepted).
pub(super) fn offset_for_percent(percent: f64, max_offset: i32) -> Option<i32> {
    if percent == UIA_ScrollPatternNoScroll || !(0.0..=100.0).contains(&percent) {
        return None;
    }
    Some(((percent / 100.0) * max_offset as f64).round() as i32)
}

/// Maps a step of `Scroll` to a difference of the scroll offset (px). An unknown step gives
/// `None`.
pub(super) fn scroll_delta(amount: ScrollAmount, row_height: i32, page_height: i32) -> Option<i32> {
    match amount {
        ScrollAmount_NoAmount => Some(0),
        ScrollAmount_SmallDecrement => Some(-row_height),
        ScrollAmount_SmallIncrement => Some(row_height),
        ScrollAmount_LargeDecrement => Some(-page_height),
        ScrollAmount_LargeIncrement => Some(page_height),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tabular (List) shape. 3 rows, 4 columns. Not grouped.
    fn table() -> Shape<'static> {
        Shape::new(ViewMode::List, 3, 4, None)
    }

    /// The shape without columns (Tree). 3 rows.
    fn flat() -> Shape<'static> {
        Shape::new(ViewMode::Tree, 3, 1, None)
    }

    /// The shape of the grouped display (#1292): one `..` row, 3 groups (2 items / collapsed / 1
    /// item), for 4 items and 3 heading rows, 7 rows in total.
    ///
    /// The row order: `0=..` `1=heading 0` `2,3=items` `4=heading 1 (collapsed)` `5=heading 2`
    /// `6=item`.
    fn grouped_layout() -> GroupLayout {
        GroupLayout::new(1, vec![2, 0, 1])
    }

    /// The tabular (List) shape that uses [`grouped_layout`].
    fn grouped(layout: &GroupLayout) -> Shape<'_> {
        Shape::new(ViewMode::List, layout.item_count(), 4, Some(layout))
    }

    /// Every element of the tree (those reachable in the `table()` shape). The source of the scan
    /// for tests that need exhaustiveness.
    fn all_elements() -> Vec<Element> {
        let mut v = vec![Element::Root, Element::Header];
        v.extend((0..4).map(Element::HeaderItem));
        v.extend((0..3).map(Element::Row));
        v.extend((0..3).map(Element::GroupHeader));
        for row in 0..3 {
            v.extend((0..4).map(|column| Element::Cell { row, column }));
        }
        v
    }

    /// A generation for tests (row order `rows`, column layout `columns`).
    fn generation(rows: u64, columns: u64) -> Generation {
        Generation::new(rows, columns)
    }

    #[test]
    fn runtime_ids_are_prefixed_so_the_host_id_is_appended() {
        // The root uses the host's (HWND) ID as is, so it has no ID of its own.
        assert_eq!(Element::Root.runtime_id(generation(0, 0)), None);
        for element in all_elements().into_iter().filter(|e| *e != Element::Root) {
            let id = element
                .runtime_id(generation(0, 0))
                .expect("everything but the root has an ID");
            // Dropping the leading value makes the ID collide with the same row of another window.
            assert_eq!(id[0], UiaAppendRuntimeId as i32, "{element:?}");
        }
    }

    #[test]
    fn runtime_ids_never_collide_across_element_kinds() {
        let ids: Vec<_> = all_elements()
            .into_iter()
            .filter(|e| *e != Element::Root)
            .map(|e| (e, e.runtime_id(generation(0, 0)).unwrap()))
            .collect();
        for (i, (a, id_a)) in ids.iter().enumerate() {
            for (b, id_b) in &ids[i + 1..] {
                assert_ne!(id_a, id_b, "the runtime IDs of {a:?} and {b:?} collide");
            }
        }
        // "The header item of column 0" and "row 0" are different elements even with the same
        // number = they are told apart by the kind tag.
        assert_ne!(
            Element::HeaderItem(0).runtime_id(generation(0, 0)),
            Element::Row(0).runtime_id(generation(0, 0))
        );
    }

    /// The ID changes when an axis on which the element's meaning changes is moved, and does not
    /// change on an unrelated axis.
    ///
    /// If it does not change, "different things get the same ID" and the client operates them by
    /// mistake; if it changes more than needed, hiding just one column makes every row be rebuilt.
    #[test]
    fn runtime_ids_track_exactly_the_axes_the_element_depends_on() {
        let table = [
            // (element, whether the ID changes when the row order changes, whether the ID changes
            // when the column layout changes)
            (Element::Header, false, true),
            (Element::HeaderItem(1), false, true),
            (Element::Row(5), true, false),
            // A heading also changes meaning when the group criterion is switched or collapse is
            // toggled (#1292).
            (Element::GroupHeader(1), true, false),
            (Element::Cell { row: 5, column: 2 }, true, true),
        ];
        for (element, rows_matter, columns_matter) in table {
            let base = element.runtime_id(generation(1, 1));
            assert_eq!(
                element.runtime_id(generation(2, 1)) != base,
                rows_matter,
                "{element:?}: following the row order differs from the expectation"
            );
            assert_eq!(
                element.runtime_id(generation(1, 2)) != base,
                columns_matter,
                "{element:?}: following the column layout differs from the expectation"
            );
            // `depends_on` and the construction of the ID look at the same axes (to prevent the
            // accident of fixing only one side).
            assert_eq!(element.depends_on().rows, rows_matter, "{element:?}");
            assert_eq!(element.depends_on().columns, columns_matter, "{element:?}");
        }
    }

    #[test]
    fn generations_match_only_on_the_axes_that_matter() {
        let created = generation(1, 1);
        let rows_moved = generation(2, 1);
        let columns_changed = generation(1, 2);
        // An element that looks only at rows is not invalidated by a change of the column layout
        // (and vice versa).
        let rows_only = Element::Row(0).depends_on();
        assert!(!created.matches(rows_moved, rows_only));
        assert!(created.matches(columns_changed, rows_only));
        let columns_only = Element::HeaderItem(0).depends_on();
        assert!(created.matches(rows_moved, columns_only));
        assert!(!created.matches(columns_changed, columns_only));
        // An element that looks at both is invalidated whichever moves.
        let both = Element::Cell { row: 0, column: 0 }.depends_on();
        assert!(!created.matches(rows_moved, both));
        assert!(!created.matches(columns_changed, both));
        assert!(created.matches(created, both));
        // The root is invalidated by neither (it is the window itself).
        let neither = Element::Root.depends_on();
        assert!(created.matches(rows_moved, neither));
        assert!(created.matches(columns_changed, neither));
    }

    #[test]
    fn only_the_table_mode_exposes_columns() {
        assert!(table().has_columns());
        assert!(!flat().has_columns());
        // The grid (thumbnails) has no columns. Even if a column count is passed, it is reduced to
        // 0.
        assert!(!Shape::new(ViewMode::Grid, 3, 4, None).has_columns());
        // The tree draws a single Name column, but does not expose it as cells (it would double
        // the row's name).
        assert_eq!(Shape::new(ViewMode::Tree, 3, 1, None).columns, 0);
    }

    #[test]
    fn the_root_walks_into_the_header_first_and_the_last_row_last() {
        let s = table();
        assert_eq!(
            navigate(&s, Element::Root, NavigateDirection_FirstChild),
            Some(Element::Header)
        );
        assert_eq!(
            navigate(&s, Element::Root, NavigateDirection_LastChild),
            Some(Element::Row(2))
        );
        // In a mode without columns, the first child is simply the first row.
        assert_eq!(
            navigate(&flat(), Element::Root, NavigateDirection_FirstChild),
            Some(Element::Row(0))
        );
        // The root's parent and siblings are not returned (UIA walks to the window via the host
        // provider).
        for dir in [
            NavigateDirection_Parent,
            NavigateDirection_NextSibling,
            NavigateDirection_PreviousSibling,
        ] {
            assert_eq!(navigate(&s, Element::Root, dir), None);
        }
    }

    #[test]
    fn an_empty_table_still_shows_its_header() {
        let empty = Shape::new(ViewMode::List, 0, 4, None);
        // Columns exist even with 0 items. Hiding the header would make it look as if "the columns
        // are gone".
        assert_eq!(
            navigate(&empty, Element::Root, NavigateDirection_FirstChild),
            Some(Element::Header)
        );
        assert_eq!(
            navigate(&empty, Element::Root, NavigateDirection_LastChild),
            Some(Element::Header)
        );
        // There is no data row lined up after the header.
        assert_eq!(
            navigate(&empty, Element::Header, NavigateDirection_NextSibling),
            None
        );
    }

    #[test]
    fn an_empty_list_without_columns_has_no_children() {
        let empty = Shape::new(ViewMode::Tree, 0, 1, None);
        assert_eq!(
            navigate(&empty, Element::Root, NavigateDirection_FirstChild),
            None
        );
        assert_eq!(
            navigate(&empty, Element::Root, NavigateDirection_LastChild),
            None
        );
    }

    #[test]
    fn the_header_sits_before_the_first_row_as_a_sibling() {
        let s = table();
        assert_eq!(
            navigate(&s, Element::Header, NavigateDirection_Parent),
            Some(Element::Root)
        );
        assert_eq!(
            navigate(&s, Element::Header, NavigateDirection_NextSibling),
            Some(Element::Row(0))
        );
        assert_eq!(
            navigate(&s, Element::Header, NavigateDirection_PreviousSibling),
            None
        );
        // If the reverse direction is not connected too, a client walking up from the first row
        // cannot find the header.
        assert_eq!(
            navigate(&s, Element::Row(0), NavigateDirection_PreviousSibling),
            Some(Element::Header)
        );
        // In a mode without columns, there is nothing before the first row.
        assert_eq!(
            navigate(&flat(), Element::Row(0), NavigateDirection_PreviousSibling),
            None
        );
    }

    #[test]
    fn header_items_are_siblings_bounded_by_the_column_count() {
        let s = table();
        assert_eq!(
            navigate(&s, Element::Header, NavigateDirection_FirstChild),
            Some(Element::HeaderItem(0))
        );
        assert_eq!(
            navigate(&s, Element::Header, NavigateDirection_LastChild),
            Some(Element::HeaderItem(3))
        );
        assert_eq!(
            navigate(&s, Element::HeaderItem(1), NavigateDirection_NextSibling),
            Some(Element::HeaderItem(2))
        );
        assert_eq!(
            navigate(
                &s,
                Element::HeaderItem(1),
                NavigateDirection_PreviousSibling
            ),
            Some(Element::HeaderItem(0))
        );
        assert_eq!(
            navigate(&s, Element::HeaderItem(3), NavigateDirection_NextSibling),
            None
        );
        assert_eq!(
            navigate(
                &s,
                Element::HeaderItem(0),
                NavigateDirection_PreviousSibling
            ),
            None
        );
        assert_eq!(
            navigate(&s, Element::HeaderItem(0), NavigateDirection_Parent),
            Some(Element::Header)
        );
        // A header item is a leaf.
        assert_eq!(
            navigate(&s, Element::HeaderItem(0), NavigateDirection_FirstChild),
            None
        );
    }

    #[test]
    fn a_stale_header_provider_yields_nothing_after_the_columns_are_gone() {
        // Even after a mode switch (List → Tree), a client may keep holding a stale provider. If a
        // header item were returned in a tree whose columns are gone, the client would grab an
        // element that does not exist.
        let s = flat();
        assert_eq!(
            navigate(&s, Element::Header, NavigateDirection_FirstChild),
            None
        );
        assert_eq!(
            navigate(&s, Element::Header, NavigateDirection_LastChild),
            None
        );
        assert_eq!(
            navigate(&s, Element::Row(0), NavigateDirection_FirstChild),
            None
        );
    }

    #[test]
    fn rows_are_siblings_bounded_by_the_row_count() {
        let s = table();
        assert_eq!(
            navigate(&s, Element::Row(0), NavigateDirection_NextSibling),
            Some(Element::Row(1))
        );
        assert_eq!(
            navigate(&s, Element::Row(1), NavigateDirection_PreviousSibling),
            Some(Element::Row(0))
        );
        assert_eq!(
            navigate(&s, Element::Row(2), NavigateDirection_NextSibling),
            None
        );
        assert_eq!(
            navigate(&s, Element::Row(1), NavigateDirection_Parent),
            Some(Element::Root)
        );
    }

    #[test]
    fn rows_expose_cells_only_where_the_mode_has_columns() {
        let s = table();
        assert_eq!(
            navigate(&s, Element::Row(1), NavigateDirection_FirstChild),
            Some(Element::Cell { row: 1, column: 0 })
        );
        assert_eq!(
            navigate(&s, Element::Row(1), NavigateDirection_LastChild),
            Some(Element::Cell { row: 1, column: 3 })
        );
        // In a mode without columns, the row is a leaf.
        assert_eq!(
            navigate(&flat(), Element::Row(1), NavigateDirection_FirstChild),
            None
        );
        assert_eq!(
            navigate(&flat(), Element::Row(1), NavigateDirection_LastChild),
            None
        );
    }

    #[test]
    fn cells_are_siblings_within_their_own_row() {
        let s = table();
        let cell = Element::Cell { row: 1, column: 1 };
        assert_eq!(
            navigate(&s, cell, NavigateDirection_NextSibling),
            Some(Element::Cell { row: 1, column: 2 })
        );
        assert_eq!(
            navigate(&s, cell, NavigateDirection_PreviousSibling),
            Some(Element::Cell { row: 1, column: 0 })
        );
        // It does not cross rows (crossing would make it look like "the start of the next row of
        // the table").
        assert_eq!(
            navigate(
                &s,
                Element::Cell { row: 1, column: 3 },
                NavigateDirection_NextSibling
            ),
            None
        );
        assert_eq!(
            navigate(
                &s,
                Element::Cell { row: 1, column: 0 },
                NavigateDirection_PreviousSibling
            ),
            None
        );
        assert_eq!(
            navigate(&s, cell, NavigateDirection_Parent),
            Some(Element::Row(1))
        );
        // A cell is a leaf.
        assert_eq!(navigate(&s, cell, NavigateDirection_FirstChild), None);
        assert_eq!(navigate(&s, cell, NavigateDirection_LastChild), None);
    }

    #[test]
    fn every_element_but_the_root_can_walk_back_to_its_parent() {
        // If any element does not return a parent, the client can no longer walk up in the middle
        // of the tree.
        let layout = grouped_layout();
        let s = grouped(&layout);
        for element in all_elements() {
            let parent = navigate(&s, element, NavigateDirection_Parent);
            if element == Element::Root {
                assert_eq!(parent, None, "the host side holds the root's parent");
            } else {
                assert!(parent.is_some(), "{element:?} has no parent");
            }
        }
    }

    // ---- Group headings (#1292) ----

    /// The row order of [`grouped_layout`]. The order that should come out when walking the
    /// root's children from the start.
    ///
    /// **The walk (`navigate`) and this expectation are drawn from the same table.** Fixing only
    /// one side would make a different order visible when walking the tree forward and backward.
    const GROUPED_ORDER: &[Element] = &[
        Element::Row(0),         // `..` (belongs to no group)
        Element::GroupHeader(0), // the group of 2 items
        Element::Row(1),
        Element::Row(2),
        Element::GroupHeader(1), // collapsed = no rows under it
        Element::GroupHeader(2), // right after the collapsed one the next heading comes
        Element::Row(3),
    ];

    /// Headings mix into the same sequence as the rows, and can be walked in the same order
    /// forward and backward.
    #[test]
    fn group_headers_are_interleaved_with_rows_as_siblings() {
        let layout = grouped_layout();
        let s = grouped(&layout);
        // The first child of the root is the column header, and the sequence of rows starts after
        // it.
        assert_eq!(
            navigate(&s, Element::Root, NavigateDirection_FirstChild),
            Some(Element::Header)
        );
        let mut forward = vec![
            navigate(&s, Element::Header, NavigateDirection_NextSibling)
                .expect("the first row follows the header"),
        ];
        while let Some(next) = navigate(&s, *forward.last().unwrap(), NavigateDirection_NextSibling)
        {
            forward.push(next);
        }
        assert_eq!(forward, GROUPED_ORDER);

        // The same order from the back. This also checks at the same time that `LastChild` matches
        // the end.
        let mut backward =
            vec![navigate(&s, Element::Root, NavigateDirection_LastChild).expect("a last child")];
        while let Some(prev) = navigate(
            &s,
            *backward.last().unwrap(),
            NavigateDirection_PreviousSibling,
        ) {
            backward.push(prev);
        }
        // Before the first row comes the column header (outside the sequence of rows). Cut off
        // there and compare.
        assert_eq!(backward.pop(), Some(Element::Header));
        backward.reverse();
        assert_eq!(backward, GROUPED_ORDER);
    }

    /// A heading does not contain the rows under it (see "A group heading is a sibling of the
    /// rows" at the top of the module).
    #[test]
    fn group_headers_have_no_children() {
        let layout = grouped_layout();
        let s = grouped(&layout);
        for dir in [NavigateDirection_FirstChild, NavigateDirection_LastChild] {
            assert_eq!(navigate(&s, Element::GroupHeader(0), dir), None);
        }
        assert_eq!(
            navigate(&s, Element::GroupHeader(0), NavigateDirection_Parent),
            Some(Element::Root)
        );
        // The children of a row stay cells (a heading does not cut in as the parent).
        assert_eq!(
            navigate(&s, Element::Row(1), NavigateDirection_Parent),
            Some(Element::Root)
        );
        assert_eq!(
            navigate(&s, Element::Row(1), NavigateDirection_FirstChild),
            Some(Element::Cell { row: 1, column: 0 })
        );
    }

    /// A view that is not grouped has no headings (a client that turned grouping off while
    /// holding a stale provider cannot walk the tree from a heading).
    #[test]
    fn group_headers_vanish_when_grouping_is_off() {
        let s = table();
        for dir in [
            NavigateDirection_NextSibling,
            NavigateDirection_PreviousSibling,
            NavigateDirection_FirstChild,
            NavigateDirection_LastChild,
        ] {
            assert_eq!(navigate(&s, Element::GroupHeader(0), dir), None, "{dir:?}");
        }
        // The row sequence is also as before (no heading in between).
        assert_eq!(
            navigate(&s, Element::Row(0), NavigateDirection_NextSibling),
            Some(Element::Row(1))
        );
    }

    #[test]
    fn control_types_pair_container_and_item_per_mode() {
        assert_eq!(
            control_type(ViewMode::Tree, Element::Root),
            UIA_TreeControlTypeId
        );
        assert_eq!(
            control_type(ViewMode::Tree, Element::Row(0)),
            UIA_TreeItemControlTypeId
        );
        for mode in [ViewMode::List, ViewMode::Grid] {
            assert_eq!(control_type(mode, Element::Root), UIA_ListControlTypeId);
            assert_eq!(
                control_type(mode, Element::Row(0)),
                UIA_ListItemControlTypeId
            );
        }
        assert_eq!(
            control_type(ViewMode::List, Element::Header),
            UIA_HeaderControlTypeId
        );
        assert_eq!(
            control_type(ViewMode::List, Element::HeaderItem(0)),
            UIA_HeaderItemControlTypeId
        );
        assert_eq!(
            control_type(ViewMode::List, Element::Cell { row: 0, column: 0 }),
            UIA_TextControlTypeId
        );
        // A group heading (#1292) is Group regardless of the display mode.
        assert_eq!(
            control_type(ViewMode::List, Element::GroupHeader(0)),
            UIA_GroupControlTypeId
        );
    }

    #[test]
    fn only_the_column_headers_are_kept_out_of_the_content_view() {
        // Column names are the structure of the table. Mixed into the content, they would be read
        // aloud as items every time you read on through the list.
        assert!(!is_content_element(Element::Header));
        assert!(!is_content_element(Element::HeaderItem(0)));
        for element in [
            Element::Root,
            Element::Row(0),
            // A heading is itself content visible on screen (#1292).
            Element::GroupHeader(0),
            Element::Cell { row: 0, column: 0 },
        ] {
            assert!(is_content_element(element), "{element:?}");
        }
    }

    #[test]
    fn only_the_view_its_rows_and_group_headers_take_keyboard_focus() {
        assert!(is_keyboard_focusable(Element::Root));
        assert!(is_keyboard_focusable(Element::Row(3)));
        // A heading can be reached with ← (#1292).
        assert!(is_keyboard_focusable(Element::GroupHeader(0)));
        // Column headers and cells cannot be reached by keyboard. Setting it would lead assistive
        // technology into a dead end.
        for element in [
            Element::Header,
            Element::HeaderItem(0),
            Element::Cell { row: 0, column: 0 },
        ] {
            assert!(!is_keyboard_focusable(element), "{element:?}");
        }
    }

    #[test]
    fn the_detail_text_moves_into_cells_where_cells_exist() {
        // In List the cells hold the same values, so they are not put on the row (it would be read
        // twice).
        assert!(!wants_full_description(ViewMode::List));
        // Tree / Grid have no cells, so the same content as MSAA's accDescription is put on the
        // row.
        assert!(wants_full_description(ViewMode::Tree));
        assert!(wants_full_description(ViewMode::Grid));
    }

    #[test]
    fn leaves_are_distinguished_from_collapsed_nodes() {
        assert_eq!(
            expand_collapse_state(true, true),
            ExpandCollapseState_Expanded
        );
        assert_eq!(
            expand_collapse_state(true, false),
            ExpandCollapseState_Collapsed
        );
        // Calling a node that cannot expand Collapsed would be misread as "opening it reveals
        // contents".
        assert_eq!(
            expand_collapse_state(false, false),
            ExpandCollapseState_LeafNode
        );
        assert_eq!(
            expand_collapse_state(false, true),
            ExpandCollapseState_LeafNode
        );
    }

    #[test]
    fn scroll_percent_spans_the_scrollable_range() {
        assert_eq!(scroll_percent(0, 200), 0.0);
        assert_eq!(scroll_percent(100, 200), 50.0);
        assert_eq!(scroll_percent(200, 200), 100.0);
        // Fitting entirely (unable to scroll) is not 0% but the reserved value for "do not
        // scroll".
        assert_eq!(scroll_percent(0, 0), UIA_ScrollPatternNoScroll);
    }

    #[test]
    fn view_size_percent_caps_at_the_whole_content() {
        assert_eq!(view_size_percent(100, 400), 25.0);
        // The viewport is larger than the content = everything is visible.
        assert_eq!(view_size_percent(500, 400), 100.0);
        assert_eq!(view_size_percent(100, 0), 100.0);
    }

    #[test]
    fn set_scroll_percent_rejects_out_of_range_and_passes_through_no_scroll() {
        assert_eq!(offset_for_percent(0.0, 200), Some(0));
        assert_eq!(offset_for_percent(50.0, 200), Some(100));
        assert_eq!(offset_for_percent(100.0, 200), Some(200));
        // "Leave this axis unchanged." Rounding it to 0 would jump to the top.
        assert_eq!(offset_for_percent(UIA_ScrollPatternNoScroll, 200), None);
        // Out of range is not silently rounded (because the client would interpret the request as
        // accepted).
        assert_eq!(offset_for_percent(101.0, 200), None);
        assert_eq!(offset_for_percent(-0.5, 200), None);
    }

    #[test]
    fn scroll_steps_map_to_a_row_or_a_page() {
        assert_eq!(scroll_delta(ScrollAmount_SmallIncrement, 20, 300), Some(20));
        assert_eq!(
            scroll_delta(ScrollAmount_SmallDecrement, 20, 300),
            Some(-20)
        );
        assert_eq!(
            scroll_delta(ScrollAmount_LargeIncrement, 20, 300),
            Some(300)
        );
        assert_eq!(
            scroll_delta(ScrollAmount_LargeDecrement, 20, 300),
            Some(-300)
        );
        assert_eq!(scroll_delta(ScrollAmount_NoAmount, 20, 300), Some(0));
        assert_eq!(scroll_delta(ScrollAmount(99), 20, 300), None);
    }
}
