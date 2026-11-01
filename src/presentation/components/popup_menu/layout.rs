//! The **pure logic** of dimensions, placement and keyboard stepping of the custom popup menu
//! (#853).
//!
//! No HWND or DC appears here. Only the text width needs a DC, so the measured value is received
//! as [`ItemMetrics::text_width`] and every later calculation is closed inside this layer. This
//! is the part that takes back by itself what `TrackPopupMenu` did inside the OS — "flip at the
//! screen edge", "scroll a menu taller than the screen", "step ↑↓ across separators and disabled
//! items" — so it is cut off from the drawing, which can be checked only on a real machine, and
//! made a target of unit tests.

use windows::Win32::Foundation::RECT;

/// Converts a logical pixel value based on 96 DPI to `dpi`.
fn scale(dpi: u32, value: i32) -> i32 {
    value * dpi as i32 / 96
}

/// The dimension tokens of the popup (all in device px; [`Metrics::for_dpi`] is the only way to
/// build them).
///
/// The logical values match the measurements of the Windows 11 context menu. The key points are
/// the outline with 8px rounded corners and the breakdown of 32px per item, a 16px icon column and
/// text starting at 40px.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Metrics {
    /// The left/right margin from the window edge to the item rectangle. The rounded hover
    /// backplate fits in here.
    pub pad_x: i32,
    /// The top/bottom margin from the window edge to the first/last item.
    pub pad_y: i32,
    /// The height of one normal item.
    pub item_height: i32,
    /// The height of one separator (the line itself is 1px in the center).
    pub separator_height: i32,
    /// The side length of the icon (glyph).
    pub icon_size: i32,
    /// The distance from the left edge of the item rectangle to the left edge of the icon.
    pub icon_left: i32,
    /// The distance from the left edge of the item rectangle to the left edge of the text.
    pub text_left: i32,
    /// The distance from the right edge of the text to the right edge of the item rectangle (or
    /// the left edge of the submenu arrow, if there is one).
    pub text_right_pad: i32,
    /// The width the submenu arrow takes. Treated as 0 for items without one.
    pub submenu_arrow: i32,
    /// The minimum gap between the text and the shortcut notation (from `\t` on,
    /// [`split_shortcut`]).
    pub shortcut_gap: i32,
    /// The minimum width of the window. Keeps it from becoming too narrow even if the items are
    /// short.
    pub min_width: i32,
    /// The maximum width allowed for the text. Text beyond it is cut with an ellipsis.
    pub max_text_width: i32,
    /// The corner radius of the window outline (not the value passed to the DWM but the radius on
    /// the side we paint ourselves).
    pub corner_radius: i32,
    /// The corner radius of the hover/selection backplate.
    pub item_radius: i32,
    /// The height of the arrow bands that appear at the top and bottom when scrolling.
    pub scroll_arrow_height: i32,
}

impl Metrics {
    /// Logical values based on 96 DPI.
    const PAD_X: i32 = 4;
    const PAD_Y: i32 = 4;
    const ITEM_HEIGHT: i32 = 32;
    const SEPARATOR_HEIGHT: i32 = 9;
    const ICON_SIZE: i32 = 16;
    const ICON_LEFT: i32 = 12;
    const TEXT_LEFT: i32 = 40;
    const TEXT_RIGHT_PAD: i32 = 16;
    const SUBMENU_ARROW: i32 = 16;
    const SHORTCUT_GAP: i32 = 32;
    const MIN_WIDTH: i32 = 120;
    const MAX_TEXT_WIDTH: i32 = 400;
    const CORNER_RADIUS: i32 = 8;
    const ITEM_RADIUS: i32 = 4;
    const SCROLL_ARROW_HEIGHT: i32 = 16;

    pub(crate) fn for_dpi(dpi: u32) -> Self {
        Self {
            pad_x: scale(dpi, Self::PAD_X),
            pad_y: scale(dpi, Self::PAD_Y),
            item_height: scale(dpi, Self::ITEM_HEIGHT),
            separator_height: scale(dpi, Self::SEPARATOR_HEIGHT),
            icon_size: scale(dpi, Self::ICON_SIZE),
            icon_left: scale(dpi, Self::ICON_LEFT),
            text_left: scale(dpi, Self::TEXT_LEFT),
            text_right_pad: scale(dpi, Self::TEXT_RIGHT_PAD),
            submenu_arrow: scale(dpi, Self::SUBMENU_ARROW),
            shortcut_gap: scale(dpi, Self::SHORTCUT_GAP),
            min_width: scale(dpi, Self::MIN_WIDTH),
            max_text_width: scale(dpi, Self::MAX_TEXT_WIDTH),
            corner_radius: scale(dpi, Self::CORNER_RADIUS),
            item_radius: scale(dpi, Self::ITEM_RADIUS),
            scroll_arrow_height: scale(dpi, Self::SCROLL_ARROW_HEIGHT),
        }
    }
}

/// The information of one item needed for the layout calculation. The text itself is not needed
/// (only the width).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct ItemMetrics {
    /// Whether this is a separator. If true, the height differs and it cannot be selected.
    pub separator: bool,
    /// Whether it has a submenu. If true, the width of the arrow is reserved at the right edge.
    pub has_submenu: bool,
    /// The measured text width (device px). For an item with a shortcut notation, the part before
    /// `\t`.
    pub text_width: i32,
    /// The measured width of the shortcut notation (from `\t` on). 0 for items without one.
    pub shortcut_width: i32,
}

/// Splits the text of an item into the display name and the shortcut notation (from `\t` on).
///
/// In the same format as Win32 menus, the key notation of `"新しいフォルダー\tK"` is drawn aligned
/// to the right edge (the "…" of the command bar, #2372). If there is no `\t`, or nothing after
/// `\t`, the notation is `None`. If it were drawn as one piece without splitting, `DrawText`
/// would draw the tab collapsed and it would look stuck to the name like `新しいフォルダーK`.
pub(crate) fn split_shortcut(label: &str) -> (&str, Option<&str>) {
    match label.split_once('\t') {
        Some((name, keys)) if !keys.is_empty() => (name, Some(keys)),
        Some((name, _)) => (name, None),
        None => (label, None),
    }
}

/// The computed layout. Coordinates are in **content space** (before adding the scroll offset).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PopupLayout {
    /// The window width.
    pub width: i32,
    /// The window height. When scrolling, it sticks to the upper limit.
    pub height: i32,
    /// The height needed to fit all items (including the top/bottom padding).
    pub content_height: i32,
    /// The top edge of each item in content space.
    pub tops: Vec<i32>,
    /// The height of each item.
    pub heights: Vec<i32>,
    /// Whether it does not fit on the screen and needs scrolling.
    pub scrollable: bool,
    /// The upper limit of the scroll offset (0..=max_scroll).
    pub max_scroll: i32,
}

impl PopupLayout {
    /// The height of the band where the items are actually drawn (the client area minus the scroll
    /// arrows).
    pub fn viewport_height(&self, m: Metrics) -> i32 {
        if self.scrollable {
            (self.height - m.scroll_arrow_height * 2).max(0)
        } else {
            self.height
        }
    }

    /// The top edge of the band in client coordinates (when scrolling, it moves down by the upper
    /// arrow).
    pub fn viewport_top(&self, m: Metrics) -> i32 {
        if self.scrollable {
            m.scroll_arrow_height
        } else {
            0
        }
    }
}

/// Decides the layout from the sequence of items and the text widths.
///
/// `max_height` is the upper limit of the window height. Beyond it, the menu is treated as
/// scrolling. For the root it is [`root_max_height`] (the height of the work area if there is no
/// exclusion rectangle), and for a submenu it is the height of the work area.
pub(crate) fn compute_layout(items: &[ItemMetrics], m: Metrics, max_height: i32) -> PopupLayout {
    let mut width = m.min_width;
    for item in items {
        if item.separator {
            continue;
        }
        let arrow = if item.has_submenu { m.submenu_arrow } else { 0 };
        let need = m.pad_x * 2
            + m.text_left
            + item.text_width.min(m.max_text_width)
            + if item.shortcut_width > 0 {
                m.shortcut_gap + item.shortcut_width
            } else {
                0
            }
            + m.text_right_pad
            + arrow;
        width = width.max(need);
    }

    let mut tops = Vec::with_capacity(items.len());
    let mut heights = Vec::with_capacity(items.len());
    let mut y = m.pad_y;
    for item in items {
        let h = if item.separator {
            m.separator_height
        } else {
            m.item_height
        };
        tops.push(y);
        heights.push(h);
        y += h;
    }
    let content_height = y + m.pad_y;

    // Leave at least two arrows plus one item row as the upper limit (so that the height does not
    // go negative in an extremely short work area).
    let floor = m.scroll_arrow_height * 2 + m.item_height;
    let limit = max_height.max(floor);
    if content_height <= limit {
        return PopupLayout {
            width,
            height: content_height,
            content_height,
            tops,
            heights,
            scrollable: false,
            max_scroll: 0,
        };
    }
    let viewport = (limit - m.scroll_arrow_height * 2).max(0);
    PopupLayout {
        width,
        height: limit,
        content_height,
        tops,
        heights,
        scrollable: true,
        max_scroll: (content_height - viewport).max(0),
    }
}

/// The result of a hit test in client coordinates.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Hit {
    /// The band of the up scroll arrow.
    ScrollUp,
    /// The band of the down scroll arrow.
    ScrollDown,
    /// The item at display order `index` (separators and disabled items included; the caller
    /// checks availability).
    Item(usize),
    /// None of them (the padding part).
    None,
}

/// What the client coordinate `y` points at. `scroll` is the current scroll offset.
pub(crate) fn hit_test(layout: &PopupLayout, m: Metrics, y: i32, scroll: i32) -> Hit {
    if layout.scrollable {
        if y < m.scroll_arrow_height {
            return Hit::ScrollUp;
        }
        if y >= layout.height - m.scroll_arrow_height {
            return Hit::ScrollDown;
        }
    }
    let content_y = y - layout.viewport_top(m) + scroll;
    for (i, (&top, &h)) in layout.tops.iter().zip(&layout.heights).enumerate() {
        if content_y >= top && content_y < top + h {
            return Hit::Item(i);
        }
    }
    Hit::None
}

/// Returns, among the selectable items, the one after (`forward`) / before `current`. At the end
/// it wraps around to the opposite side.
///
/// `selectable` means "not a separator and enabled". If there is no selectable item at all, it is
/// `None`.
pub(crate) fn step_selection(
    selectable: &[bool],
    current: Option<usize>,
    forward: bool,
) -> Option<usize> {
    let n = selectable.len();
    if n == 0 || !selectable.iter().any(|&s| s) {
        return None;
    }
    // From the unselected state, start searching from the head when going forward and from the
    // tail when going backward.
    let start = match current {
        Some(i) => i,
        None => {
            if forward {
                n - 1
            } else {
                0
            }
        }
    };
    for step in 1..=n {
        let i = if forward {
            (start + step) % n
        } else {
            (start + n - step % n) % n
        };
        if selectable[i] {
            return Some(i);
        }
    }
    None
}

/// The first / last selectable item (Home / End).
pub(crate) fn edge_selection(selectable: &[bool], first: bool) -> Option<usize> {
    if first {
        selectable.iter().position(|&s| s)
    } else {
        selectable.iter().rposition(|&s| s)
    }
}

/// The accelerator character of an item.
///
/// The one character right after the `&` in the text (`O` for `開く(&O)`). `&&` is a literal `&`,
/// so it is skipped. For text without `&`, the first character is used (`None` if the text is
/// empty, as for a separator).
pub(crate) fn mnemonic(label: &str) -> Option<char> {
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            continue;
        }
        match chars.peek() {
            // `&&` is a single `&` as displayed. It is not an accelerator, so skip it.
            Some('&') => {
                chars.next();
            }
            Some(&next) => return Some(next),
            None => break,
        }
    }
    label.chars().next()
}

/// Searches cyclically, starting after `after`, for the item whose accelerator matches `ch`.
///
/// Case differences are normalized (`to_lowercase`). When several items match the same
/// character, each press moves on to the next candidate.
pub(crate) fn find_by_mnemonic(
    labels: &[String],
    selectable: &[bool],
    ch: char,
    after: Option<usize>,
) -> Option<usize> {
    let n = labels.len();
    if n == 0 {
        return None;
    }
    let want: Vec<char> = ch.to_lowercase().collect();
    let start = after.map_or(0, |i| i + 1);
    for step in 0..n {
        let i = (start + step) % n;
        if !selectable.get(i).copied().unwrap_or(false) {
            continue;
        }
        let key: Vec<char> = mnemonic(&labels[i])
            .into_iter()
            .flat_map(|c| c.to_lowercase())
            .collect();
        if key == want {
            return Some(i);
        }
    }
    None
}

/// Decides the top-left position (screen coordinates) of the root popup.
///
/// It is placed at the lower right of the cursor position, and when it crosses the work area on
/// the right / bottom, it is **flipped** to the opposite side (the same as Explorer; merely
/// pushing it inward would hide the cursor under the menu). If it still does not fit after
/// flipping, it is clamped to the inside of the work area.
///
/// `exclude` is a **rectangle that must not be covered** (equivalent to `TPMPARAMS.rcExclude` of
/// `TrackPopupMenuEx`, #2558). When the anchor is at the bottom edge of the pressed control, as
/// with a dropdown, the reference for flipping upward is the top edge of that control, not the
/// anchor. With the anchor as the reference, the bottom edge of the popup would line up with the
/// bottom edge of the control and overlap it, and in the drive bar, which opens on press, **the
/// release of the opening press would land on an item** and the item would be executed by merely
/// pressing. Keep the height within the larger side above/below with [`root_max_height`] (if it
/// does not fit, the clamp makes them overlap after all).
pub(crate) fn place_root(
    anchor: (i32, i32),
    size: (i32, i32),
    work: RECT,
    exclude: Option<RECT>,
) -> (i32, i32) {
    let (w, h) = size;
    let mut x = anchor.0;
    let mut y = anchor.1;
    if x + w > work.right {
        x = anchor.0 - w;
    }
    if y + h > work.bottom {
        y = exclude.map_or(anchor.1, |r| r.top) - h;
    }
    (
        x.clamp(work.left, (work.right - w).max(work.left)),
        y.clamp(work.top, (work.bottom - h).max(work.top)),
    )
}

/// The upper limit (device px) of the height allowed for the root popup. A menu taller than this
/// is made to scroll.
///
/// Without an exclusion rectangle, the height of the work area. With one, the height of the
/// larger side of the margins below and above it — [`place_root`] puts the popup above only when
/// it does not fit below, so if the upper limit fits in the larger side, it does not overlap the
/// exclusion rectangle wherever it appears (#2558). When the exclusion rectangle covers almost
/// the whole work area and there is no margin on either side, the overlap cannot be avoided, so
/// it falls back to the height of the work area. When even the larger side is below the lower
/// bound of [`compute_layout`] (two arrow bands + one item row), the lower bound wins, so an
/// overlap is possible there too (with the height of a single island, the larger side never falls
/// below half of the work area, so it does not happen in the drive bar).
pub(crate) fn root_max_height(work: RECT, exclude: Option<RECT>) -> i32 {
    let full = work.bottom - work.top;
    let Some(r) = exclude else {
        return full;
    };
    let side = (work.bottom - r.bottom).max(r.top - work.top);
    if side > 0 { side.min(full) } else { full }
}

/// Decides the top-left position (screen coordinates) of a submenu.
///
/// It appears to the right of the parent item, and when it does not fit on the right, it flips to
/// the left side of the parent. Vertically, it is raised by `pad_y` so that the first item lines
/// up with the top edge of the parent item, and pushed up only by the amount it overflows at the
/// bottom edge.
pub(crate) fn place_submenu(
    parent_window: RECT,
    item_top: i32,
    size: (i32, i32),
    pad_y: i32,
    work: RECT,
) -> (i32, i32) {
    let (w, h) = size;
    let mut x = parent_window.right;
    if x + w > work.right {
        x = parent_window.left - w;
    }
    let mut y = item_top - pad_y;
    if y + h > work.bottom {
        y = work.bottom - h;
    }
    (
        x.clamp(work.left, (work.right - w).max(work.left)),
        y.clamp(work.top, (work.bottom - h).max(work.top)),
    )
}

/// The scroll offset needed when `index` is chosen with the keyboard (the value after correcting
/// from the current value `scroll`).
///
/// At both ends it scrolls extra by the top/bottom padding and snaps to the end. If it stopped
/// exactly at the edge of the item, the 4px margin would stay hidden even though the first/last
/// item is selected, and it would look as if "there is more beyond".
pub(crate) fn scroll_to_reveal(layout: &PopupLayout, m: Metrics, index: usize, scroll: i32) -> i32 {
    if !layout.scrollable {
        return 0;
    }
    let (Some(&top), Some(&h)) = (layout.tops.get(index), layout.heights.get(index)) else {
        return scroll;
    };
    let viewport = layout.viewport_height(m);
    let mut next = scroll;
    if top < next {
        next = if top <= m.pad_y { 0 } else { top };
    }
    if top + h > next + viewport {
        next = top + h - viewport;
        if next >= layout.max_scroll - m.pad_y {
            next = layout.max_scroll;
        }
    }
    next.clamp(0, layout.max_scroll)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DPI: u32 = 96;

    fn item(text_width: i32) -> ItemMetrics {
        ItemMetrics {
            separator: false,
            has_submenu: false,
            text_width,
            shortcut_width: 0,
        }
    }

    /// The shortcut notation is split at `\t`, and an empty notation is treated as absent
    /// (#2372).
    #[test]
    fn split_shortcut_separates_keys_after_tab() {
        assert_eq!(
            split_shortcut("新しいフォルダー\tK"),
            ("新しいフォルダー", Some("K"))
        );
        assert_eq!(
            split_shortcut("削除\tD / Delete"),
            ("削除", Some("D / Delete"))
        );
        assert_eq!(split_shortcut("すべて選択"), ("すべて選択", None));
        assert_eq!(split_shortcut("名前\t"), ("名前", None));
    }

    /// The width grows by the width of the shortcut notation plus the gap. If forgotten, the
    /// notation overlaps the text (#2372).
    #[test]
    fn shortcut_reserves_room_after_the_label() {
        let m = Metrics::for_dpi(DPI);
        let plain = compute_layout(&[item(300)], m, 1000);
        let with_keys = compute_layout(
            &[ItemMetrics {
                shortcut_width: 50,
                ..item(300)
            }],
            m,
            1000,
        );
        assert_eq!(with_keys.width - plain.width, m.shortcut_gap + 50);
    }

    fn separator() -> ItemMetrics {
        ItemMetrics {
            separator: true,
            ..Default::default()
        }
    }

    fn work(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT {
            left,
            top,
            right,
            bottom,
        }
    }

    #[test]
    fn width_follows_the_widest_item_and_never_goes_below_the_minimum() {
        let m = Metrics::for_dpi(DPI);
        // With only short items, the minimum width.
        let narrow = compute_layout(&[item(10), item(20)], m, 1000);
        assert_eq!(narrow.width, m.min_width);

        // When the widest item exceeds the minimum width, match it.
        let wide = compute_layout(&[item(10), item(300)], m, 1000);
        assert_eq!(
            wide.width,
            m.pad_x * 2 + m.text_left + 300 + m.text_right_pad
        );

        // A separator does not affect the width (it has no text, so counting it would give a
        // calculation below the minimum width).
        let with_sep = compute_layout(&[separator(), item(300)], m, 1000);
        assert_eq!(with_sep.width, wide.width);
    }

    #[test]
    fn submenu_items_reserve_room_for_the_arrow() {
        let m = Metrics::for_dpi(DPI);
        let plain = compute_layout(&[item(300)], m, 1000);
        let sub = compute_layout(
            &[ItemMetrics {
                has_submenu: true,
                ..item(300)
            }],
            m,
            1000,
        );
        // Wider by the arrow. If this is forgotten, the arrow overlaps the text.
        assert_eq!(sub.width - plain.width, m.submenu_arrow);
    }

    #[test]
    fn text_wider_than_the_cap_stops_growing_the_window() {
        let m = Metrics::for_dpi(DPI);
        let capped = compute_layout(&[item(m.max_text_width * 3)], m, 1000);
        assert_eq!(
            capped.width,
            m.pad_x * 2 + m.text_left + m.max_text_width + m.text_right_pad
        );
    }

    #[test]
    fn heights_stack_in_order_with_separators_taking_less() {
        let m = Metrics::for_dpi(DPI);
        let l = compute_layout(&[item(10), separator(), item(10)], m, 1000);
        assert_eq!(
            l.tops,
            vec![
                m.pad_y,
                m.pad_y + m.item_height,
                m.pad_y + m.item_height + m.separator_height
            ]
        );
        assert_eq!(
            l.heights,
            vec![m.item_height, m.separator_height, m.item_height]
        );
        assert_eq!(
            l.content_height,
            m.pad_y * 2 + m.item_height * 2 + m.separator_height
        );
        assert!(!l.scrollable);
        assert_eq!(l.height, l.content_height);
    }

    #[test]
    fn a_menu_taller_than_the_work_area_becomes_scrollable() {
        let m = Metrics::for_dpi(DPI);
        let items: Vec<ItemMetrics> = (0..40).map(|_| item(10)).collect();
        let max_height = 300;
        let l = compute_layout(&items, m, max_height);

        assert!(
            l.scrollable,
            "40 rows = {}px do not fit in 300px",
            l.content_height
        );
        assert_eq!(l.height, max_height);
        // The visible band is narrower by two arrows. If they were subtracted on the
        // content_height side, the bottom row could not be reached.
        assert_eq!(l.viewport_height(m), max_height - m.scroll_arrow_height * 2);
        assert_eq!(l.max_scroll, l.content_height - l.viewport_height(m));
    }

    #[test]
    fn hit_test_maps_client_y_to_items_and_scroll_arrows() {
        let m = Metrics::for_dpi(DPI);
        let l = compute_layout(&[item(10), separator(), item(10)], m, 1000);

        // The top/bottom padding is not any item.
        assert_eq!(hit_test(&l, m, 0, 0), Hit::None);
        assert_eq!(hit_test(&l, m, m.pad_y, 0), Hit::Item(0));
        assert_eq!(hit_test(&l, m, m.pad_y + m.item_height, 0), Hit::Item(1));
        assert_eq!(hit_test(&l, m, l.content_height - 1, 0), Hit::None);

        // In the scrolling version, the arrow bands occupy the top and bottom, and the items shift
        // by the scroll offset.
        let many: Vec<ItemMetrics> = (0..40).map(|_| item(10)).collect();
        let s = compute_layout(&many, m, 300);
        assert_eq!(hit_test(&s, m, 0, 0), Hit::ScrollUp);
        assert_eq!(hit_test(&s, m, s.height - 1, 0), Hit::ScrollDown);
        // Right below the arrow band is still the top padding. The first item comes one step
        // after it.
        assert_eq!(hit_test(&s, m, m.scroll_arrow_height, 0), Hit::None);
        assert_eq!(
            hit_test(&s, m, m.scroll_arrow_height + m.pad_y, 0),
            Hit::Item(0)
        );
        // After scrolling by one row, the same position becomes the next item.
        assert_eq!(
            hit_test(&s, m, m.scroll_arrow_height + m.pad_y, m.item_height),
            Hit::Item(1)
        );
    }

    #[test]
    fn arrow_keys_skip_separators_and_disabled_items_and_wrap() {
        // [enabled, separator, disabled, enabled]
        let selectable = [true, false, false, true];
        assert_eq!(step_selection(&selectable, Some(0), true), Some(3));
        assert_eq!(
            step_selection(&selectable, Some(3), true),
            Some(0),
            "wraps from the tail to the head"
        );
        assert_eq!(step_selection(&selectable, Some(3), false), Some(0));
        assert_eq!(
            step_selection(&selectable, Some(0), false),
            Some(3),
            "wraps from the head to the tail"
        );
        // From the unselected state, ↓ goes to the head and ↑ to the tail.
        assert_eq!(step_selection(&selectable, None, true), Some(0));
        assert_eq!(step_selection(&selectable, None, false), Some(3));
    }

    #[test]
    fn arrow_keys_do_nothing_when_no_item_can_be_selected() {
        // A menu with no selectable item at all, such as one with only "Paste (disabled)".
        // If the wrap-around were not stopped here, it would loop forever.
        let selectable = [false, false];
        assert_eq!(step_selection(&selectable, None, true), None);
        assert_eq!(step_selection(&selectable, Some(0), false), None);
        assert_eq!(edge_selection(&selectable, true), None);
    }

    #[test]
    fn home_and_end_land_on_the_first_and_last_selectable_item() {
        let selectable = [false, true, false, true, false];
        assert_eq!(edge_selection(&selectable, true), Some(1));
        assert_eq!(edge_selection(&selectable, false), Some(3));
    }

    #[test]
    fn the_mnemonic_is_the_letter_after_the_ampersand() {
        // The text has the form `開く(&O)` as in the i18n catalog. If the first character were
        // taken without reading the `&`, in the Japanese UI the accelerators would all become
        // `開`, `コ`, … and be useless.
        assert_eq!(mnemonic("開く(&O)"), Some('O'));
        assert_eq!(mnemonic("&New"), Some('N'));
        // `&&` is a single `&` as displayed. It is not an accelerator, so look at the next `&`.
        assert_eq!(mnemonic("A && B (&C)"), Some('C'));
        // Text without `&` uses the first character (a plain label such as a user-defined command
        // name).
        assert_eq!(mnemonic("フルパス"), Some('フ'));
        assert_eq!(mnemonic(""), None);
        // A bare `&` at the end points at no character, so it falls back to the first character.
        assert_eq!(mnemonic("末尾&"), Some('末'));
    }

    #[test]
    fn typing_a_letter_cycles_through_the_items_with_that_mnemonic() {
        let labels: Vec<String> = ["開く(&O)", "コピー(&C)", "切り取り(&T)", "コピー先(&C)"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let selectable = [true, true, true, true];
        assert_eq!(find_by_mnemonic(&labels, &selectable, 'c', None), Some(1));
        // Pressing the same character again moves on to the next candidate.
        assert_eq!(
            find_by_mnemonic(&labels, &selectable, 'c', Some(1)),
            Some(3)
        );
        // After reaching the tail, it wraps around to the head.
        assert_eq!(
            find_by_mnemonic(&labels, &selectable, 'c', Some(3)),
            Some(1)
        );
        // Case is normalized.
        assert_eq!(find_by_mnemonic(&labels, &selectable, 'C', None), Some(1));
        // A character that matches nothing.
        assert_eq!(find_by_mnemonic(&labels, &selectable, 'z', None), None);
    }

    #[test]
    fn typing_skips_disabled_items() {
        let labels: Vec<String> = ["コピー(&C)", "コピー先(&C)"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        // If the first is disabled, jump to the next candidate (placing the focus on a disabled
        // item would make Enter unresponsive).
        assert_eq!(
            find_by_mnemonic(&labels, &[false, true], 'c', None),
            Some(1)
        );
    }

    #[test]
    fn the_popup_flips_instead_of_sliding_when_it_would_leave_the_work_area() {
        let w = work(0, 0, 1000, 800);
        // With room to spare, at the lower right of the cursor.
        assert_eq!(place_root((100, 100), (200, 300), w, None), (100, 100));
        // If it overflows on the right, flip to the left of the cursor (merely shifting would
        // cover the cursor).
        assert_eq!(place_root((950, 100), (200, 300), w, None), (750, 100));
        // If it overflows at the bottom, flip above the cursor.
        assert_eq!(place_root((100, 700), (200, 300), w, None), (100, 400));
        // If it does not fit even after flipping, clamp to the inside of the work area.
        assert_eq!(place_root((100, 100), (200, 900), w, None), (100, 0));
    }

    #[test]
    fn the_popup_respects_a_work_area_that_does_not_start_at_the_origin() {
        // The clamp works in a layout where the secondary monitor is on the left or above
        // (negative coordinates).
        let w = work(-1920, -100, 0, 980);
        assert_eq!(place_root((-100, 900), (200, 300), w, None), (-300, 600));
        assert_eq!(place_root((-1900, -90), (200, 300), w, None), (-1900, -90));
    }

    /// An island (the drive bar) near the bottom edge of the work area, and the anchor at its
    /// lower left.
    const ISLAND: RECT = RECT {
        left: 100,
        top: 650,
        right: 300,
        bottom: 700,
    };

    #[test]
    fn flipping_up_clears_the_exclude_rect() {
        let w = work(0, 0, 1000, 800);
        // It does not fit below, so it goes above. The reference is the top edge of the island, not
        // the anchor (the bottom edge of the island) (#2558). With 400, based on the anchor, the
        // bottom edge 700 would line up with the bottom edge of the island and cover the whole
        // island.
        assert_eq!(
            place_root((100, 700), (200, 300), w, Some(ISLAND)),
            (100, 350)
        );
    }

    #[test]
    fn fitting_below_ignores_the_exclude_rect() {
        let w = work(0, 0, 1000, 800);
        // If it fits below, it stays right below even with an exclusion rectangle.
        assert_eq!(
            place_root((100, 700), (200, 100), w, Some(ISLAND)),
            (100, 700)
        );
    }

    #[test]
    fn root_max_height_takes_the_larger_side_of_the_exclude_rect() {
        let w = work(0, 0, 1000, 800);
        assert_eq!(root_max_height(w, None), 800);
        // With 100 below and 650 above, the upper 650.
        assert_eq!(root_max_height(w, Some(ISLAND)), 650);
        // For an island near the top edge, the lower side.
        let near_top = work(100, 20, 300, 70);
        assert_eq!(root_max_height(w, Some(near_top)), 730);
        // When the island blocks the work area and there is no margin on either side, fall back to
        // the height of the work area.
        assert_eq!(root_max_height(w, Some(work(0, 0, 1000, 800))), 800);
    }

    #[test]
    fn a_tall_menu_stays_off_the_exclude_rect() {
        let w = work(0, 0, 1000, 800);
        for island in [ISLAND, work(100, 20, 300, 70), work(100, 380, 300, 430)] {
            // Even a menu taller than the work area does not overlap the island if its height is
            // cut at the upper limit.
            let h = 2000.min(root_max_height(w, Some(island)));
            let anchor = (island.left, island.bottom);
            let (_, y) = place_root(anchor, (200, h), w, Some(island));
            assert!(
                y + h <= island.top || y >= island.bottom,
                "overlapped island {:?}: y={y} h={h}",
                (island.top, island.bottom)
            );
        }
    }

    #[test]
    fn submenus_open_to_the_right_and_flip_to_the_left_when_blocked() {
        let w = work(0, 0, 1000, 800);
        let parent = work(700, 100, 900, 400);
        // If it fits on the right, leave it. Vertically, the top edge of the parent item - pad_y.
        assert_eq!(place_submenu(parent, 200, (80, 200), 4, w), (900, 196));
        // If it does not fit on the right, to the left of the parent.
        assert_eq!(place_submenu(parent, 200, (300, 200), 4, w), (400, 196));
        // The amount that overflows at the bottom edge is pushed up.
        assert_eq!(place_submenu(parent, 700, (80, 200), 4, w), (900, 600));
    }

    #[test]
    fn keyboard_selection_scrolls_the_item_into_view() {
        let m = Metrics::for_dpi(DPI);
        let items: Vec<ItemMetrics> = (0..40).map(|_| item(10)).collect();
        let l = compute_layout(&items, m, 300);

        // Near the head, it does not move.
        assert_eq!(scroll_to_reveal(&l, m, 0, 0), 0);
        // When the tail is chosen, it scrolls to the upper limit to match the bottom edge (the
        // bottom padding is snapped to the end).
        assert_eq!(scroll_to_reveal(&l, m, 39, 0), l.max_scroll);
        // Going back up returns to the head (it does not stop with the top padding hidden).
        assert_eq!(scroll_to_reveal(&l, m, 0, l.max_scroll), 0);
        // An item in the middle scrolls only as much as needed (no snapping to the end).
        let middle = scroll_to_reveal(&l, m, 20, 0);
        assert_eq!(middle, l.tops[20] + l.heights[20] - l.viewport_height(m));
        assert!(middle > 0 && middle < l.max_scroll);
        // Always 0 for a menu that does not scroll.
        let short = compute_layout(&[item(10)], m, 1000);
        assert_eq!(scroll_to_reveal(&short, m, 0, 0), 0);
    }

    #[test]
    fn metrics_scale_with_dpi() {
        let m96 = Metrics::for_dpi(96);
        let m192 = Metrics::for_dpi(192);
        assert_eq!(m192.item_height, m96.item_height * 2);
        assert_eq!(m192.corner_radius, m96.corner_radius * 2);
        assert_eq!(m192.text_left, m96.text_left * 2);
    }
}
