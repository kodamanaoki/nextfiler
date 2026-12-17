//! The Details tab (#1507): the tab bar at the top edge of the side pane, and the drawing of the
//! details (metadata).
//!
//! It owns no new window. As a display mode of the preview host, it draws a [Details | Preview] tab
//! bar at the top edge of the same window, and draws the [`InfoView`] into the content area only
//! while `Details` is shown. The rectangle computation of the tab bar goes through the **same pure
//! function** ([`tab_rects`]) for drawing and hit testing — computing them separately would make
//! the visible tab and the responding tab drift apart.

use super::{HostState, PaintCtx, draw_details, line_height, padding};
use crate::domain::config::SidePaneTab;
use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, Ellipse, FillRect, GetDC, GetStockObject, HBRUSH, HDC, HGDIOBJ,
    IntersectClipRect, NULL_PEN, ReleaseDC, RestoreDC, SaveDC, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::WindowsAndMessaging::SM_CXVSCROLL;

/// What is drawn on the Details tab. It holds only strings that are already localized, and the
/// host draws them as received (this keeps the component independent of i18n).
///
/// To make it easy to extend with more rows (tags and the like), it is kept as a plain form of
/// just a heading and a sequence of (label, value).
#[derive(Clone, Debug)]
pub struct InfoView {
    /// The heading (a name, a count, and so on). Drawn on one line with end ellipsis.
    pub title: String,
    /// The sequence of info rows.
    pub rows: Vec<InfoRow>,
    /// The tag section drawn below the rows (#1507). `None` omits the whole section (the tag
    /// feature is unavailable, or there is no target).
    pub tags: Option<InfoTagSection>,
}

/// One label / value row of the Details tab.
#[derive(Clone, Debug, PartialEq)]
pub struct InfoRow {
    pub label: String,
    pub value: String,
    /// The value is a path: it is shortened in the middle so that the file name stays visible.
    pub is_path: bool,
}

impl InfoRow {
    /// A row whose value is plain text (shortened at the end).
    pub fn text(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            is_path: false,
        }
    }

    /// A row whose value is a path (shortened in the middle).
    pub fn path(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            is_path: true,
            ..Self::text(label, value)
        }
    }
}

/// The tag section of the Details tab. The wording is received already localized, and the host does
/// not depend on i18n.
#[derive(Clone, Debug)]
pub struct InfoTagSection {
    /// The heading ("Tags").
    pub heading: String,
    /// The wording added in a dimmed color when there is not a single tag ("No tags").
    pub none_label: String,
    /// The display of the trailing add chip ("+").
    pub add_label: String,
    /// The wording for the tags that did not fit ("3 more"), given their number. It is a
    /// function because only the layout knows the number.
    pub more_label: fn(usize) -> String,
    /// The tags to line up.
    pub tags: Vec<InfoTag>,
}

/// One tag chip.
#[derive(Clone, Debug)]
pub struct InfoTag {
    /// The tag ID (handed to the main window when clicked to open / remove).
    pub id: String,
    pub name: String,
    /// The color dot. If `None` (high contrast, or colors disabled in the settings) the dot is not
    /// drawn.
    pub color: Option<COLORREF>,
    /// Whether to show the "×" (remove). Only when pressing it would change what is displayed (a
    /// tag that comes only from a rule does not show it).
    pub removable: bool,
}

/// What a chip hits. The `usize` is an index into [`InfoTagSection::tags`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChipKind {
    /// The body of the chip (moves to the tag).
    Open(usize),
    /// The "×" at the right end of the chip (remove).
    Remove(usize),
    /// The trailing "+" (the assignment popup).
    Add,
}

/// A pair of a drawing rectangle and what it hits. Drawing and hit testing go through the result of
/// the same [`tag_chip_layout`].
#[derive(Clone, Copy, Debug)]
pub(super) struct ChipRect {
    pub kind: ChipKind,
    pub rect: RECT,
}

/// The dimensions of the chip placement (already converted for DPI).
struct ChipMetrics {
    /// The height of a chip.
    height: i32,
    /// The padding inside a chip (left and right).
    pad: i32,
    /// The gap between the dot and the name, and between chips.
    gap: i32,
    /// The diameter of the color dot.
    dot: i32,
    /// The width of the "×".
    remove_w: i32,
}

fn chip_metrics(dpi: u32) -> ChipMetrics {
    let scale = |v: i32| v * dpi as i32 / 96;
    ChipMetrics {
        height: line_height(dpi) + scale(4),
        pad: scale(6),
        gap: scale(4),
        dot: scale(8),
        remove_w: line_height(dpi),
    }
}

/// Lines up the tag chips (the common source for drawing and hit testing).
///
/// - `area`: the drawing area of the details. `top`: the top edge of the first row. `lead_w`: the
///   width to leave at the start (the "No tags" wording when there is no tag. Leave nothing if 0).
/// - `chips`: per tag, (the drawn width of the name, whether to show the "×"). `add_text_w`: the
///   width of the "+" text.
/// - It wraps when the width is insufficient. **Rows that do not fit at the bottom edge of the
///   area are not returned** (not drawn, not hit; the chips do not scroll). **The "+" is always
///   kept** — if it did not fit, it is placed at the end of the last row that fit (if it does not
///   fit there, the last chip of that row is dropped to make room). This prevents tags from
///   becoming impossible to add. Nothing is returned only when the area has not even one row.
pub(super) fn tag_chip_layout(
    area: &RECT,
    dpi: u32,
    top: i32,
    lead_w: i32,
    chips: &[(i32, bool)],
    add_text_w: i32,
) -> Vec<ChipRect> {
    let m = chip_metrics(dpi);
    let avail = (area.right - area.left).max(1);
    let mut out = Vec::with_capacity(chips.len() * 2 + 1);
    let mut x = area.left + if lead_w > 0 { lead_w + m.gap } else { 0 };
    let mut y = top;
    let mut at_row_start = lead_w <= 0;
    let first_x = x;
    if top + m.height > area.bottom {
        return out;
    }
    let add_w = (add_text_w + 2 * m.pad).min(avail);
    let items = chips
        .iter()
        .enumerate()
        .map(|(i, (text_w, removable))| {
            let body = m.pad + m.dot + m.gap + text_w + m.pad;
            (Some(i), body, if *removable { m.remove_w } else { 0 })
        })
        .chain(std::iter::once((None, add_text_w + 2 * m.pad, 0)));
    for (index, body, remove) in items {
        let w = (body + remove).min(avail);
        if !at_row_start && x + w > area.right {
            x = area.left;
            y += m.height + m.gap;
        }
        if y + m.height > area.bottom {
            break;
        }
        let rect = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + m.height,
        };
        match index {
            Some(i) if remove > 0 => {
                let split = (rect.right - remove).max(rect.left);
                out.push(ChipRect {
                    kind: ChipKind::Open(i),
                    rect: RECT {
                        right: split,
                        ..rect
                    },
                });
                out.push(ChipRect {
                    kind: ChipKind::Remove(i),
                    rect: RECT {
                        left: split,
                        ..rect
                    },
                });
            }
            Some(i) => out.push(ChipRect {
                kind: ChipKind::Open(i),
                rect,
            }),
            None => out.push(ChipRect {
                kind: ChipKind::Add,
                rect,
            }),
        }
        x += w + m.gap;
        at_row_start = false;
    }
    if !out.iter().any(|c| c.kind == ChipKind::Add) {
        // Cut off at the bottom edge: place the "+" to the right of the last chip that fit. If it
        // does not fit, keep dropping chips (even after dropping down to the first one, it can
        // always be placed at the start of a row).
        let (mut ax, mut ay) = out
            .last()
            .map_or((first_x, top), |c| (c.rect.right + m.gap, c.rect.top));
        while ax + add_w > area.right && !out.is_empty() {
            let Some(popped) = out.pop() else { break };
            let mut left = popped.rect.left;
            if let ChipKind::Remove(i) = popped.kind
                && out.last().is_some_and(|c| c.kind == ChipKind::Open(i))
                && let Some(open) = out.pop()
            {
                left = open.rect.left;
            }
            (ax, ay) = (left, popped.rect.top);
        }
        out.push(ChipRect {
            kind: ChipKind::Add,
            rect: RECT {
                left: ax,
                top: ay,
                right: ax + add_w,
                bottom: ay + m.height,
            },
        });
    }
    out
}

/// The chip that `(x, y)` hits. `None` for a gap or outside the area.
pub(super) fn chip_at(layout: &[ChipRect], x: i32, y: i32) -> Option<ChipRect> {
    layout
        .iter()
        .find(|c| x >= c.rect.left && x < c.rect.right && y >= c.rect.top && y < c.rect.bottom)
        .copied()
}

/// The chips that can be selected with the keyboard (#2611). Of the placement, only `Open` and
/// `Add` are kept, in order — the "×" is the right half of the same chip as the body, so it is not
/// made a separate stop (it is removed with `Delete`). A chip that did not fit and dropped out of
/// the placement cannot be selected by key either, just as with the mouse.
pub(super) fn chip_stops(layout: &[ChipRect]) -> Vec<ChipRect> {
    layout
        .iter()
        .filter(|c| !matches!(c.kind, ChipKind::Remove(_)))
        .copied()
        .collect()
}

/// How many of the `total` tags have no chip in the placement.
fn hidden_tags(total: usize, layout: &[ChipRect]) -> usize {
    let shown = layout
        .iter()
        .filter(|c| matches!(c.kind, ChipKind::Open(_)))
        .count();
    total.saturating_sub(shown)
}

/// An operation that moves the chip selection one step (#2611). Carried in the `wparam` of
/// `NFPV_CHIP_STEP`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChipStep {
    /// To the previous one (`←`).
    Prev,
    /// To the next one (`→`).
    Next,
    /// To the first (`Home`).
    First,
    /// To the end, the "+" (`End`).
    Last,
}

impl ChipStep {
    /// The order in which values are put into `wparam` (paired with [`Self::from_wparam`]).
    /// **Reordering changes the meaning of the private message**, so add new entries at the end
    /// (the same practice as `ImageOp`).
    const ALL: [ChipStep; 4] = [
        ChipStep::Prev,
        ChipStep::Next,
        ChipStep::First,
        ChipStep::Last,
    ];

    /// The value put into the `wparam` of the private message.
    pub fn to_wparam(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }

    /// Restores it from `wparam`. `None` when out of range (nothing is done for an unknown
    /// value).
    pub fn from_wparam(wparam: usize) -> Option<Self> {
        Self::ALL.get(wparam).copied()
    }
}

/// Where the selected chip `cur` (among `len` stops) ends up after moving by `step`. **It stops at
/// the ends** (no wrapping). 0 if `len == 0`. Even if `cur` is out of range, it is first clamped
/// into range.
pub(super) fn step_chip_focus(cur: usize, len: usize, step: ChipStep) -> usize {
    let Some(last) = len.checked_sub(1) else {
        return 0;
    };
    let cur = cur.min(last);
    match step {
        ChipStep::Prev => cur.saturating_sub(1),
        ChipStep::Next => (cur + 1).min(last),
        ChipStep::First => 0,
        ChipStep::Last => last,
    }
}

/// The drawing area of the details (inside the body). Drawing and hit testing use the same
/// rectangle.
fn info_area(client: &RECT, state: &HostState) -> RECT {
    let body = body_client(client, state.dpi);
    let pad = padding(state.dpi);
    let left = body.left + 1 + pad;
    RECT {
        left,
        top: body.top + pad,
        right: (body.right - pad).max(left),
        bottom: (body.bottom - pad).max(body.top + pad),
    }
}

/// How the area of the details is divided between the rows and the tag section (#3382).
///
/// Everything that depends on the division — the drawing, the hit test, the keys, the scroll bar
/// and the positions given to assistive technology — goes through this one result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DetailsSplit {
    /// The height in which the heading and the rows are shown.
    rows_h: i32,
    /// How far the heading and the rows can be scrolled. 0 when all of them fit.
    max_scroll: i32,
    /// The top edge of the tag section, measured from the top of the area. `None` if there is no
    /// section or the area is too low for it.
    tags_top: Option<i32>,
}

/// The height of the heading and the rows.
fn rows_height(dpi: u32, rows: usize) -> i32 {
    let lh = line_height(dpi);
    lh + lh / 3 + rows as i32 * lh
}

/// Divides an area of height `area_h`. `content_h` is the height of the heading and the rows, and
/// `chips_h` the height all the chips need (`None` = no tag section).
///
/// - Everything fits: the section directly follows the rows.
/// - It does not: the section is fixed to the bottom, and the rows scroll above it. The section
///   takes at most half of the area, or what the rows leave if that is more, so it never shows
///   fewer chips than the rows leave room for.
/// - No room for the heading, one row and one line of chips: no section; the rows use the whole
///   area.
fn split_details(dpi: u32, area_h: i32, content_h: i32, chips_h: Option<i32>) -> DetailsSplit {
    let without_tags = DetailsSplit {
        rows_h: content_h.min(area_h).max(0),
        max_scroll: (content_h - area_h).max(0),
        tags_top: None,
    };
    let Some(chips_h) = chips_h else {
        return without_tags;
    };
    let lh = line_height(dpi);
    let gap = lh / 2;
    let m = chip_metrics(dpi);
    // What the section needs besides the chips: the gap above it and its heading.
    let frame = gap + lh;
    let least_rows = content_h.min(rows_height(dpi, 1));
    if least_rows + frame + m.height > area_h {
        return without_tags;
    }
    let limit = (area_h / 2)
        .max(area_h - content_h)
        .max(frame + m.height)
        .min(area_h - least_rows);
    // Only whole lines of chips, so that no empty strip is left below them.
    let lines = ((limit - frame + m.gap) / (m.height + m.gap)).max(1);
    let tags_h = frame + chips_h.min(lines * (m.height + m.gap) - m.gap);
    let rows_h = content_h.min(area_h - tags_h);
    DetailsSplit {
        rows_h,
        max_scroll: content_h - rows_h,
        tags_top: Some(rows_h + gap),
    }
}

/// The placement of the tag section: the top edge of the heading, the rectangle of the "No tags"
/// wording, and the chips.
struct TagSectionLayout {
    heading_top: i32,
    none_rect: Option<RECT>,
    chips: Vec<ChipRect>,
}

/// The placement of the whole body of the Details tab.
pub(super) struct DetailsLayout {
    /// Where the heading and the rows are shown.
    rows: RECT,
    /// How far they can be scrolled. 0 when all of them fit.
    pub max_scroll: i32,
    /// How far they are scrolled now, within [`Self::max_scroll`].
    pub scroll: i32,
    /// The rectangle of the scroll bar. `Some` only when there is something to scroll.
    pub scroll_bar: Option<RECT>,
    tags: Option<TagSectionLayout>,
}

impl DetailsLayout {
    /// The height of one page of the rows.
    pub fn page(&self) -> i32 {
        self.rows.bottom - self.rows.top
    }

    /// The part of the window that changes when the rows are scrolled.
    pub fn rows_rect(&self) -> RECT {
        self.rows
    }
}

/// Computes the placement of the body. The font used for drawing must already be selected into
/// `hdc`.
unsafe fn layout_details(
    hdc: HDC,
    client: &RECT,
    state: &HostState,
    info: &InfoView,
) -> DetailsLayout {
    let dpi = state.dpi;
    let area = info_area(client, state);
    // SAFETY: the caller passes a valid DC with the font already selected (the contract of this
    // function).
    let measure = |text: &str| unsafe { crate::presentation::text_draw::measure_width(hdc, text) };
    let measured = info.tags.as_ref().map(|section| {
        let lead_w = if section.tags.is_empty() {
            measure(&section.none_label)
        } else {
            0
        };
        let widths: Vec<(i32, bool)> = section
            .tags
            .iter()
            .map(|t| (measure(&t.name), t.removable))
            .collect();
        (lead_w, widths, measure(&section.add_label))
    });
    // The height all the chips need, from the same layout without a bottom edge.
    let chips_h = measured.as_ref().map(|(lead_w, widths, add_w)| {
        let endless = RECT {
            top: 0,
            bottom: i32::MAX / 2,
            ..area
        };
        tag_chip_layout(&endless, dpi, 0, *lead_w, widths, *add_w)
            .last()
            .map_or(0, |c| c.rect.bottom)
    });
    let split = split_details(
        dpi,
        area.bottom - area.top,
        rows_height(dpi, info.rows.len()),
        chips_h,
    );
    let tags = split
        .tags_top
        .zip(measured)
        .map(|(top, (lead_w, widths, add_w))| {
            let heading_top = area.top + top;
            let top = heading_top + line_height(dpi);
            TagSectionLayout {
                heading_top,
                none_rect: (lead_w > 0).then_some(RECT {
                    left: area.left,
                    top,
                    right: (area.left + lead_w).min(area.right),
                    bottom: top + chip_metrics(dpi).height,
                }),
                chips: tag_chip_layout(&area, dpi, top, lead_w, &widths, add_w),
            }
        });
    let mut rows = RECT {
        bottom: area.top + split.rows_h,
        ..area
    };
    // The bar stands at the right edge of the window, beside the rows only: the tag section does
    // not scroll with them, and keeping its width avoids wrapping the chips differently.
    let scroll_bar = (split.max_scroll > 0).then(|| {
        // SAFETY: only reads a system metric.
        let width = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, dpi) };
        let left = (client.right - width).max(area.left);
        rows.right = rows.right.min(left - padding(dpi) / 2).max(rows.left);
        RECT {
            left,
            right: client.right.max(left),
            ..rows
        }
    });
    DetailsLayout {
        rows,
        max_scroll: split.max_scroll,
        scroll: state.info_scroll.clamp(0, split.max_scroll),
        scroll_bar,
        tags,
    }
}

/// The placement of the body of the Details tab. `None` unless the tab is shown and has content.
///
/// It goes through the same [`layout_details`] as drawing. Measuring needs a DC, so one is
/// obtained temporarily from `hwnd`.
pub(super) unsafe fn details_layout(
    hwnd: HWND,
    client: &RECT,
    state: &HostState,
) -> Option<DetailsLayout> {
    if state.tab != SidePaneTab::Details {
        return None;
    }
    let info = state.info.as_ref()?;
    unsafe {
        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return None;
        }
        let old = state.fonts.ui.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        let layout = layout_details(hdc, client, state, info);
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
        ReleaseDC(Some(hwnd), hdc);
        Some(layout)
    }
}

/// The placement of the tag chips on the Details tab (`Some` only while the tag section is shown).
/// The common source for hit testing ([`chip_at`]) and keyboard operation ([`chip_stops`]).
pub(super) unsafe fn chip_layout(
    hwnd: HWND,
    client: &RECT,
    state: &HostState,
) -> Option<Vec<ChipRect>> {
    // Without a section there is nothing to measure.
    state.info.as_ref()?.tags.as_ref()?;
    let layout = unsafe { details_layout(hwnd, client, state) }?;
    Some(layout.tags?.chips)
}

/// An operation that scrolls the rows from the keyboard (#3382). Carried in the `wparam` of
/// `NFPV_INFO_SCROLL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InfoScroll {
    LineUp,
    LineDown,
    PageUp,
    PageDown,
}

impl InfoScroll {
    /// The order in which values are put into `wparam`. Add new entries at the end (the same
    /// practice as [`ChipStep`]).
    const ALL: [InfoScroll; 4] = [
        InfoScroll::LineUp,
        InfoScroll::LineDown,
        InfoScroll::PageUp,
        InfoScroll::PageDown,
    ];

    /// The value put into the `wparam` of the private message.
    pub fn to_wparam(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }

    /// Restores it from `wparam`. `None` when out of range.
    pub fn from_wparam(wparam: usize) -> Option<Self> {
        Self::ALL.get(wparam).copied()
    }

    /// How far it scrolls (positive = down). A page keeps one line of the previous one.
    pub(super) fn distance(self, dpi: u32, page: i32) -> i32 {
        let line = line_height(dpi);
        let page = (page - line).max(line);
        match self {
            InfoScroll::LineUp => -line,
            InfoScroll::LineDown => line,
            InfoScroll::PageUp => -page,
            InfoScroll::PageDown => page,
        }
    }
}

/// The height of the tab bar (top and bottom padding + 1 line).
pub(super) fn tab_strip_height(dpi: u32) -> i32 {
    line_height(dpi) + padding(dpi)
}

/// The thickness of the underline of the selected tab (physical px). It thickens with DPI, but is
/// at least 2px even at 100% so that it is not overlooked.
pub(super) fn underline_thickness(dpi: u32) -> i32 {
    (2 * dpi as i32 / 96).max(2)
}

/// The body: the client rectangle minus the tab bar. The content, the details strip, the find
/// bar, the body EDIT and the handler's holder are all laid out inside this rectangle. It is not
/// inverted even when the rectangle is too short.
pub(super) fn body_client(client: &RECT, dpi: u32) -> RECT {
    let top = (client.top + tab_strip_height(dpi)).min(client.bottom.max(client.top));
    RECT { top, ..*client }
}

/// The rectangle of the tab bar (inside the 1px separator line at the left edge).
pub(super) fn tab_strip_rect(client: &RECT, dpi: u32) -> RECT {
    RECT {
        left: client.left + 1,
        top: client.top,
        right: client.right,
        bottom: body_client(client, dpi).top,
    }
}

/// Whether `y` in client coordinates falls within the height range of the tab bar.
pub(super) fn in_tab_strip(client: &RECT, dpi: u32, y: i32) -> bool {
    y >= client.top && y < tab_strip_rect(client, dpi).bottom
}

/// The rectangles of the two tabs ([Details] and [Preview] from the left). The width of the bar is
/// split into halves. The common source for drawing and hit testing.
pub(super) fn tab_rects(client: &RECT, dpi: u32) -> [(SidePaneTab, RECT); 2] {
    let strip = tab_strip_rect(client, dpi);
    let mid = strip.left + (strip.right - strip.left).max(0) / 2;
    [
        (
            SidePaneTab::Details,
            RECT {
                right: mid,
                ..strip
            },
        ),
        (SidePaneTab::Preview, RECT { left: mid, ..strip }),
    ]
}

/// The tab that the client coordinates `(x, y)` hit. `None` outside the bar or on the separator
/// line at the left edge.
pub(super) fn tab_at(client: &RECT, dpi: u32, x: i32, y: i32) -> Option<SidePaneTab> {
    tab_rects(client, dpi)
        .into_iter()
        .find(|(_, rc)| x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom)
        .map(|(tab, _)| tab)
}

/// Draws the tab bar. The selected tab is shown with **bold + underline** and does not rely only on
/// color (the shade of the text color) — even where high contrast collapses the difference between
/// the dimmed and the normal color, the shape still tells them apart (#905).
pub(super) unsafe fn draw_tab_strip(hdc: HDC, client: &RECT, state: &HostState) {
    unsafe {
        let strip = tab_strip_rect(client, state.dpi);
        let line = CreateSolidBrush(state.colors.border);
        // The separator line at the bottom edge of the bar (full width, 1px).
        let sep = RECT {
            top: (strip.bottom - 1).max(strip.top),
            ..strip
        };
        FillRect(hdc, &sep, line);
        let _ = DeleteObject(HGDIOBJ(line.0));

        SetBkMode(hdc, TRANSPARENT);
        let thickness = underline_thickness(state.dpi);
        for (tab, rc) in tab_rects(client, state.dpi) {
            let selected = tab == state.tab;
            let label = match tab {
                SidePaneTab::Details => &state.tab_labels.0,
                SidePaneTab::Preview => &state.tab_labels.1,
            };
            let font = if selected {
                state.fonts.ui_bold.or(state.fonts.ui)
            } else {
                state.fonts.ui
            };
            let old = font.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
            SetTextColor(
                hdc,
                if selected {
                    state.colors.text
                } else {
                    state.colors.muted
                },
            );
            let mut text_rc = RECT {
                bottom: (rc.bottom - thickness).max(rc.top),
                ..rc
            };
            crate::presentation::text_draw::draw_text(
                hdc,
                label,
                &mut text_rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            if let Some(old) = old {
                SelectObject(hdc, old);
            }
            if selected {
                let underline = CreateSolidBrush(state.colors.text);
                let ul = RECT {
                    top: (rc.bottom - thickness).max(rc.top),
                    ..rc
                };
                FillRect(hdc, &ul, underline);
                let _ = DeleteObject(HGDIOBJ(underline.0));
            }
        }
    }
}

/// Draws the body of the Details tab (the heading + the two columns of label / value + the tag
/// section). The content (image, text) is not drawn.
///
/// `focused`: whether the host itself has focus. When true, a thick frame is drawn on the chip
/// selected by key (#2611).
pub(super) unsafe fn draw_info(hdc: HDC, client: &RECT, state: &HostState, focused: bool) {
    let Some(info) = state.info.as_ref() else {
        return;
    };
    unsafe {
        SetBkMode(hdc, TRANSPARENT);
        let old = state.fonts.ui.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        let layout = layout_details(hdc, client, state, info);
        let rows = layout.rows;
        // The rows are drawn at their full height and shifted up by the scroll position; a row cut
        // by the edge is clipped.
        let saved = SaveDC(hdc);
        if layout.max_scroll > 0 {
            IntersectClipRect(hdc, rows.left, rows.top, rows.right, rows.bottom);
        }
        let top = rows.top - layout.scroll;
        draw_details(
            hdc,
            &RECT {
                top,
                bottom: top + rows_height(state.dpi, info.rows.len()),
                ..rows
            },
            &info.title,
            info.rows
                .iter()
                .map(|r| (r.label.as_str(), r.value.as_str(), r.is_path)),
            state.fonts.ui,
            &PaintCtx {
                colors: &state.colors,
                dpi: state.dpi,
            },
        );
        let _ = RestoreDC(hdc, saved);
        if let (Some(section), Some(tags)) = (info.tags.as_ref(), layout.tags.as_ref()) {
            let area = info_area(client, state);
            draw_tag_section(hdc, &area, state, tags, section, focused);
        }
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
    }
}

/// Draws the tag section (the heading and the chips) at `layout` (shared with hit testing).
///
/// If `focused` is true, the outer edge of the chip selected by key (the `chip_focus`-th of
/// [`chip_stops`]) is surrounded with 2px of `colors.text`. The normal frame is 1px of
/// `colors.border`, so even in high contrast where the color difference collapses, the thickness
/// tells them apart.
unsafe fn draw_tag_section(
    hdc: HDC,
    area: &RECT,
    state: &HostState,
    layout: &TagSectionLayout,
    section: &InfoTagSection,
    focused: bool,
) {
    unsafe {
        let lh = line_height(state.dpi);
        let m = chip_metrics(state.dpi);
        let colors = &state.colors;
        let text_at = |text: &str, rc: &RECT, color: COLORREF, align| {
            SetTextColor(hdc, color);
            let mut rc = *rc;
            crate::presentation::text_draw::draw_text(
                hdc,
                text,
                &mut rc,
                align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        };
        let left_align = windows::Win32::Graphics::Gdi::DT_LEFT;
        let heading_rc = RECT {
            left: area.left,
            top: layout.heading_top,
            right: area.right,
            bottom: layout.heading_top + lh,
        };
        // The tags that did not fit are counted at the right end of the heading; they can be seen
        // and changed from "+".
        let hidden = hidden_tags(section.tags.len(), &layout.chips);
        let mut name_rc = heading_rc;
        if hidden > 0 {
            let more = (section.more_label)(hidden);
            text_at(&more, &heading_rc, colors.muted, DT_RIGHT);
            // In a narrow pane the heading is shortened, not drawn over the count.
            let more_w = crate::presentation::text_draw::measure_width(hdc, &more);
            name_rc.right = (area.right - more_w - m.gap).max(area.left);
        }
        text_at(&section.heading, &name_rc, colors.muted, left_align);
        if let Some(rc) = layout.none_rect {
            text_at(&section.none_label, &rc, colors.muted, left_align);
        }
        let border = CreateSolidBrush(colors.border);
        // A frame of `t` px (the 4 sides, top / bottom / left / right, toward the inside of `rc`).
        let frame_with = |rc: &RECT, brush: HBRUSH, t: i32| {
            for edge in [
                RECT {
                    bottom: rc.top + t,
                    ..*rc
                },
                RECT {
                    top: rc.bottom - t,
                    ..*rc
                },
                RECT {
                    right: rc.left + t,
                    ..*rc
                },
                RECT {
                    left: rc.right - t,
                    ..*rc
                },
            ] {
                FillRect(hdc, &edge, brush);
            }
        };
        let frame = |rc: &RECT| frame_with(rc, border, 1);
        // The frame surrounds the whole chip including the "×" (the "×" follows right next to the
        // body).
        let whole = |chip: &ChipRect| match chip.kind {
            ChipKind::Open(i) if section.tags[i].removable => RECT {
                right: chip.rect.right + m.remove_w,
                ..chip.rect
            },
            _ => chip.rect,
        };
        for chip in &layout.chips {
            let rc = chip.rect;
            match chip.kind {
                ChipKind::Open(i) => {
                    let tag = &section.tags[i];
                    frame(&whole(chip));
                    let mut text_left = rc.left + m.pad;
                    if let Some(color) = tag.color {
                        let dot_top = rc.top + (rc.bottom - rc.top - m.dot) / 2;
                        let brush = CreateSolidBrush(color);
                        let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
                        let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
                        let _ = Ellipse(
                            hdc,
                            text_left,
                            dot_top,
                            text_left + m.dot + 1,
                            dot_top + m.dot + 1,
                        );
                        SelectObject(hdc, old_pen);
                        SelectObject(hdc, old_brush);
                        let _ = DeleteObject(HGDIOBJ(brush.0));
                    }
                    text_left += m.dot + m.gap;
                    text_at(
                        &tag.name,
                        &RECT {
                            left: text_left,
                            right: (rc.right - m.pad).max(text_left),
                            ..rc
                        },
                        colors.text,
                        left_align,
                    );
                }
                ChipKind::Remove(_) => {
                    text_at("\u{00D7}", &rc, colors.muted, DT_CENTER);
                }
                ChipKind::Add => {
                    frame(&rc);
                    text_at(&section.add_label, &rc, colors.text, DT_CENTER);
                }
            }
        }
        if focused {
            let stops = chip_stops(&layout.chips);
            if let Some(stop) = stops.get(state.chip_focus.min(stops.len().saturating_sub(1))) {
                let ring = CreateSolidBrush(colors.text);
                frame_with(&whole(stop), ring, 2);
                let _ = DeleteObject(HGDIOBJ(ring.0));
            }
        }
        let _ = DeleteObject(HGDIOBJ(border.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(width: i32, height: i32) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        }
    }

    #[test]
    fn the_two_tabs_tile_the_strip_without_a_gap_or_overlap() {
        let c = client(320, 600);
        let strip = tab_strip_rect(&c, 96);
        let [(first, a), (second, b)] = tab_rects(&c, 96);
        assert_eq!(
            (first, second),
            (SidePaneTab::Details, SidePaneTab::Preview)
        );
        assert_eq!(a.left, strip.left);
        assert_eq!(a.right, b.left, "no gap and no overlap between the tabs");
        assert_eq!(b.right, strip.right);
        assert_eq!((a.top, a.bottom), (strip.top, strip.bottom));
    }

    /// Pressing any point inside a rectangle used for drawing hits the tab of that rectangle (the
    /// drawing and the hit testing are derived from the same source). Outside the rectangles and
    /// below the bar hit nothing.
    #[test]
    fn a_click_hits_the_tab_that_is_drawn_under_it() {
        for dpi in [96, 144, 192] {
            let c = client(401, 500);
            for (tab, rc) in tab_rects(&c, dpi) {
                for (x, y) in [
                    (rc.left, rc.top),
                    (rc.right - 1, rc.bottom - 1),
                    ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2),
                ] {
                    assert_eq!(tab_at(&c, dpi, x, y), Some(tab), "dpi={dpi} ({x},{y})");
                }
            }
            let strip = tab_strip_rect(&c, dpi);
            assert_eq!(
                tab_at(&c, dpi, 100, strip.bottom),
                None,
                "just below the bar is the body"
            );
            assert_eq!(
                tab_at(&c, dpi, 0, 1),
                None,
                "the separator line at the left edge"
            );
            assert_eq!(tab_at(&c, dpi, c.right, 1), None, "outside on the right");
        }
    }

    #[test]
    fn the_strip_scales_with_dpi_and_pushes_the_body_down() {
        let c = client(320, 600);
        assert!(tab_strip_height(144) > tab_strip_height(96));
        assert_eq!(body_client(&c, 96).top, tab_strip_height(96));
        assert_eq!(body_client(&c, 96).bottom, c.bottom);
        assert!(in_tab_strip(&c, 96, 0));
        assert!(!in_tab_strip(&c, 96, tab_strip_height(96)));
        assert!(underline_thickness(96) >= 2);
        assert!(underline_thickness(192) > underline_thickness(96));
    }

    fn area(width: i32, height: i32) -> RECT {
        RECT {
            left: 10,
            top: 40,
            right: 10 + width,
            bottom: 40 + height,
        }
    }

    fn center(rc: &RECT) -> (i32, i32) {
        ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2)
    }

    /// The center and the four corners of a rectangle used for drawing hit the corresponding kind,
    /// and gaps between chips and outside the area hit nothing. It includes the case of wrapping to
    /// a 2nd row in a narrow area (96 / 144 DPI).
    #[test]
    fn chip_hit_test() {
        for dpi in [96u32, 144] {
            let a = area(200 * dpi as i32 / 96, 400);
            // Name width 60 with × / name width 60 without × / name width 60 with × (wraps to the
            // 2nd row here).
            let chips = [(60, true), (60, false), (60, true)];
            let layout = tag_chip_layout(&a, dpi, a.top, 0, &chips, 10);
            let kinds: Vec<ChipKind> = layout.iter().map(|c| c.kind).collect();
            assert_eq!(
                kinds,
                vec![
                    ChipKind::Open(0),
                    ChipKind::Remove(0),
                    ChipKind::Open(1),
                    ChipKind::Open(2),
                    ChipKind::Remove(2),
                    ChipKind::Add,
                ],
                "dpi={dpi}"
            );
            let top_row = layout[0].rect.top;
            assert!(
                layout.iter().any(|c| c.rect.top > top_row),
                "dpi={dpi}: a narrow area must wrap and make a 2nd row"
            );
            for c in &layout {
                let r = c.rect;
                for (x, y) in [
                    center(&r),
                    (r.left, r.top),
                    (r.right - 1, r.bottom - 1),
                    (r.left, r.bottom - 1),
                    (r.right - 1, r.top),
                ] {
                    assert_eq!(
                        chip_at(&layout, x, y).map(|h| h.kind),
                        Some(c.kind),
                        "dpi={dpi} {:?} ({x},{y})",
                        c.kind
                    );
                }
                assert!(
                    r.left >= a.left && r.right <= a.right,
                    "fits in the width of the area"
                );
            }
            // The gap between chips next to each other on the same row.
            let first = layout[1].rect; // the × of #0
            let next = layout[2].rect; // the body of #1
            assert!(next.left > first.right, "there is a gap between chips");
            assert_eq!(
                chip_at(&layout, first.right, center(&first).1).map(|h| h.kind),
                None,
                "dpi={dpi}: a gap hits nothing"
            );
            // Outside the area (left, top, bottom, right).
            let (cx, cy) = center(&layout[0].rect);
            assert!(chip_at(&layout, a.left - 1, cy).is_none());
            assert!(chip_at(&layout, cx, layout[0].rect.top - 1).is_none());
            assert!(chip_at(&layout, a.right, cy).is_none());
            assert!(chip_at(&layout, cx, a.bottom + 100).is_none());
        }
    }

    /// Rows that do not fit at the bottom edge of the area are not returned, but the "+" always
    /// remains (at the end of the last row that fit; if it does not fit there, the last chip of
    /// that row is dropped to make room). When there are no tags, the width of "No tags" is left at
    /// the start and only the "+" follows. Nothing is returned only when the area has not even one
    /// row.
    #[test]
    fn chips_below_the_area_are_dropped_and_the_empty_case_keeps_the_lead() {
        let a = area(200, 24);
        let chips = vec![(60, false); 30];
        let layout = tag_chip_layout(&a, 96, a.top, 0, &chips, 10);
        assert!(
            layout.iter().all(|c| c.rect.bottom <= a.bottom),
            "rows beyond the bottom edge are not returned"
        );
        assert_eq!(
            layout.last().map(|c| c.kind),
            Some(ChipKind::Add),
            "the + remains even if it does not fit"
        );
        assert_eq!(layout.iter().filter(|c| c.kind == ChipKind::Add).count(), 1);
        let m = chip_metrics(96);
        let add = layout.last().expect("add");
        assert!(
            add.rect.right <= a.right,
            "the + fits in the right edge of the area (the last chip is dropped to place it)"
        );
        assert!(
            layout
                .iter()
                .filter(|c| c.kind != ChipKind::Add)
                .all(|c| c.rect.right <= add.rect.left || c.rect.top != add.rect.top),
            "does not overlap chips on the same row"
        );
        assert_eq!(add.rect.bottom - add.rect.top, m.height);

        // Nothing is returned for an area without even one row.
        let tiny = area(200, 1);
        assert!(tag_chip_layout(&tiny, 96, tiny.top, 0, &chips, 10).is_empty());

        let a = area(200, 100);
        let layout = tag_chip_layout(&a, 96, a.top, 50, &[], 10);
        assert_eq!(layout.len(), 1);
        assert_eq!(layout[0].kind, ChipKind::Add);
        assert!(
            layout[0].rect.left >= a.left + 50,
            "placed to the right of the wording"
        );
    }

    /// The "×" half does not mix into the stops, and the "+" always remains at the end. If it did
    /// mix in, `←` `→` would stop separately on the body and the "×" of the same chip, and `Enter`
    /// would stop working on the "×".
    #[test]
    fn chip_stops_skip_remove_halves_and_keep_add_last() {
        let a = area(400, 400);
        let layout = tag_chip_layout(&a, 96, a.top, 0, &[(60, true), (60, false), (60, true)], 10);
        assert!(
            layout.iter().any(|c| matches!(c.kind, ChipKind::Remove(_))),
            "precondition: the placement has a ×"
        );
        let kinds: Vec<ChipKind> = chip_stops(&layout).iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            vec![
                ChipKind::Open(0),
                ChipKind::Open(1),
                ChipKind::Open(2),
                ChipKind::Add
            ]
        );
        // Even with no tags, the "+" alone can be selected.
        let empty = tag_chip_layout(&a, 96, a.top, 50, &[], 10);
        assert_eq!(
            chip_stops(&empty)
                .iter()
                .map(|c| c.kind)
                .collect::<Vec<_>>(),
            vec![ChipKind::Add]
        );
    }

    /// It does not wrap at the ends, does not return out of range, and is 0 when empty. It also
    /// checks the `wparam` round trip.
    #[test]
    fn step_chip_focus_stops_at_both_ends() {
        use ChipStep::{First, Last, Next, Prev};
        assert_eq!(
            step_chip_focus(0, 3, Prev),
            0,
            "before the first is the first"
        );
        assert_eq!(step_chip_focus(2, 3, Next), 2, "after the last is the last");
        assert_eq!(step_chip_focus(1, 3, Prev), 0);
        assert_eq!(step_chip_focus(1, 3, Next), 2);
        assert_eq!(step_chip_focus(2, 3, First), 0);
        assert_eq!(step_chip_focus(0, 3, Last), 2);
        assert_eq!(
            step_chip_focus(9, 3, Prev),
            1,
            "out of range is clamped before moving"
        );
        assert_eq!(step_chip_focus(9, 3, Next), 2);
        for step in [Prev, Next, First, Last] {
            assert_eq!(step_chip_focus(5, 0, step), 0, "0 when empty: {step:?}");
            assert_eq!(ChipStep::from_wparam(step.to_wparam()), Some(step));
        }
        assert_eq!(ChipStep::from_wparam(ChipStep::ALL.len()), None);
        assert_eq!(ChipStep::from_wparam(usize::MAX), None);
    }

    const TEST_COLORS: crate::presentation::components::preview_host::PreviewColors =
        crate::presentation::components::preview_host::PreviewColors {
            bg: COLORREF(0x00FF_FFFF),
            text: COLORREF(0x0000_00FF),
            muted: COLORREF(0x0080_8080),
            border: COLORREF(0x0000_FF00),
            warning: COLORREF(0x0000_80FF),
            dark: false,
        };

    /// The area height of a pane of height `pane_h` (given at 96 DPI).
    fn area_h(dpi: u32, pane_h: i32) -> i32 {
        pane_h * dpi as i32 / 96 - tab_strip_height(dpi) - 2 * padding(dpi)
    }

    /// The height of `lines` lines of chips.
    fn chip_lines(dpi: u32, lines: i32) -> i32 {
        let m = chip_metrics(dpi);
        lines * (m.height + m.gap) - m.gap
    }

    /// When everything fits, the section directly follows the rows (half a line below them), and
    /// nothing can be scrolled — the placement from before the rows could scroll.
    #[test]
    fn rows_that_fit_keep_the_old_layout() {
        for dpi in [96, 144] {
            for rows in 0..=9 {
                let content = rows_height(dpi, rows);
                let split = split_details(dpi, area_h(dpi, 335), content, Some(chip_lines(dpi, 1)));
                assert_eq!(
                    split,
                    DetailsSplit {
                        rows_h: content,
                        max_scroll: 0,
                        tags_top: Some(content + line_height(dpi) / 2),
                    },
                    "dpi={dpi} rows={rows}"
                );
            }
            // Without a tag section as well.
            let split = split_details(dpi, area_h(dpi, 335), rows_height(dpi, 12), None);
            assert_eq!((split.max_scroll, split.tags_top), (0, None));
        }
    }

    /// The rows do not fit in the first size of the floating window: the section stays, with its
    /// bottom at the bottom of the area, and the last row can be brought into view.
    #[test]
    fn overflowing_rows_keep_the_tags_at_the_bottom() {
        for dpi in [96, 144] {
            let h = area_h(dpi, 335);
            for rows in [10, 12, 60] {
                let content = rows_height(dpi, rows);
                let chips = chip_lines(dpi, 1);
                let split = split_details(dpi, h, content, Some(chips));
                let top = split.tags_top.expect("the tag section is shown");
                assert_eq!(top + line_height(dpi) + chips, h, "dpi={dpi} rows={rows}");
                assert!(split.rows_h < top, "the rows end above the section");
                assert!(split.max_scroll > 0);
                assert_eq!(
                    split.rows_h + split.max_scroll,
                    content,
                    "scrolled to the end, the bottom of the last row is at the edge"
                );
            }
        }
    }

    /// Many lines of chips take half of the area at most, but use what the rows leave when that is
    /// more.
    #[test]
    fn tag_lines_stop_at_half_of_the_area() {
        let dpi = 96;
        let h = area_h(dpi, 335);
        let section = |rows: usize, lines: i32| {
            let split = split_details(dpi, h, rows_height(dpi, rows), Some(chip_lines(dpi, lines)));
            (h - split.rows_h, split.max_scroll)
        };
        let (tags_h, scroll) = section(12, 20);
        assert!(tags_h <= h / 2 && scroll > 0);
        assert_eq!(tags_h, 30 + chip_lines(dpi, 4), "4 lines fit in the half");
        assert_eq!(section(12, 4).0, tags_h, "exactly as many as fit");
        assert_eq!(section(12, 2).0, 30 + chip_lines(dpi, 2));

        // 2 rows leave more than half: nothing to scroll, and the chips use all of it.
        let split = split_details(dpi, h, rows_height(dpi, 2), Some(chip_lines(dpi, 20)));
        assert_eq!(split.max_scroll, 0);
        assert_eq!(split.tags_top, Some(rows_height(dpi, 2) + 10));
    }

    /// Below the height for the heading, one row and one line of chips the section goes away and
    /// the rows use the whole area; at that height it is there.
    #[test]
    fn a_pane_too_low_for_the_tags_shows_the_rows_only() {
        for dpi in [96, 144] {
            let chips = chip_lines(dpi, 1);
            let least = rows_height(dpi, 1) + line_height(dpi) / 2 + line_height(dpi) + chips;
            let content = rows_height(dpi, 12);
            let split = split_details(dpi, least, content, Some(chips));
            assert!(split.tags_top.is_some());
            assert_eq!(split.rows_h, rows_height(dpi, 1));
            let split = split_details(dpi, least - 1, content, Some(chips));
            assert_eq!(
                split,
                DetailsSplit {
                    rows_h: least - 1,
                    max_scroll: content - (least - 1),
                    tags_top: None,
                }
            );
            let split = split_details(dpi, 0, content, Some(chips));
            assert_eq!((split.rows_h, split.max_scroll), (0, content));
        }
    }

    /// Gives the host `rows` rows and a client size, keeping its two tags.
    fn fill_rows(
        host: &mut crate::presentation::components::preview_host::PreviewHost,
        rows: usize,
        scroll: i32,
    ) {
        let mut info = unsafe { (*host.state).info.clone() }.expect("info");
        info.rows = (0..rows)
            .map(|i| InfoRow::text(format!("label {i}"), format!("value {i}")))
            .collect();
        host.set_info(Some(info), scroll);
    }

    fn resize(hwnd: HWND, width: i32, height: i32) {
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::MoveWindow(hwnd, 0, 0, width, height, false)
                .expect("resize");
        }
    }

    fn layout_of_host(
        host: &crate::presentation::components::preview_host::PreviewHost,
    ) -> DetailsLayout {
        let mut rc = RECT::default();
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetClientRect(host.hwnd, &mut rc)
                .expect("client");
            details_layout(host.hwnd, &rc, &*host.state).expect("layout")
        }
    }

    fn send(hwnd: HWND, msg: u32, wparam: usize) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                hwnd,
                msg,
                Some(WPARAM(wparam)),
                Some(LPARAM(0)),
            );
        }
    }

    /// The style bit, because the parent of the test host is never visible.
    fn bar_shown(host: &crate::presentation::components::preview_host::PreviewHost) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongPtrW, WS_VISIBLE};
        let bar = unsafe { (*host.state).info_scroll_bar }.expect("scroll bar");
        unsafe { GetWindowLongPtrW(bar, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 }
    }

    /// The wheel, the keys and the scroll bar move the rows within their range, and the chips stay
    /// where they are at every position, so a click, a key and assistive technology act on the
    /// chip that is drawn.
    #[test]
    fn chips_stay_under_the_pointer_at_any_scroll() {
        use crate::presentation::components::preview_host::NFPV_INFO_SCROLL;
        use windows::Win32::UI::WindowsAndMessaging::{
            DestroyWindow, SB_BOTTOM, SB_THUMBTRACK, SB_TOP, WM_MOUSEWHEEL, WM_VSCROLL,
        };
        let (parent, mut host) = details_host_with_two_tags();
        let hwnd = host.hwnd;
        host.update_dpi(96);
        resize(hwnd, 300, 335);
        fill_rows(&mut host, 12, 0);
        let top = layout_of_host(&host);
        assert!(top.max_scroll > 0 && bar_shown(&host));
        let bar = top.scroll_bar.expect("bar");
        assert!(
            top.rows.right <= bar.left,
            "the rows do not run under the bar"
        );
        let places = |l: &DetailsLayout| -> Vec<(ChipKind, RECT)> {
            let tags = l.tags.as_ref().expect("tags");
            tags.chips.iter().map(|c| (c.kind, c.rect)).collect()
        };
        let chips = places(&top);
        assert_eq!(chips.last().map(|c| c.0), Some(ChipKind::Add));

        let at = |expected: i32, what: &str| {
            let l = layout_of_host(&host);
            assert_eq!(l.scroll, expected, "{what}");
            assert_eq!(places(&l), chips, "{what}");
        };
        let max = top.max_scroll;
        let key = |op: InfoScroll| send(hwnd, NFPV_INFO_SCROLL, op.to_wparam());
        key(InfoScroll::LineUp);
        at(0, "already at the top");
        key(InfoScroll::LineDown);
        at(line_height(96).min(max), "one line");
        key(InfoScroll::PageDown);
        key(InfoScroll::PageDown);
        at(max, "the end");
        key(InfoScroll::PageUp);
        key(InfoScroll::PageUp);
        at(0, "back to the top");
        send(hwnd, WM_VSCROLL, SB_BOTTOM.0 as usize);
        at(max, "scroll bar to the end");
        send(hwnd, WM_VSCROLL, SB_THUMBTRACK.0 as usize | (3 << 16));
        at(3, "dragging the thumb");
        send(hwnd, WM_VSCROLL, SB_TOP.0 as usize);
        at(0, "scroll bar to the top");
        // The rest is about the wheel, which a Windows setting can turn off.
        if crate::presentation::components::preview_host::wheel_lines() == 0 {
            drop(host);
            let _ = unsafe { DestroyWindow(parent) };
            return;
        }
        for _ in 0..30 {
            send(hwnd, WM_MOUSEWHEEL, (-120i16 as u16 as usize) << 16);
        }
        at(max, "wheel down");
        for _ in 0..30 {
            send(hwnd, WM_MOUSEWHEEL, 120 << 16);
        }
        at(0, "wheel up");
        // A notch in small parts goes as far as a whole one (#3382, checked here since #3385).
        send(hwnd, WM_MOUSEWHEEL, (-120i16 as u16 as usize) << 16);
        let notch = layout_of_host(&host).scroll;
        send(hwnd, WM_MOUSEWHEEL, 120 << 16);
        for _ in 0..120 {
            send(hwnd, WM_MOUSEWHEEL, (-1i16 as u16 as usize) << 16);
        }
        at(notch, "small parts down");
        for _ in 0..120 {
            send(hwnd, WM_MOUSEWHEEL, 1 << 16);
        }
        at(0, "small parts up");
        // Over the scroll bar the wheel goes to the control, which hands it on to its parent.
        let bar = unsafe { (*host.state).info_scroll_bar }.expect("scroll bar");
        for _ in 0..30 {
            send(bar, WM_MOUSEWHEEL, (-120i16 as u16 as usize) << 16);
        }
        at(max, "wheel over the scroll bar");

        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// The position is kept for the same target, also when rows go away for a moment and come
    /// back, and returns to the top for another target and on a tab switch.
    #[test]
    fn the_scroll_survives_a_reread_and_resets_on_another_item() {
        use crate::presentation::components::preview_host::NFPV_INFO_SCROLL;
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let (parent, mut host) = details_host_with_two_tags();
        let hwnd = host.hwnd;
        host.update_dpi(96);
        resize(hwnd, 300, 335);
        fill_rows(&mut host, 20, 0);
        let down = || send(hwnd, NFPV_INFO_SCROLL, InfoScroll::PageDown.to_wparam());
        down();
        let moved = layout_of_host(&host).scroll;
        assert!(moved > 0);

        let kept = host.info_scroll();
        fill_rows(&mut host, 20, kept);
        assert_eq!(layout_of_host(&host).scroll, moved);
        let kept = host.info_scroll();
        fill_rows(&mut host, 6, kept);
        assert_eq!(layout_of_host(&host).scroll, 0, "everything fits");
        assert!(!bar_shown(&host));
        let kept = host.info_scroll();
        fill_rows(&mut host, 20, kept);
        assert_eq!(layout_of_host(&host).scroll, moved, "the rows came back");

        fill_rows(&mut host, 20, 0);
        assert_eq!(layout_of_host(&host).scroll, 0, "another target");
        down();
        host.set_tab(SidePaneTab::Preview);
        assert!(!bar_shown(&host), "no bar on the Preview tab");
        host.set_tab(SidePaneTab::Details);
        assert!(bar_shown(&host));
        assert_eq!(layout_of_host(&host).scroll, 0, "after a tab switch");

        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// The Preview tab never shows the scroll bar of the Details tab, also after a resize.
    #[test]
    fn the_preview_tab_has_no_info_scroll_bar() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let (parent, mut host) = details_host_with_two_tags();
        host.update_dpi(96);
        resize(host.hwnd, 300, 335);
        fill_rows(&mut host, 20, 0);
        host.set_tab(SidePaneTab::Preview);
        resize(host.hwnd, 300, 250);
        assert!(!bar_shown(&host));
        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// The count of "N more" is the tags without a chip.
    #[test]
    fn tags_without_a_chip_are_counted() {
        let a = area(200, chip_lines(96, 1));
        let chips = vec![(60, true); 10];
        let layout = tag_chip_layout(&a, 96, a.top, 0, &chips, 10);
        let shown = chip_stops(&layout).len() - 1;
        assert!(shown < 10);
        assert_eq!(hidden_tags(10, &layout), 10 - shown);
        assert_eq!(
            hidden_tags(0, &tag_chip_layout(&a, 96, a.top, 50, &[], 10)),
            0
        );
    }

    /// A host that shows tags (the 1st with a "×", the 2nd without) and a "+" on the Details tab,
    /// and its parent window. The palette is given directly so that it does not pick up the OS's
    /// high contrast.
    fn details_host_with_two_tags() -> (
        HWND,
        crate::presentation::components::preview_host::PreviewHost,
    ) {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::w;
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("message-only parent window");
        let mut host =
            crate::presentation::components::preview_host::PreviewHost::create(parent, TEST_COLORS)
                .expect("preview host");
        let tag = |id: &str, name: &str, removable: bool| InfoTag {
            id: id.into(),
            name: name.into(),
            color: None,
            removable,
        };
        host.set_info(
            Some(InfoView {
                title: "t".into(),
                rows: vec![],
                tags: Some(InfoTagSection {
                    heading: "Tags".into(),
                    none_label: "none".into(),
                    add_label: "+".into(),
                    more_label: |n| format!("{n} more"),
                    tags: vec![tag("a", "alpha", true), tag("b", "beta", false)],
                }),
            }),
            0,
        );
        host.set_tab(SidePaneTab::Details);
        (parent, host)
    }

    /// Resolving the selected stop. The "×" rectangle is attached only for the `Open(i)` of a
    /// removable tag.
    #[test]
    fn selected_chip_resolves_the_remove_half_only_for_removable_tags() {
        use crate::presentation::components::preview_host::{chip_key_state, selected_chip};
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        let (parent, mut host) = details_host_with_two_tags();
        let hwnd = host.hwnd;
        // The placement is measured from the client rectangle, so give it a real size.
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::MoveWindow(hwnd, 0, 0, 300, 600, false)
                .expect("resize");
        }
        let state = unsafe { &mut *host.state };
        for (focus, kind, remove, keys) in [
            (
                0,
                ChipKind::Open(0),
                Some(ChipKind::Remove(0)),
                (true, true),
            ),
            (1, ChipKind::Open(1), None, (true, false)),
            (2, ChipKind::Add, None, (true, false)),
        ] {
            state.chip_focus = focus;
            let (stop, rm) = unsafe { selected_chip(hwnd, state) }.expect("stop");
            assert_eq!(stop.kind, kind, "focus={focus}");
            assert_eq!(rm.map(|r| r.kind), remove, "focus={focus}");
            assert_eq!(
                unsafe { chip_key_state(hwnd, state) },
                keys,
                "focus={focus}"
            );
        }
        host.set_tab(SidePaneTab::Preview);
        let state = unsafe { &*host.state };
        assert_eq!(unsafe { chip_key_state(hwnd, state) }, (false, false));
        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// The pixels of the focus frame. With focus: the outer 2px of the selected chip is the `text`
    /// color, and it is **not drawn on other chips**. Without: the outer 1px is the `border` color
    /// and the 2nd px is not the `text` color (the thickness tells them apart).
    #[test]
    fn the_selected_chip_gets_a_two_pixel_text_colored_ring_only_while_focused() {
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, GetPixel,
        };
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        let colors = TEST_COLORS;
        let (parent, host) = details_host_with_two_tags();
        let client = client(300, 600);
        let state = unsafe { &mut *host.state };
        let layout = unsafe { chip_layout(host.hwnd, &client, state) }.expect("chip placement");
        let stops = chip_stops(&layout);
        assert_eq!(
            stops.iter().map(|c| c.kind).collect::<Vec<_>>(),
            [ChipKind::Open(0), ChipKind::Open(1), ChipKind::Add]
        );

        // For each stop: (the 1st px and 2nd px of the left edge, the 1st px and 2nd px of the top
        // edge).
        let mut pixels = |focus: usize, focused: bool| -> Vec<[COLORREF; 4]> {
            state.chip_focus = focus;
            unsafe {
                let screen = GetDC(None);
                let dc = CreateCompatibleDC(Some(screen));
                let bmp = CreateCompatibleBitmap(screen, 300, 600);
                let old = SelectObject(dc, HGDIOBJ(bmp.0));
                let bg = CreateSolidBrush(colors.bg);
                FillRect(dc, &client, bg);
                let _ = DeleteObject(HGDIOBJ(bg.0));
                draw_info(dc, &client, state, focused);
                let got = stops
                    .iter()
                    .map(|s| {
                        let (mid_x, mid_y) = center(&s.rect);
                        [
                            GetPixel(dc, s.rect.left, mid_y),
                            GetPixel(dc, s.rect.left + 1, mid_y),
                            GetPixel(dc, mid_x, s.rect.top),
                            GetPixel(dc, mid_x, s.rect.top + 1),
                        ]
                    })
                    .collect();
                SelectObject(dc, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(dc);
                ReleaseDC(None, screen);
                got
            }
        };
        for focus in [0, 1, 2] {
            let got = pixels(focus, true);
            for (i, px) in got.iter().enumerate() {
                if i == focus {
                    assert_eq!(
                        *px, [colors.text; 4],
                        "focus={focus}: the outer 2px of the selected chip is the text color"
                    );
                } else {
                    assert_eq!(
                        px[0], colors.border,
                        "focus={focus}: 1st px of the left edge of chip {i}"
                    );
                    assert_eq!(
                        px[2], colors.border,
                        "focus={focus}: 1st px of the top edge of chip {i}"
                    );
                    assert_ne!(
                        px[1], colors.text,
                        "focus={focus}: 2nd px of the left edge of chip {i}"
                    );
                    assert_ne!(
                        px[3], colors.text,
                        "focus={focus}: 2nd px of the top edge of chip {i}"
                    );
                }
            }
        }
        for (i, px) in pixels(1, false).iter().enumerate() {
            assert_eq!(
                px[0], colors.border,
                "no focus: 1st px of the left edge of chip {i}"
            );
            assert_eq!(
                px[2], colors.border,
                "no focus: 1st px of the top edge of chip {i}"
            );
            assert_ne!(
                px[1], colors.text,
                "no focus: 2nd px of the left edge of chip {i}"
            );
            assert_ne!(
                px[3], colors.text,
                "no focus: 2nd px of the top edge of chip {i}"
            );
        }
        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    #[test]
    fn a_pane_shorter_than_the_strip_never_inverts_the_body() {
        let c = client(320, 5);
        let body = body_client(&c, 96);
        assert!(body.top <= body.bottom);
        let strip = tab_strip_rect(&c, 96);
        assert!(strip.top <= strip.bottom);
    }
}
