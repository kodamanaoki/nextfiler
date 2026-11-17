//! The whole drawing of `ItemListView` (the header, rows, checkboxes, expand toggles and the
//! drop-target highlight).
//!
//! Starting from [`paint`], which is called from `WM_PAINT`, it draws the header → the rows → the
//! drop-target highlight, in that order, into an off-screen DC, and finally transfers the result
//! with `BitBlt` (double buffering). Colors are taken from the [`Palette`](super::Palette) held by
//! [`ViewState::palette`](super::ViewState), and the geometry follows [`Layouter`] and
//! [`LayoutMetrics`].
//!
//! The rectangle computation of the checkbox, [`checkbox_rect`], must be identical for drawing and
//! hit testing, so it is placed here and referenced from [`input`](super::input).

use super::*;
use crate::presentation::paint::fill_translucent;
use windows::Win32::Graphics::Gdi::{
    CreateRectRgn, DRAW_TEXT_FORMAT, ExtSelectClipRgn, GetUpdateRgn, HRGN, NULLREGION, RGN_AND,
    RectInRegion,
};

/// The set of colors of the selection / hover backplate (#682). It is shared by rows (Detail/Tree)
/// and cells (Grid).
///
/// The colors of the 3 states (normal / hover / selected / selected + hover) themselves stay as
/// #675 / #731 decided them. What this adds is the state "the hover is partway on", expressed by
/// interpolating between the ground and the hover color.
#[derive(Clone, Copy)]
struct BackplateColors {
    /// The face of a selected row.
    selected: COLORREF,
    /// The face of a selected row with the hover fully on.
    selected_hover: COLORREF,
    /// The face of an unselected row with the hover fully on.
    hover: COLORREF,
    /// Whether this is a high-contrast color scheme (#905). The hover of an unselected row is not
    /// filled but shown with a frame.
    high_contrast: bool,
}

impl BackplateColors {
    /// The color of the backplate with the hover strength `alpha` (0..=1) factored in. `None` means
    /// "do not fill".
    ///
    /// Both ends of `alpha` match the look from before #682 exactly (0 = before the hover, 1 =
    /// during the hover). The fade only fills in between and does not move the colors of the
    /// resting states.
    ///
    /// **`ground` (the ground visible when the hover is 0) is received per row.** For a row laid
    /// with a band by alternating row colors (#1430), the ground is the color of the band, so if
    /// the view-wide [`Palette::bg`] were the starting point, the band would vanish and jump to the
    /// ground color for the single frame at the start of the hover.
    ///
    /// [`Palette::bg`]: super::Palette
    fn fill(&self, selected: bool, alpha: f32, ground: COLORREF) -> Option<COLORREF> {
        if selected {
            // The selected face is filled even without a hover. The hover portion moves it toward
            // the darker face from there.
            return Some(motion::lerp_color(
                self.selected,
                self.selected_hover,
                alpha,
            ));
        }
        // In high contrast the hover of an unselected row is not filled (#905). When a face comes
        // over the row text, since the decorator (#887) may overwrite the color, there is no
        // guarantee that the foreground can be re-chosen to suit the face.
        if self.high_contrast || alpha <= 0.0 {
            return None;
        }
        Some(motion::lerp_color(ground, self.hover, alpha))
    }
}

/// The color of the bands of alternating row colors (#1430) if this view lays them; `None` means
/// it does not.
///
/// **This is the single gatekeeper of the display mode.** Bands are laid only in the Details
/// (List) display; in the grid the cells line up on a lattice, so there is no unit corresponding
/// to "every other row", and the tree is a place where the hierarchy is read through indentation
/// (bands on every other row would merely overlay stripes unrelated to the parent-child
/// relationship). File Pilot also applies it only to the list / column views and leaves out the
/// grid view.
///
/// `view_fill` is `None` when the setting is off and in high contrast, and that decision is held
/// by [`Theme::alternating_row_fill`](crate::presentation::theme::Theme::alternating_row_fill).
/// This looks only at the mode.
pub(super) fn view_stripe_color(mode: ViewMode, view_fill: Option<COLORREF>) -> Option<COLORREF> {
    if mode != ViewMode::List {
        return None;
    }
    view_fill
}

/// Whether row `index` is on the band side (#1430).
///
/// The parity is taken from the **visible index of the model**. The headings of the group display
/// (#880) do not exist in the visible index space, so the stripes continue unbroken across groups
/// (if they were recounted per group, the same color would appear in 2 rows above and below a
/// heading).
///
/// The **odd rows** (the 2nd row, the 4th row, …) are painted. Leaving the first row as the
/// ground makes the top of the list identical to when the setting is turned off.
pub(super) fn row_is_striped(index: usize) -> bool {
    index % 2 == 1
}

/// The strength of the hover on item `index` (#682).
///
/// The hover is not shown during a drag (#587: it would glow twice together with the drop-target
/// highlight).
fn hover_alpha(state: &ViewState, index: usize) -> f32 {
    if state.dnd.dragging {
        0.0
    } else {
        state.hover.fade.alpha(index)
    }
}

/// Draws the drop-target highlight of the internal D&D (#587). `Row` is the frame of a folder row /
/// node row, and `View` is the frame around the view (the row area).
fn draw_drop_highlight(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    width: i32,
    height: i32,
) {
    let color = state.palette.accent;
    let header_h = state.metrics.header_height;
    match state.dnd.drop_highlight {
        DropHighlight::None => {}
        DropHighlight::Row(index) => {
            // The frame of the drop target is taken from **the real geometry of that mode**. An
            // item of the grid (#535) is a cell, not a row, and the row model of `row_rect` (which
            // includes heading rows during the group display) does not give the right position. The
            // left and right of the frame are also the full width for a row and the width of that
            // cell for a cell (drawn at full width, even the neighboring items on the same cell row
            // would look like the drop target).
            let is_grid = state.mode == ViewMode::Grid;
            let rect = item_rect(state.mode, &state.layouter, index);
            if let Some(rect) = rect {
                let top = rect.y.max(header_h);
                let bottom = (rect.y + rect.height).min(height);
                let (left, right) = if is_grid {
                    (rect.x, rect.x + rect.width)
                } else {
                    (0, width)
                };
                if bottom > top {
                    draw_frame(
                        hdc,
                        RECT {
                            left,
                            top,
                            right,
                            bottom,
                        },
                        color,
                    );
                }
            }
        }
        DropHighlight::View => {
            draw_frame(
                hdc,
                RECT {
                    left: 0,
                    top: header_h,
                    right: width,
                    bottom: height,
                },
                color,
            );
        }
        DropHighlight::Insertion { row, below } => {
            // Drop between rows (sorting Pinned, #1899). It is a **line, not a frame**, because a
            // frame already has the meaning "into this row". A line cannot go outside the row's
            // height direction, so it is drawn across the boundary, shifted by 2px toward that
            // row's side (it does not depend on the redraw of the neighboring row).
            let Some(rect) = state.layouter.row_rect(row) else {
                return;
            };
            const THICKNESS: i32 = 2;
            let edge = if below { rect.y + rect.height } else { rect.y };
            let top = if below { edge - THICKNESS } else { edge };
            let top = top.max(header_h);
            let bottom = (top + THICKNESS).min(height);
            // Move the start of the line in to match the hierarchy of the insertion destination
            // (to show that it points at an order among tree siblings). Use the indent after the
            // cap (#1907) — with the plain `indent_x`, only the line would stick out to the right
            // of the name cell in a deep hierarchy.
            let left = row_name_cell_geometry(state, row).map_or(0, |g| g.indent);
            if bottom > top && width > left {
                unsafe {
                    let brush = CreateSolidBrush(color);
                    let _ = FillRect(
                        hdc,
                        &RECT {
                            left,
                            top,
                            right: width,
                            bottom,
                        },
                        brush,
                    );
                    let _ = DeleteObject(brush.into());
                }
            }
        }
    }
}

/// The shell's overlay index → the image index in the system image list (#898).
///
/// The shell keeps an overlay (the shortcut arrow, the sync status badge, etc.) as one image in
/// the same system image list as the icons. Its location can be looked up only through
/// [`IImageList::GetOverlayImage`], so the result of the COM call is remembered inside the UI
/// thread (the assignment of indexes is fixed on the shell side; a failure is also remembered as
/// `None`, so it is not retried at every draw).
fn overlay_image_index(overlay: u8) -> Option<i32> {
    use std::cell::RefCell;
    use std::collections::HashMap as StdHashMap;
    thread_local! {
        static CACHE: RefCell<StdHashMap<u8, Option<i32>>> = RefCell::new(StdHashMap::new());
    }
    if overlay == 0 {
        return None;
    }
    CACHE.with(|cache| {
        *cache
            .borrow_mut()
            .entry(overlay)
            .or_insert_with(|| query_overlay_image(overlay))
    })
}

/// The shell query that runs only once, on a cache miss of [`overlay_image_index`].
fn query_overlay_image(overlay: u8) -> Option<i32> {
    unsafe {
        let list: windows::Win32::UI::Controls::IImageList =
            windows::Win32::UI::Shell::SHGetImageList(windows::Win32::UI::Shell::SHIL_SMALL as i32)
                .ok()?;
        list.GetOverlayImage(overlay as i32)
            .ok()
            .filter(|&i| i >= 0)
    }
}

/// Finds the rectangle on which the shell's overlay (#898) is laid in the grid (#535).
///
/// `drawn` is the rectangle the picture actually occupies (a thumbnail keeps its aspect ratio and a
/// large icon takes 2/3 of the frame, so either can be smaller than the frame of the cell). The
/// overlay is placed at its **bottom left**, as a square half the length of the short side.
/// Overlaying the whole rectangle would make the arrow huge; the lower bound is `min_size` (one
/// small icon, the same as in the Details display) and the upper bound is the short side of
/// `drawn` (it must not stick out of the picture).
fn grid_overlay_rect(drawn: Rect, min_size: i32) -> Rect {
    let short = drawn.width.min(drawn.height);
    let size = (short / 2).max(min_size).min(short).max(1);
    Rect {
        x: drawn.x,
        y: drawn.y + drawn.height - size,
        width: size,
        height: size,
    }
}

/// Draws the shell-originated overlay (#898) over the frame `(x, y, w, h)`.
///
/// The overlay image is stored in the image list as a transparent image in which the design (the
/// arrow at the bottom left, etc.) is placed inside the same frame (16×16) as the base icon, so
/// **overlaying it as it is on the same rectangle as the base icon** is correct. When the frame is
/// large, as in the grid, the caller gives a smaller rectangle at the bottom left.
///
/// If `overlay` is 0 (the default), it returns immediately and matches the current drawing
/// exactly. Its display port is separate from the corner badges [`draw_overlays`] used by the
/// app's own status badges (#479), and drawing both does not collide.
fn draw_shell_overlay(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    image_list: HIMAGELIST,
    overlay: u8,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) {
    let Some(image) = overlay_image_index(overlay) else {
        return;
    };
    unsafe {
        // As with the base icon, the overlay also extracts a real HICON and draws it scaled with
        // `DrawIconEx` (the system image list depends on the system DPI and does not match the
        // window DPI).
        let icon = ImageList_GetIcon(image_list, image, ILD_TRANSPARENT);
        if icon.is_invalid() {
            return;
        }
        let _ = DrawIconEx(hdc, x, y, icon, w, h, 0, None, DI_NORMAL);
        let _ = DestroyIcon(icon);
    }
}

/// Draws the row overlays / badges (#887) at the corners of the icon frame `(ix, iy, iw, ih)`.
/// Common to List/Grid.
///
/// If `overlays` is empty (the default), it returns immediately and matches the current drawing
/// exactly. Status overlays (#479), tags (#1317) and folder comparison marks (#861) are displayed
/// merely by the [`RowDecorator`](crate::application::item_model::RowDecorator) pushing this
/// drawing list into [`ItemRoles::overlays`](crate::application::item_model::ItemRoles::overlays).
/// To add a new look, add a variant to [`OverlayKind`] and add one arm to the `match` below.
///
/// # When several land in the same corner (#1317)
///
/// A tag can be attached to one item any number of times, so the premise of one per corner is not
/// enough. Badges in the same corner are **overlapped with a slight offset each** (the same look
/// as Finder's list display). They are not all lined up sideways because the icon frame of the
/// Details display is only 16 logical px, and the second one would stick out into the neighboring
/// area.
///
/// **Only as many as fit in the icon frame are drawn.** The overflow is dropped silently, so the
/// full set of attached tags is covered by the "Tags" column and the info chip (#896) — the badge
/// takes care only of conveying that "something is attached" and the color of one main tag.
#[allow(clippy::too_many_arguments)]
fn draw_overlays(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    overlays: &[crate::application::item_model::RowOverlay],
    ix: i32,
    iy: i32,
    iw: i32,
    ih: i32,
    dpi: u32,
) {
    use crate::application::item_model::OverlayCorner;
    if overlays.is_empty() {
        return;
    }
    let icon = RECT {
        left: ix,
        top: iy,
        right: ix + iw,
        bottom: iy + ih,
    };
    for corner in [
        OverlayCorner::TopLeft,
        OverlayCorner::TopRight,
        OverlayCorner::BottomLeft,
        OverlayCorner::BottomRight,
    ] {
        let in_corner: Vec<_> = overlays.iter().filter(|ov| ov.corner == corner).collect();
        if in_corner.is_empty() {
            continue;
        }
        // Only as many as fit in the frame width. The first is the corner itself, so it is always
        // drawn.
        let fits = (iw / overlay_step(dpi) + 1).max(1) as usize;
        let drawn = in_corner.len().min(fits);
        // Draw from the back = the first badge comes to the front. The side that pushes them only
        // needs to push them in order of importance.
        for i in (0..drawn).rev() {
            let rect = overlay_badge_rect(corner, icon, i as i32, dpi);
            draw_overlay_badge(
                hdc,
                in_corner[i],
                rect.left,
                rect.top,
                rect.right - rect.left,
            );
        }
    }
}

/// The diameter of a corner badge (#887). 9px relative to 96 dpi, scaled by DPI, and at least 4px
/// even if the icon frame is small.
fn overlay_diameter(dpi: u32) -> i32 {
    (9 * dpi as i32 / 96).max(4)
}

/// The spacing when badges are overlapped in the same corner (#1317). At 1/3 of the diameter, even
/// 3 in a row take the diameter + 2 steps ≒ 15px and fit in the 16px frame.
fn overlay_step(dpi: u32) -> i32 {
    (overlay_diameter(dpi) / 3).max(2)
}

/// The rectangle of the `i`-th badge (#887) stacked in the corner `corner`. The icon frame is
/// `icon`.
///
/// The center of a badge is placed at **the corner of the icon frame itself** (the overlay style
/// of Explorer), so the rectangle sticks out of the frame by the radius. The offset of the
/// overlapping (#1317) goes inward, so the protrusion outward does not grow.
///
/// **The margin [`overlay_bleed`], with which the partial redraw (#1660) measures "may this item be
/// skipped", is derived from the same diameter as here.** If only one of them is moved, the badge
/// is dropped from the drawing in a frame that invalidated only the neighboring item.
fn overlay_badge_rect(
    corner: crate::application::item_model::OverlayCorner,
    icon: RECT,
    i: i32,
    dpi: u32,
) -> RECT {
    use crate::application::item_model::OverlayCorner;
    let diameter = overlay_diameter(dpi);
    let (cx, cy) = match corner {
        OverlayCorner::TopLeft => (icon.left, icon.top),
        OverlayCorner::TopRight => (icon.right, icon.top),
        OverlayCorner::BottomLeft => (icon.left, icon.bottom),
        OverlayCorner::BottomRight => (icon.right, icon.bottom),
    };
    // The direction of the offset depends on the side of the corner (for a right corner, inward =
    // to the left).
    let dx = match corner {
        OverlayCorner::TopLeft | OverlayCorner::BottomLeft => overlay_step(dpi),
        OverlayCorner::TopRight | OverlayCorner::BottomRight => -overlay_step(dpi),
    };
    let left = cx + dx * i - diameter / 2;
    let top = cy - diameter / 2;
    RECT {
        left,
        top,
        right: left + diameter,
        bottom: top + diameter,
    }
}

/// The width that is **drawn sticking out** beyond the rectangle of an item (row or cell) (#1660).
///
/// Only the corner badges (#887) stick out — their center is the corner of the icon frame, so they
/// go outside by the radius. Against a row height of 20, the icon is 16 (2 of margin above and
/// below), so even at 96 DPI they actually go outside the row. When the partial redraw skips "items
/// that do not touch the update rectangle", it judges with the rectangle with this margin added.
/// The 1px is for the outline of the badge.
fn overlay_bleed(dpi: u32) -> i32 {
    overlay_diameter(dpi) / 2 + 1
}

/// Draws one badge into the `diameter`-square frame starting at `(left, top)`.
fn draw_overlay_badge(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    overlay: &crate::application::item_model::RowOverlay,
    left: i32,
    top: i32,
    diameter: i32,
) {
    use crate::application::item_model::OverlayKind;
    match overlay.kind {
        OverlayKind::Dot { color } => unsafe {
            let brush = CreateSolidBrush(COLORREF(color));
            let old_brush = SelectObject(hdc, brush.into());
            // A 1px outline for visibility (so that it does not blend into the background or the
            // icon). For now it is fixed to white, independent of the theme (a neutral edge on the
            // premise that the contrast comes from the fill color). When badges are drawn
            // overlapped, this edge also serves as the boundary with the neighboring badge.
            let pen = CreatePen(PS_SOLID, 1, COLORREF(0x00FF_FFFF));
            let old_pen = SelectObject(hdc, pen.into());
            let _ = windows::Win32::Graphics::Gdi::Ellipse(
                hdc,
                left,
                top,
                left + diameter,
                top + diameter,
            );
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
            let _ = DeleteObject(pen.into());
            let _ = DeleteObject(brush.into());
        },
    }
}

/// Draws the selection rectangle of the rubber band (#838). A light accent fill + an opaque 1px
/// frame.
///
/// In high contrast no fill is shown, only the frame. Translucent compositing falls outside the
/// color conventions of HC (combinations of system colors), and the contrast with the background
/// is not guaranteed. It is the same style as showing the hover of an unselected row with a frame
/// rather than a fill (#905).
fn draw_rubber_band(hdc: windows::Win32::Graphics::Gdi::HDC, state: &ViewState) {
    let Some(band) = rubber_band::band_rect(state) else {
        return;
    };
    let rect = RECT {
        left: band.x,
        top: band.y,
        right: band.x + band.width,
        bottom: band.y + band.height,
    };
    if !state.palette.high_contrast {
        fill_translucent(hdc, rect, state.palette.accent, RUBBER_BAND_FILL_ALPHA);
    }
    unsafe {
        let brush = CreateSolidBrush(state.palette.accent);
        let _ = FrameRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// Draws a 2px-wide frame in `color` (`FrameRect` twice, the second one inward).
fn draw_frame(hdc: windows::Win32::Graphics::Gdi::HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let _ = FrameRect(hdc, &rect, brush);
        let inner = RECT {
            left: rect.left + 1,
            top: rect.top + 1,
            right: rect.right - 1,
            bottom: rect.bottom - 1,
        };
        let _ = FrameRect(hdc, &inner, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// The range drawn in this frame (#1660). It is `ps.rcPaint` intersected with the client
/// rectangle, and `None` if empty.
///
/// The 5 places of [`paint`] — the `FillRect` of the background / the clip of `mem_dc` / the
/// re-application after the row clip is released / the dimming / the final `BitBlt` — and the
/// gatekeeper that skips rows and cells ([`item_touches`]) all look at this one value.
///
/// **The invariant to keep is "the drawn range covers the update region"**, and `rcPaint` can
/// cover it because it is its bounding rectangle. If `FillRect`, the clip or [`item_touches`] is
/// made narrower than `rcPaint`, that part goes to the screen undrawn.
///
/// On the other hand, **narrowing the `BitBlt` is only for speed** and not needed for correctness.
/// The DC returned by `BeginPaint` is clipped to the update region, so even transferring the
/// uninitialized part of the back buffer in full does not show on screen (confirmed on a real
/// machine: even a build reverted to a full `BitBlt` showed not one pixel of difference in 13
/// side-by-side captures). It is still narrowed because that saves a transfer of several MB per
/// frame entirely.
fn dirty_rect(rc_paint: RECT, client: RECT) -> Option<RECT> {
    let rect = RECT {
        left: rc_paint.left.max(client.left),
        top: rc_paint.top.max(client.top),
        right: rc_paint.right.min(client.right),
        bottom: rc_paint.bottom.min(client.bottom),
    };
    (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}

/// Whether the rectangle `item` of an item touches the update rectangle `dirty` (#1660). `bleed`
/// is the margin for the part that is drawn sticking out of the item's rectangle
/// ([`overlay_bleed`]).
///
/// It looks at half-open intervals — merely meeting at an edge (the right edge of `item` == the
/// left edge of `dirty`) is "not touching".
fn touches(item: Rect, dirty: RECT, bleed: i32) -> bool {
    item.x - bleed < dirty.right
        && item.x + item.width + bleed > dirty.left
        && item.y - bleed < dirty.bottom
        && item.y + item.height + bleed > dirty.top
}

/// The range drawn in this frame (#1660 / #1695). A pair of the bounding rectangle and **the
/// actual update region**.
///
/// `ps.rcPaint` is merely the bounding rectangle of the update region. That was enough for frames
/// that invalidate only one place (the hover of #1660, the scroll band of #1661), but in **a frame
/// that invalidates two distant places** — the band exposed by scrolling (full width, thin) and the
/// cell whose selection changed (narrow, at a distant position) — the bounding rectangle swallows
/// everything between the two. In a measurement on the grid, the update for one keystroke had
/// swollen to 45 cells and 29ms (it should have been 3 cells).
///
/// So the decision to skip an item ([`PaintArea::touches`]) and the clip of the back buffer are
/// made with **the actual region**, and the bounding rectangle is used only for the purposes that
/// need the property "always covers the region" — the `FillRect` of the background and the final
/// `BitBlt`.
pub(super) struct PaintArea {
    /// The bounding rectangle of the update region (already trimmed to the client rectangle).
    bounds: RECT,
    /// The actual update region (client coordinates). If it cannot be obtained, it is `None` and
    /// treated the same as the bounding rectangle = it falls back to the behavior up to #1660 (it
    /// is the side that draws too much, so the display does not change).
    region: Option<HRGN>,
}

impl PaintArea {
    /// The bounding rectangle.
    fn bounds(&self) -> RECT {
        self.bounds
    }

    /// Whether the rectangle `item` of an item (with the margin `bleed`) touches the update region
    /// of this frame.
    ///
    /// It rules out with the bounding rectangle first and then asks the region (`RectInRegion` is
    /// costlier than a rectangle comparison, so the "out of range" case, which is the great
    /// majority, is rejected cheaply).
    fn touches(&self, item: Rect, bleed: i32) -> bool {
        if !touches(item, self.bounds, bleed) {
            return false;
        }
        let Some(region) = self.region else {
            return true;
        };
        let rect = RECT {
            left: item.x - bleed,
            top: item.y - bleed,
            right: item.x + item.width + bleed,
            bottom: item.y + item.height + bleed,
        };
        unsafe { RectInRegion(region, &rect).as_bool() }
    }

    /// Clips the back buffer `hdc` to the range of this frame.
    ///
    /// **After the clip is released, always re-apply it** (`SelectClipRgn(None)` removes even the
    /// clip of the update rectangle, #1660). It is called in 2 places, and both go through this
    /// function.
    fn clip(&self, hdc: windows::Win32::Graphics::Gdi::HDC) {
        unsafe {
            IntersectClipRect(
                hdc,
                self.bounds.left,
                self.bounds.top,
                self.bounds.right,
                self.bounds.bottom,
            );
            if let Some(region) = self.region {
                ExtSelectClipRgn(hdc, Some(region), RGN_AND);
            }
        }
    }
}

/// Whether the item at display order `index` is drawn in this frame (#1660).
///
/// **There is only this one gatekeeper.** Drawing goes over the same range twice, in the backplate
/// (GDI+ pass 1) and the content (GDI pass 2), so if the decision were written in 2 places, then
/// when only one of them slipped it would break in the form "the face shows but the text
/// disappears", and both checks would still pass green.
fn item_touches(state: &ViewState, index: usize, area: &PaintArea) -> bool {
    let rect = item_rect(state.mode, &state.layouter, index);
    let stripe = view_stripe_color(state.mode, state.alternating_fill);
    rect.is_some_and(|r| {
        area.touches(
            item_extent_rect(stripe, r, state.client_width),
            overlay_bleed(state.dpi),
        )
    })
}

/// The rectangle occupied by the item at display order `index` (`None` if out of range). **The
/// single place that decides row or cell by mode.**
///
/// **The grid has cells, not rows.** The row-based [`Layouter::row_rect`] keeps returning the
/// position of the row model without looking at the mode, and in the grid its width (= the total of
/// all column widths) is 0. On the painting side not a single cell is drawn, and on the
/// invalidating side `InvalidateRect` silently ignores an empty rectangle — neither raises an
/// error.
///
/// Routes that cross modes go through here (#1933) — the drawing-side gatekeeper [`item_touches`],
/// the drop-target frame [`draw_drop_highlight`], the `item_invalid_rect` passed to
/// `InvalidateRect`, and `accessible::item_rect` and the `Element::Row` of `uia` for the screen
/// reader. If the same branch is written again, they diverge in the form where the look of the list
/// is right but only the frame or the bounding rect points at a different place, and CI passes
/// green. `draw_rows` is called only from the Details (List) and the tree, so it reads
/// [`Layouter::row_rect`] directly.
///
/// [`Layouter::row_rect`]: crate::presentation::itemviews::layouter::Layouter::row_rect
pub(super) fn item_rect(mode: ViewMode, layouter: &Layouter, index: usize) -> Option<Rect> {
    if mode == ViewMode::Grid {
        layouter.cell_rect(index)
    } else {
        layouter.row_rect(index)
    }
}

/// The port that widens [`item_rect`] to **the width to paint, the width to judge and the width to
/// invalidate**. **The single place that aligns these 3.**
///
/// The band of alternating row colors (#1430) is laid across **the full client width**, so in that
/// case both the judgment and the invalidation are made at that width (the same as the group
/// heading measures with `state.client_width`). The width of [`Layouter::row_rect`] is only the
/// total width of the columns, and used as it is, **the row is skipped in a frame where only the
/// part to the right of the columns became the update rectangle, and the right side of the band
/// stays as the ground**.
///
/// **All 3 must go through it** — the painting (`draw_rows`), the gatekeeper of the partial redraw
/// ([`item_touches`]) and the rectangle passed to `InvalidateRect` (`item_invalid_rect`). If even
/// one is left out, it stops at the total column width only there. `InvalidateRect` silently
/// accepts both a narrow rectangle and an empty one, so the symptom is neither an error nor a
/// panic but the form "only the part to the right of the columns is quietly not updated" (#1933).
///
/// **It is widened only when a band is laid** (`stripe` is `Some`). In a frame where only the band
/// exposed to the right of the columns becomes the update rectangle (horizontal window enlargement
/// is this, since there is no `CS_HREDRAW`), sending every visible row through pass 1 and pass 2
/// even in a configuration that uses no band would pay 68 to 204µs per row (measured in #1651)
/// with nothing to draw there. With the opt-in default = off, both the geometry and the judgment
/// stay as before #1430.
///
/// The cells of the grid are not widened (this happens automatically because `view_stripe_color`
/// returns `None`). Cells line up with no gaps, so widening would drag the invalidation of one cell
/// into all the cells of that row (the point of #1660, "adding a margin brings even the
/// surrounding cells into scope", takes effect even more).
///
/// [`Layouter::row_rect`]: crate::presentation::itemviews::layouter::Layouter::row_rect
pub(super) fn item_extent_rect(stripe: Option<COLORREF>, rect: Rect, client_width: i32) -> Rect {
    if stripe.is_none() {
        return rect;
    }
    Rect {
        x: 0,
        width: client_width.max(rect.width),
        ..rect
    }
}

/// The situations excluded from the scroll that shifts existing pixels (#1661).
///
/// The criterion is **whether there is drawing fixed to client coordinates**; if there is, the
/// result of shifting the pixels would move even "what should stay in place". The values are taken
/// from `ViewState` in the single place [`ScrollGuards::of`], and the judgment is held by
/// [`scroll_shift`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ScrollGuards {
    /// A rubber band (#838) is in progress. The origin of the rectangle is in content coordinates
    /// and the current position is in client coordinates, so on scrolling **its very shape
    /// changes** (shifting the pixels does not fit).
    pub rubber_band: bool,
    /// An internal D&D (#587) is in progress, or a drop-target highlight is shown.
    /// [`DropHighlight::View`] is the frame around the view = a frame fixed to the client.
    pub dragging: bool,
    /// The `EDIT` of the inline rename (#899) is overlaid. It is a child window, so it does not
    /// move together with the pixels, and [`inline_edit::reposition`] moves it separately after
    /// the scroll.
    pub inline_edit: bool,
}

impl ScrollGuards {
    /// Takes the values from the current state of the view.
    pub(super) fn of(state: &ViewState) -> Self {
        Self {
            rubber_band: rubber_band::is_active(state),
            dragging: state.dnd.dragging
                || !matches!(state.dnd.drop_highlight, DropHighlight::None),
            inline_edit: inline_edit::is_editing(state),
        }
    }
}

/// The pixels moved by a scroll (#1661).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ScrollShift {
    /// The movement of the content (px). Downward is positive = the direction in which the content
    /// goes down by scrolling up.
    pub dy: i32,
    /// The range to shift. The header (#834) does not move, so it is only below it.
    pub area: RECT,
}

/// Whether, in a frame where the scroll position moved from `prev_offset` to `next_offset`, the
/// existing pixels can be shifted so that only the exposed band is redrawn (#1661). If `None`, the
/// whole surface is invalidated.
///
/// **The condition for skipping is placed in this one place only.** If the caller also wrote a
/// condition, the check would still pass green when one of them is dropped (the same reason as
/// `item_touches` of #1660).
///
/// It falls to `None` in 4 cases:
///
/// 1. any of [`ScrollGuards`] — there is drawing fixed to the client
/// 2. no movement (`dy == 0`) — `sync_scroll_pos` is also called from routes that accompany a
///    selection change, and leaves the redraw to the caller of this function. If nothing is
///    invalidated here, the selection is not shown
/// 3. there is no row area (only the header, or width 0)
/// 4. the movement is at least the height of the row area — not a single row of pixels remains, and
///    the `BitBlt` of `ScrollWindowEx` would be wasted
fn scroll_shift(
    prev_offset: i32,
    next_offset: i32,
    client: RECT,
    header_h: i32,
    guards: ScrollGuards,
) -> Option<ScrollShift> {
    if guards.rubber_band || guards.dragging || guards.inline_edit {
        return None;
    }
    let area = RECT {
        top: client.top.max(header_h),
        ..client
    };
    let height = area.bottom - area.top;
    if height <= 0 || area.right <= area.left {
        return None;
    }
    // The content moves in "the direction opposite to the one in which the scroll position grew".
    let dy = prev_offset - next_offset;
    (dy != 0 && dy.abs() < height).then_some(ScrollShift { dy, area })
}

/// Shifts the existing pixels in a scroll frame (#1661). Returns `true` if it could shift, and
/// `false` if a full redraw is needed.
///
/// `ScrollWindowEx` **shifts the pixels on screen directly and invalidates only the exposed band**
/// (it shifts the not-yet-drawn update region together, so the positions are right even if a wait
/// for an asynchronous icon to be reflected remains). `SW_ERASE` is not passed — `WM_ERASEBKGND`
/// is designed to return `1` and do nothing, and `paint` paints the background.
/// `SW_SCROLLCHILDREN` is not needed either (the only child is the `EDIT`, and in that case
/// [`ScrollGuards`] falls to the whole surface).
///
/// **It returns `true` only when there was an invalidated region.** `ERROR`(0) and `NULLREGION`(1)
/// mean "nobody repaints", so it falls to the caller's full invalidation — if only the pixels moved
/// and the update region is empty, the exposed band stays as the ground until something else
/// invalidates it. Even after the pixels have already been shifted, a full redraw makes everything
/// consistent.
pub(super) fn scroll_pixels(hwnd: HWND, state: &ViewState, prev_offset: i32) -> bool {
    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut client);
    }
    let Some(shift) = scroll_shift(
        prev_offset,
        state.layouter.scroll_offset(),
        client,
        state.metrics.header_height,
        ScrollGuards::of(state),
    ) else {
        return false;
    };
    let region = unsafe {
        ScrollWindowEx(
            hwnd,
            0,
            shift.dy,
            Some(&shift.area),
            Some(&shift.area),
            None,
            None,
            SW_INVALIDATE,
        )
    };
    let shifted = region > windows::Win32::Graphics::Gdi::NULLREGION.0;
    // The marks of the match markers (#2294) have positions that do not depend on the scroll
    // amount, yet `ScrollWindowEx` shifts the pixels of the band together. Only the original
    // position and the afterimage position are made to be redrawn (invalidating the whole band
    // would put every visible row into the update region, and the partial redraw of this function
    // would stop working throughout the search).
    if shifted {
        let markers = scroll_markers::marker_rects(hwnd, state, client);
        for r in scroll_markers::stale_after_shift(&markers, shift.dy, shift.area) {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), Some(&r), false);
            }
        }
    }
    shifted
}

/// The body of `WM_PAINT`. Draws the header and the visible rows with a double buffer.
pub(super) fn paint(hwnd: HWND, state: &ViewState) {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        let width = client.right;
        let height = client.bottom;

        // `BeginPaint` validates (= erases) the actual update region, so note it before that
        // (#1695).
        let region = CreateRectRgn(0, 0, 0, 0);
        // `NULLREGION`(1) / `ERROR`(0) mean "there is no usable region". In that case it falls to
        // the bounding rectangle.
        let has_region = GetUpdateRgn(hwnd, region, false).0 > NULLREGION.0;

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        // If the update rectangle is empty there is nothing to draw (only `EndPaint` is always
        // called).
        if let Some(bounds) = dirty_rect(ps.rcPaint, client) {
            let area = PaintArea {
                bounds,
                region: has_region.then_some(region),
            };
            paint_dirty(hwnd, state, hdc, &area, width, height);
        }
        let _ = EndPaint(hwnd, &ps);
        let _ = DeleteObject(region.into());
    }
}

/// Draws only the part of the update rectangle `dirty` into the back buffer and transfers only the
/// same range (#1660).
fn paint_dirty(
    hwnd: HWND,
    state: &ViewState,
    hdc: windows::Win32::Graphics::Gdi::HDC,
    area: &PaintArea,
    width: i32,
    height: i32,
) {
    let dirty = area.bounds();
    unsafe {
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, width.max(1), height.max(1));
        let old_bmp = SelectObject(mem_dc, bmp.into());
        // Of the whole back buffer, only the update region is touched from here on. The outside
        // remains uninitialized, so the transfer is limited to the bounding rectangle (the
        // `BitBlt` below).
        area.clip(mem_dc);

        // The background (only the part of the update rectangle).
        let bg_brush = CreateSolidBrush(state.palette.bg);
        FillRect(mem_dc, &dirty, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        let old_font = SelectObject(mem_dc, state.font.into());
        SetBkMode(mem_dc, BACKGROUND_MODE(TRANSPARENT.0));

        // Draw the header first (the tree / grid have no header, so it is omitted).
        if state.metrics.header_height > 0 {
            draw_header(mem_dc, state, width);
        }

        // Rows are drawn only below the header (clip). The clip is narrowed on top of the clip of
        // the update rectangle. The selection color changes with the presence of focus (an
        // inactive pane is grayed out = the same as the native LV).
        let has_focus = GetFocus() == hwnd;
        let header_h = state.metrics.header_height;
        IntersectClipRect(mem_dc, 0, header_h, width, height);
        // The grid (#535) branches to multi-column cell drawing. Everything else uses row-based
        // drawing.
        if state.mode == ViewMode::Grid {
            draw_grid(mem_dc, state, has_focus, area);
        } else {
            draw_rows(mem_dc, state, has_focus, area);
        }
        // When there is not a single row, draw "why it is empty" in the center (#897). It is drawn
        // inside the same clip as the rows so that it does not stick out into the header. If there
        // are rows, it returns early inside.
        placeholder::draw(mem_dc, state, width, height);
        // A 1px frame that outlines the EDIT of the inline rename (#899). No border is put on the
        // EDIT itself (a non-client border uses the OS default color and does not follow dark
        // mode). The frame is 1px outside the EDIT, so it remains without being cut off by
        // `WS_CLIPCHILDREN`. The placeholder appears only when there are 0 rows and the inline edit
        // only when there are rows, so the two never appear at the same time.
        if let Some(rect) = inline_edit::frame_rect(state) {
            draw_frame(mem_dc, rect, state.palette.accent);
        }
        // The selection rectangle of the rubber band (#838) is overlaid on the rows. It is drawn
        // inside the same clip as the rows so that it does not stick out into the header.
        draw_rubber_band(mem_dc, state);
        // Release the row clip. `SelectClipRgn(None)` **removes even the clip of the update
        // region**, so re-apply it before drawing on (#1660).
        SelectClipRgn(mem_dc, None);
        area.clip(mem_dc);

        // The drop-target highlight of the internal D&D (#587) (the row frame / the frame around
        // the view).
        draw_drop_highlight(mem_dc, state, width, height);

        // The match position markers of the incremental search (#2294). Overlaid on the band at the
        // right edge, above the rows and the drop frame. They also reach the right edge of the
        // column header, so they are drawn after the row clip is released.
        scroll_markers::draw(
            mem_dc,
            hwnd,
            state,
            RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
        );

        // The dimming of an inactive pane (#1429). A veil of the ground color is laid once over the
        // back buffer after the content has been drawn. Rather than factoring an opacity into the
        // text, icons, thumbnails and selection face individually, it is laid uniformly at the end
        // so that **the dimming need not be implemented for each kind of drawing** (an icon is an
        // already-baked `HICON` and a thumbnail an `HBITMAP`, and there is no port to swap the
        // color). The column header is excluded — a label is a part for reading "which column", and
        // even dimmed it does not convey which pane is the target of operations. In a view that is
        // not dimmed (the active side, high contrast), `alpha == 0` and `fill_translucent` returns
        // immediately.
        //
        // The range is **the update rectangle** (the veil is a uniform composite, so the result
        // does not change, and a partial-redraw frame no longer goes to allocate a DIB for the
        // whole surface). The header is excluded, so only that part is cut off.
        fill_translucent(
            mem_dc,
            RECT {
                top: dirty.top.max(header_h),
                ..dirty
            },
            state.palette.bg,
            state.inactive_dim,
        );

        let _ = BitBlt(
            hdc,
            dirty.left,
            dirty.top,
            dirty.right - dirty.left,
            dirty.bottom - dirty.top,
            Some(mem_dc),
            dirty.left,
            dirty.top,
            SRCCOPY,
        );

        SelectObject(mem_dc, old_font);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
    }
}

/// Draws the column header (the background, the labels and the separator lines).
fn draw_header(hdc: windows::Win32::Graphics::Gdi::HDC, state: &ViewState, width: i32) {
    unsafe {
        let header_h = state.metrics.header_height;
        let header_rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: header_h,
        };
        let bg = CreateSolidBrush(state.palette.header_bg);
        FillRect(hdc, &header_rect, bg);
        let _ = DeleteObject(bg.into());

        SetTextColor(hdc, state.palette.header_text);
        let grid = CreateSolidBrush(state.palette.grid);

        // The sorted column and its direction (#540 Phase 2). ▲/▼ is drawn on the matching column
        // header. Both the primary key and the secondary keys (#1462) are taken from the model's
        // actual sort specification (`sort_spec`). For a secondary-key column, an ordinal (2, 3) is
        // added to the left of the ▲/▼.
        // `column_for_sort_role` is `None` if there is no matching column (in that case no column
        // becomes active).
        let sort_spec = state.model.as_deref().map(|m| m.sort_spec());
        // The width reserved at the right edge for the indicator (triangle width + margin). The
        // active column draws its text narrowed by this much so that the text and the triangle do
        // not overlap even when right-aligned (the Size column). A secondary-key column adds the
        // width of the ordinal on top.
        let indicator_reserve = SORT_INDICATOR_WIDTH * state.dpi as i32 / 96;
        let ordinal_reserve = SORT_ORDINAL_WIDTH * state.dpi as i32 / 96;

        let mut x = 0;
        for (i, spec) in state.metrics.columns.iter().enumerate() {
            let label = state.headers.get(i).map(String::as_str).unwrap_or("");
            // Which key this column is (0 = primary key, 1.. = secondary keys) and the direction of
            // that key.
            let key_slot = sort_spec.and_then(|s| {
                s.keys().iter().enumerate().find_map(|(n, &(role, desc))| {
                    (columns::column_for_sort_role(role) == Some(spec.column)).then_some((n, desc))
                })
            });
            // The active column pulls the right edge of the text inward by the indicator (more for
            // a secondary key, by the ordinal).
            let text_right = match key_slot {
                Some((0, _)) => x + spec.width - CELL_PADDING - indicator_reserve,
                Some(_) => x + spec.width - CELL_PADDING - indicator_reserve - ordinal_reserve,
                None => x + spec.width - CELL_PADDING,
            };
            let cell = RECT {
                left: x + CELL_PADDING,
                top: 0,
                right: text_right,
                bottom: header_h,
            };
            draw_text(hdc, label, cell, spec.right_aligned);
            // For a sorted column, the ascending / descending indicator is drawn to the right of
            // the label.
            if let Some((n, descending)) = key_slot {
                draw_sort_indicator(hdc, x + spec.width, header_h, descending, state);
                if n > 0 {
                    // The ordinal goes to the left of the triangle, with a margin (2px at 96 DPI)
                    // in between. The left edge of the triangle is found with the same expression
                    // as `draw_sort_indicator` (the base width from `CELL_PADDING` before the
                    // separator). Working it backward from `indicator_reserve` would make the
                    // margin vary with DPI by the unscaled `CELL_PADDING`, and at 96 DPI the digit
                    // and the triangle would touch.
                    let scale = |v: i32| v * state.dpi as i32 / 96;
                    let triangle_left = x + spec.width - CELL_PADDING - scale(8);
                    let gap = scale(2);
                    let right = triangle_left - gap;
                    let rect = RECT {
                        left: right - (ordinal_reserve - gap),
                        top: 0,
                        right,
                        bottom: header_h,
                    };
                    draw_text(hdc, &(n + 1).to_string(), rect, true);
                }
            }
            // The vertical separator line at the right edge of the column.
            let sep = RECT {
                left: x + spec.width - 1,
                top: 0,
                right: x + spec.width,
                bottom: header_h,
            };
            FillRect(hdc, &sep, grid);
            x += spec.width;
        }

        // The boundary line at the bottom edge of the header.
        let bottom = RECT {
            left: 0,
            top: header_h - 1,
            right: width,
            bottom: header_h,
        };
        FillRect(hdc, &bottom, grid);
        let _ = DeleteObject(grid.into());
    }
}

/// Draws the triangle indicator for ascending (▲) / descending (▼) on the header of a sorted
/// column (#540 Phase 2). `col_right` is the right-edge x of that column (the separator line
/// position). The triangle is placed before the separator line, vertically centered.
fn draw_sort_indicator(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    col_right: i32,
    header_h: i32,
    descending: bool,
    state: &ViewState,
) {
    unsafe {
        let scale = |v: i32| v * state.dpi as i32 / 96;
        let half_w = scale(4); // half the width of the triangle
        let h = scale(4); // the height of the triangle
        // Fit it before the separator line at the right edge. The center x and the top and bottom
        // edges y.
        let cx = col_right - CELL_PADDING - half_w;
        let cy = header_h / 2;
        let (top, bottom) = (cy - h / 2, cy + h / 2);
        // Ascending ▲: the apex is at the top. Descending ▼: the apex is at the bottom.
        let pts = if descending {
            [
                POINT {
                    x: cx - half_w,
                    y: top,
                },
                POINT {
                    x: cx + half_w,
                    y: top,
                },
                POINT { x: cx, y: bottom },
            ]
        } else {
            [
                POINT { x: cx, y: top },
                POINT {
                    x: cx - half_w,
                    y: bottom,
                },
                POINT {
                    x: cx + half_w,
                    y: bottom,
                },
            ]
        };
        let brush = CreateSolidBrush(state.palette.header_text);
        let old_brush = SelectObject(hdc, brush.into());
        // The outline also gets the same color as the fill so that the 1px edge is not noticeable.
        let pen = CreatePen(PS_SOLID, 1, state.palette.header_text);
        let old_pen = SelectObject(hdc, pen.into());
        let _ = Polygon(hdc, &pts);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(pen.into());
    }
}

/// Draws the visible rows (the selection background, checkboxes, icons + the text of each column,
/// and the focus frame). From the model, only the visible rows are pulled with `data()`.
/// Draws the backplates of the rows (the fill, the accent indicator, the selection frame and the
/// focus frame) for all rows.
///
/// **The GDI+ drawing is confined to this function, and the pass is separated from the GDI
/// drawing.** While a GDI+ `Graphics` is attached to an HDC, GDI operations must not be made on
/// the same HDC (Microsoft's interoperability specification). Calling alternately for each row —
/// "background with GDI+ → text with GDI → next row's background with GDI+" — can, depending on the
/// environment, cause a broken drawing order or missing pieces. Here the `AaCanvas` is dropped
/// completely before [`draw_rows`] moves on to the text and icons.
///
/// By this, the focus frame is drawn **before** the text (it used to be after). The frame is the
/// outer 1px of the row and the text is at least `CELL_PADDING` inside, so they effectively do not
/// overlap and the look does not change. The stacking order among the frames (the focus frame wins
/// over the selection frame, #731) is kept within this function as before.
fn draw_row_backplates(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    has_focus: bool,
    first: usize,
    last: usize,
    area: &PaintArea,
) {
    // The colors of selection / hover: the list follows measurements of Explorer (light = a light
    // accent color / dark = an achromatic color, plus an accent 1px frame only for the active
    // selection), and the tree follows the subtle gray of WinUI NavigationView (the selection is
    // distinguished by the accent indicator). Without focus (an inactive pane), the selection is
    // drawn in a grayed-out color to distinguish it from the active one (#731).
    let is_tree = state.mode == ViewMode::Tree;
    let sel_bg = match (is_tree, has_focus) {
        (true, true) => state.palette.tree_sel_bg,
        (true, false) => state.palette.tree_sel_bg_inactive,
        (false, true) => state.palette.sel_bg,
        (false, false) => state.palette.sel_bg_inactive,
    };
    let hover_bg = if is_tree {
        state.palette.tree_sel_bg
    } else {
        state.palette.hover_bg
    };
    // The 3rd state when a selected row is hovered (#675). It is mapped symmetrically to the same 4
    // combinations as `sel_bg`. The hover is made to work in an inactive pane too (unselected rows
    // have hovered regardless of the pane's focus since #731, so if only selected rows were
    // unresponsive it would be a blind spot of the hover).
    let sel_hover_bg = match (is_tree, has_focus) {
        (true, true) => state.palette.tree_sel_hover_bg,
        (true, false) => state.palette.tree_sel_hover_bg_inactive,
        (false, true) => state.palette.sel_hover_bg,
        (false, false) => state.palette.sel_hover_bg_inactive,
    };
    let total_width = state.layouter.total_columns_width();
    let scale = |v: i32| (v * state.dpi as i32 / 96).max(1);
    // In high contrast the rounded corners are dropped (#905). Rounding is a decoration that blurs
    // the boundary between the face and the ground, and in a color scheme that must guarantee
    // contrast it is only a nuisance.
    let hc = state.palette.high_contrast;
    let backplate = BackplateColors {
        selected: sel_bg,
        selected_hover: sel_hover_bg,
        hover: hover_bg,
        high_contrast: hc,
    };
    let radius = if hc { 0 } else { scale(BACKPLATE_RADIUS) };
    let inset = scale(BACKPLATE_INSET);
    // While a group heading (#1292) has focus, the row frame is not drawn. Resolving it is a linear
    // scan that looks the group up again from the stable key, so it is looked up once, not per row.
    let header_has_focus = group_focus::focused(state).is_some();

    unsafe {
        // The rounded corners are drawn anti-aliased with GDI+ (#675). The GDI-side RoundRect /
        // CreateRoundRectRgn have no AA and show conspicuous steps, so they are not used. If the
        // GDI+ initialization has failed, it is `None`, and it falls back to a right-angled
        // `FillRect` so that the drawing itself does not break. Only one is created from the HDC
        // after the clip is set, and it is reused for all rows.
        let canvas = AaCanvas::new(hdc);
        // Brushes only for the fallback (GDI). They are not referenced when GDI+ is usable.
        let sel_stroke_brush = CreateSolidBrush(state.palette.sel_stroke);
        let focus_brush = CreateSolidBrush(state.palette.focus_stroke);
        let hover_brush = CreateSolidBrush(state.palette.hover_stroke);
        // The band of alternating row colors (#1430). `None` when the setting is off, in the grid
        // and in the tree.
        let stripe_color = view_stripe_color(state.mode, state.alternating_fill);

        for index in first..last {
            if !item_touches(state, index, area) {
                continue;
            }
            let Some(row_rect) = state.layouter.row_rect(index) else {
                continue;
            };
            let row_y = row_rect.y;
            let row_h = row_rect.height;
            let selected = state.selection.is_selected(index);

            // The band of alternating row colors (#1430). It is laid **before** the selection /
            // hover backplate, with neither rounded corners nor an inset. The band is "a ground
            // that follows the position of the row" and not a state display, so the state backplate
            // always sits on top of it (the priority of the overlap is in
            // `docs/dev/specs/ui/listview.md` §9).
            //
            // The width is the full client width. If it stopped at the total column width, then
            // when the columns do not reach the client width the stripes would be cut off in the
            // middle of the screen and a vertical seam would appear (the same reason the group
            // heading is drawn at full width). **The width is taken from the same
            // `item_extent_rect` as the hit test and the invalidation** — if the expressions were
            // separated, then when only one is changed, "the judgment picks it up but it is not
            // painted / it is painted but not picked up" or "only a rectangle narrower than the
            // painted width is invalidated" would slip through (#1933).
            //
            // The fill goes through `fill_backplate` with corner radius 0. **GDI is not called
            // directly inside this function** — GDI operations must not be mixed in while the
            // `AaCanvas` holds the HDC (this function's doc), and placing a raw `FillRect` would
            // swap the order with the GDI+ issue, so the band could appear over the selection face
            // or be chipped (environment-dependent; it does not show on the development machine).
            let stripe = stripe_color.filter(|_| row_is_striped(index));
            if let Some(color) = stripe {
                let band = item_extent_rect(stripe, row_rect, state.client_width);
                let band = RECT {
                    left: band.x,
                    top: band.y,
                    right: band.x + band.width,
                    bottom: band.y + band.height,
                };
                fill_backplate(hdc, canvas.as_ref(), band, 0, color);
            }

            // The selection / hover backplate (#675). An inset is taken at the left and right of
            // the row, and rounded corners make it "float inside the row". The top and bottom are
            // not inset and use the full row height (the row height is as low as 20px, and
            // shrinking the top and bottom as well would make the band thin and hard to read).
            let alpha = hover_alpha(state, index);
            let bg = RECT {
                left: inset,
                top: row_y,
                right: total_width - inset,
                bottom: row_y + row_h,
            };
            // The 3 states hover / selected / selected + hover (#675) are connected continuously by
            // the hover strength `alpha` (#682). Selection takes priority over the hover, and the
            // hover on a selection is a face one step darker. The starting point of the
            // interpolation is **this row's ground** — for a row laid with a band, the color of the
            // band.
            let ground = stripe.unwrap_or(state.palette.bg);
            if let Some(color) = backplate.fill(selected, alpha, ground) {
                fill_backplate(hdc, canvas.as_ref(), bg, radius, color);
            }
            if hc && alpha > 0.0 && !selected {
                frame_backplate(
                    hdc,
                    canvas.as_ref(),
                    bg,
                    radius,
                    state.palette.hover_stroke,
                    hover_brush,
                );
            }
            if selected {
                // For the list, following Explorer, the selection overlays an accent 1px frame only
                // when active; the tree (the navigation equivalent) has no frame and draws an
                // accent indicator at the left edge.
                if is_tree {
                    draw_selection_indicator(
                        hdc,
                        canvas.as_ref(),
                        row_y,
                        row_h,
                        state.dpi,
                        state.palette.accent,
                    );
                } else if has_focus {
                    frame_backplate(
                        hdc,
                        canvas.as_ref(),
                        bg,
                        radius,
                        state.palette.sel_stroke,
                        sel_stroke_brush,
                    );
                }
            }

            // The 1px solid frame of the keyboard-focus row (the current row) (light black / dark
            // #C3C3C3). It is drawn later onto the same rectangle as the selection frame, so the
            // focus frame wins when they overlap (the same compositing as Explorer, #731). It is
            // aligned with the same rounded corners and inset as the backplate (#675). As with the
            // native LV, it is drawn only when the view has focus. While a group heading has focus
            // it is not drawn (#1292) — drawing 2 frames would make "which one has the focus now"
            // unreadable from the screen.
            if has_focus && state.selection.current() == Some(index) && !header_has_focus {
                frame_backplate(
                    hdc,
                    canvas.as_ref(),
                    bg,
                    radius,
                    state.palette.focus_stroke,
                    focus_brush,
                );
            }
        }

        let _ = DeleteObject(sel_stroke_brush.into());
        let _ = DeleteObject(focus_brush.into());
        let _ = DeleteObject(hover_brush.into());
        // Here `canvas` is dropped, and the GDI+ Graphics is detached from the HDC. From here on,
        // drawing with GDI is allowed.
    }
}

/// Draws the group heading rows (#880). Only the visible headings are drawn, and it runs
/// independently of the drawing of the rows.
///
/// The look follows Explorer: the face of the row is not painted, and a heading is shown only by
/// "chevron + label + count" and a 1px separator line drawn at the bottom edge of the row. The
/// count shows the real count even while the group is folded (if it looked like 0 as a result of
/// folding, the group would be misread as empty).
fn draw_group_headers(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    has_focus: bool,
    area: &PaintArea,
) {
    let Some(model) = state.model.as_deref() else {
        return;
    };
    let spans = model.group_spans();
    let (first, last) = state.layouter.visible_group_range();
    if first >= last {
        return;
    }
    // The frame is drawn only while the heading has keyboard focus (#1292). As with the focus frame
    // of a row, it is not drawn when the view itself does not have focus.
    let focused_group = has_focus.then(|| group_focus::focused(state)).flatten();
    let scale = |v: i32| (v * state.dpi as i32 / 96).max(1);
    // The chevron fits in a square of the full row height (drawn the same way as the expand toggle
    // of the tree).
    let glyph_w = scale(CHECKBOX_SIZE) + 2 * CELL_PADDING;
    unsafe {
        let line_brush = CreateSolidBrush(state.palette.grid);
        let focus_brush = CreateSolidBrush(state.palette.focus_stroke);
        for g in first..last {
            let (Some(rect), Some(span)) = (state.layouter.header_rect(g), spans.get(g)) else {
                continue;
            };
            // A heading is drawn at **the full client width**, not the total column width (the
            // separator line and the focus frame), so whether it touches the update region is also
            // measured at that width (#1660). Unlike an item, nothing sticks out of its frame, so
            // the margin is 0.
            if !area.touches(
                Rect {
                    x: 0,
                    width: state.client_width,
                    ..rect
                },
                0,
            ) {
                continue;
            }
            let glyph = RECT {
                left: rect.x,
                top: rect.y,
                right: rect.x + glyph_w,
                bottom: rect.y + rect.height,
            };
            draw_expander(hdc, glyph, !span.collapsed, state.palette.text);

            let label = group_header_text(span);
            let mut buf: Vec<u16> = label.encode_utf16().collect();
            let mut text = RECT {
                left: glyph.right,
                top: rect.y,
                // Unlike a row, a heading is stretched to the full width (not cut at the total
                // column width). This keeps pace with the hit test (`hit_test_group_header`) not
                // looking at x.
                right: state.client_width - CELL_PADDING,
                bottom: rect.y + rect.height,
            };
            SetTextColor(hdc, state.palette.text);
            let _ = DrawTextW(
                hdc,
                &mut buf,
                &mut text,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );

            // A 1px separator line at the bottom edge of the row. It shows the break between groups
            // without painting a face.
            let line = RECT {
                left: rect.x,
                top: rect.y + rect.height - 1,
                right: state.client_width,
                bottom: rect.y + rect.height,
            };
            let _ = FillRect(hdc, &line, line_brush);

            // The keyboard focus frame (#1292). A heading does not paint a face, so it is a 1px
            // solid rectangle rather than a rounded backplate like a row's. It is drawn after the
            // separator line so that it wins the overlap.
            if focused_group == Some(g) {
                let frame = RECT {
                    left: rect.x,
                    top: rect.y,
                    right: state.client_width,
                    bottom: rect.y + rect.height,
                };
                let _ = FrameRect(hdc, &frame, focus_brush);
            }
        }
        let _ = DeleteObject(line_brush.into());
        let _ = DeleteObject(focus_brush.into());
    }
}

/// The override of the text color used for cells other than the Name column (`0x00BB_GGRR`).
/// `None` is the default color of the row.
///
/// Overrides exist only for the elapsed-time color of the Modified column (#1416) and the
/// elapsed-time color of the Created column (#1438). It is made **the only place that decides
/// which column uses which role** because adding `match` arms on the drawing side would let leaks
/// such as "bleeding into the neighboring column" slip through CI while it stays green.
///
/// The 2 date columns **share the color table of the bands but have separate roles**
/// (`modified_color` / `created_color`). It is normal for the modified and created bands to differ
/// in the same row, so handing one role to both columns would color even the other column when
/// only one is enabled in the settings.
///
/// The Name column is a separate route that uses `ItemRoles::text_color` (#865 / #1372 / #1438)
/// and does not pass here (only the Name column is entangled with the checkbox, the icon and the
/// inline rename, so the drawing itself is separate).
pub(super) fn cell_text_color(
    column: crate::presentation::itemviews::columns::ColumnId,
    roles: &crate::application::item_model::ItemRoles,
) -> Option<u32> {
    if column == columns::MODIFIED {
        return roles.modified_color;
    }
    if column == columns::CREATED {
        return roles.created_color;
    }
    None
}

fn draw_rows(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    has_focus: bool,
    area: &PaintArea,
) {
    let Some(model) = state.model.as_deref() else {
        return;
    };
    let (first, last) = state.layouter.visible_range();

    // Pass 1: finish drawing the backgrounds and frames with GDI+ (only the rows that touch the
    // update rectangle) (because they cannot be mixed with GDI).
    draw_row_backplates(hdc, state, has_focus, first, last, area);

    // The group headings (#880) are drawn with GDI only, so they come after the GDI+ backplate
    // drawing (pass 1).
    draw_group_headers(hdc, state, has_focus, area);

    // Pass 2: from here on, GDI only. Draws the checkboxes / expand toggles, icons and text.
    unsafe {
        // The drawing size is fixed to **the window DPI basis** (100% = 16px). The icons of the
        // system image list depend on the system DPI (e.g. 24px at 150%) and can mismatch the
        // window DPI, so a real HICON is extracted with `ImageList_GetIcon` and drawn scaled to
        // this frame size with `DrawIconEx`, which fits it in the row height and also prevents
        // overlap with the label. The dx/dy of `ImageList_DrawEx` take effect as the cut-out width
        // from the top left of the source and do not scale (the icon would be chipped when the DPI
        // mismatches), so it is not used.
        let icon_size = ICON_SIZE * state.dpi as i32 / 96;
        let (icon_w, icon_h) = (icon_size, icon_size);

        for index in first..last {
            // A row that does not touch the update rectangle is skipped before `data()` is pulled
            // (#1660).
            if !item_touches(state, index, area) {
                continue;
            }
            let Some(row_rect) = state.layouter.row_rect(index) else {
                continue;
            };
            let Some(roles) = model.data(index) else {
                continue;
            };
            let row_y = row_rect.y;
            let row_h = row_rect.height;

            // The row text color. Items being cut and hidden files (#872 / #865) are grayed out by
            // moving them 50% toward the background (in step with the translucent ghost of the
            // icon).
            //
            // A selected row defaults to `sel_text`. In light/dark it has the same value as `text`,
            // so the look does not change, and only in high contrast does it split into a color
            // readable on the selection face (`COLOR_HIGHLIGHT`) (#905).
            let default_text = if state.selection.is_selected(index) {
                state.palette.sel_text
            } else {
                state.palette.text
            };
            let dim = |color: COLORREF| {
                if roles.dimmed {
                    dim_toward(color, state.palette.bg)
                } else {
                    color
                }
            };
            // The `text_color` of the decorator (#887) (color coding by extension #865, the warning
            // for disguised names #1372, and color coding by attribute #1438) is applied to **the
            // Name column only**. Spreading it over the whole row would color even the size, type
            // and date, making the list hard to read. The 2 date columns have separate roles
            // (`modified_color` #1416 / `created_color` #1438), which [`cell_text_color`] looks up.
            // The dimmed display (`dimmed`), on the contrary, is the state of the row itself, so it
            // applies uniformly to all columns and the glyph.
            let name_text = dim(roles.text_color.map(COLORREF).unwrap_or(default_text));
            let cell_text = dim(default_text);
            SetTextColor(hdc, cell_text);

            let mut x = 0;
            for spec in &state.metrics.columns {
                if spec.column == columns::NAME {
                    // The head of the Name column: a checkbox for List, an expand toggle for Tree.
                    // The computation of the rectangle is shared with the inline rename (#899)
                    // (because the EDIT is overlaid at the same position).
                    let geom = name_cell_geometry(state, x, row_y, row_h, spec.width, roles.level);
                    let glyph = geom.glyph;
                    // Both the check mark and the expand toggle sit on the face of the row, so they
                    // are drawn in the same color as the row text (the ground changes on a selected
                    // row in high contrast, #905). The color by extension (#865) is a color applied
                    // to the name itself, so it is **not used** — a red checkbox would wrongly
                    // convey the state of the control.
                    if state.mode == ViewMode::Tree {
                        if roles.expandable {
                            draw_expander(hdc, glyph, roles.expanded, cell_text);
                        }
                    } else {
                        draw_checkbox(hdc, glyph, state.selection.is_checked(index), cell_text);
                    }
                    let (icon_x, icon_y) = (geom.icon_x, geom.icon_y);
                    // Extract a real HICON and draw it scaled to icon_w×icon_h (window DPI basis)
                    // with DrawIconEx. GDI's interpolation takes effect, and it fits without being
                    // chipped regardless of the source size. The resolved override is keyed by the
                    // stable ID (source index). Even if the display index shifts through a
                    // differential update, the icon of the right item is looked up (#548). The
                    // tree's stable_id default is the identity of the index and icon_overrides is
                    // empty, so it uses the placeholder (already folded into data()).
                    let icon_key = model.stable_id(index).unwrap_or(index);
                    let icon_ref = effective_icon(&state.icon_overrides, icon_key, roles.icon);
                    let icon = icon_handle(state, icon_ref, icon_w);
                    if !icon.is_invalid() {
                        // While being cut (#872), the icon is drawn as a translucent ghost (the
                        // background before drawing is noted and put back at 50% after drawing).
                        // The shell's overlay (#898) is part of the icon too, so it is overlaid
                        // within the same ghost section.
                        let ghost = if roles.dimmed {
                            dim_begin(hdc, icon_x, icon_y, icon_w, icon_h)
                        } else {
                            None
                        };
                        let _ = DrawIconEx(
                            hdc, icon_x, icon_y, icon, icon_w, icon_h, 0, None, DI_NORMAL,
                        );
                        // The shell's overlay is overlaid on the same frame as the base icon
                        // (#898).
                        draw_shell_overlay(
                            hdc,
                            state.image_list,
                            icon_ref.overlay,
                            icon_x,
                            icon_y,
                            icon_w,
                            icon_h,
                        );
                        if let Some(g) = ghost {
                            dim_end(hdc, g);
                        }
                        let _ = DestroyIcon(icon);
                    }
                    // Draw the row overlays / badges (#887) at the corners of the icon frame. The
                    // default is empty = the current drawing.
                    draw_overlays(
                        hdc,
                        &roles.overlays,
                        icon_x,
                        icon_y,
                        icon_w,
                        icon_h,
                        state.dpi,
                    );
                    // A row being edited in place (#899) is not drawn, because the EDIT displays
                    // the name.
                    if !inline_edit::is_editing_index(state, index) {
                        // Only the name is drawn in the color by extension (#865), and the color is
                        // put back to the default for the other columns. If the reset is forgotten,
                        // the following columns are colored too and "the Name column only" breaks.
                        SetTextColor(hdc, name_text);
                        draw_name_text(
                            hdc,
                            state,
                            &display_name(&roles),
                            &roles.name,
                            geom.text,
                            roles.is_dir,
                            name_text,
                            state.selection.is_checked(index),
                        );
                        SetTextColor(hdc, cell_text);
                    }
                } else {
                    let cell = RECT {
                        left: x + CELL_PADDING,
                        top: row_y,
                        right: x + spec.width - CELL_PADDING,
                        bottom: row_y + row_h,
                    };
                    // A cell that was merely restored from the persistent cache (#1415) and has not
                    // yet been re-measured on the spot is drawn faintly, moved toward the
                    // background (it may be combined with the dimmed display of a `dimmed` row).
                    let stale = super::is_cell_override_stale(
                        &state.cell_overrides,
                        model.stable_id(index),
                        spec.column,
                    );
                    // The 2 date columns are drawn in the elapsed-time color (#1416 / #1438). Which
                    // column uses which color is decided in one place by [`cell_text_color`], and
                    // here the color is merely set again for every cell (even if more colored
                    // columns are added, a defect of the form "forgot to reset and bled into the
                    // neighboring column" cannot be made).
                    SetTextColor(
                        hdc,
                        stale_cell_color(
                            match cell_text_color(spec.column, &roles) {
                                Some(color) => dim(COLORREF(color)),
                                None => cell_text,
                            },
                            state.palette.bg,
                            stale,
                        ),
                    );
                    // A column whose value is filled by asynchronous resolution (the "Status"
                    // column,
                    // #1105) is looked up from the resolved side table, anything else from the row
                    // data. The key is the same stable ID (source index) as the icon.
                    draw_text(
                        hdc,
                        &effective_cell_text(
                            &state.cell_overrides,
                            model.stable_id(index),
                            spec.column,
                            &roles,
                        ),
                        cell,
                        spec.right_aligned,
                    );
                }
                x += spec.width;
            }
        }
    }
}

// ============================================================
// Grid (large icon / thumbnail) drawing (#535)
// ============================================================

/// The body of the grid-mode drawing. Draws the selection background, the thumbnail / large icon
/// and the file name label of the visible cells.
fn draw_grid(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    has_focus: bool,
    area: &PaintArea,
) {
    let Some(model) = state.model.as_deref() else {
        return;
    };
    let (first, last) = state.layouter.visible_range();

    // Pass 1: finish drawing the selection / hover / focus backplates with GDI+ (they cannot be
    // mixed with GDI).
    draw_grid_backplates(hdc, state, has_focus, first, last, area);

    // The group headings (#1291) are drawn with GDI only, so they come after the GDI+ backplate
    // drawing (pass 1). They go through the same function as the Details display = the look of a
    // heading is the same regardless of the display mode.
    draw_group_headers(hdc, state, has_focus, area);

    // Pass 2: from here on, GDI. The thumbnails / large icons and the labels.
    for index in first..last {
        // A cell that does not touch the update rectangle is skipped before `data()` is pulled
        // (#1660). The real drawing of a label costs 68 to 204µs per cell (measured in #1651), so
        // whether a cell is let through here decides most of a frame.
        if !item_touches(state, index, area) {
            continue;
        }
        let Some(cell) = state.layouter.cell_rect(index) else {
            continue;
        };
        let Some(roles) = model.data(index) else {
            continue;
        };
        draw_grid_cell(hdc, state, index, &roles, cell);
    }
}

/// Draws the selection / hover / focus backplates (rounded corners) of the grid cells for all
/// visible cells. It uses the same colors as the list (the content pane).
fn draw_grid_backplates(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    has_focus: bool,
    first: usize,
    last: usize,
    area: &PaintArea,
) {
    let sel_bg = if has_focus {
        state.palette.sel_bg
    } else {
        state.palette.sel_bg_inactive
    };
    let sel_hover_bg = if has_focus {
        state.palette.sel_hover_bg
    } else {
        state.palette.sel_hover_bg_inactive
    };
    let scale = |v: i32| (v * state.dpi as i32 / 96).max(1);
    // Treated the same as rows: high contrast has no rounded corners, and the hover of an
    // unselected cell is a frame only (#905).
    let hc = state.palette.high_contrast;
    let backplate = BackplateColors {
        selected: sel_bg,
        selected_hover: sel_hover_bg,
        hover: state.palette.hover_bg,
        high_contrast: hc,
    };
    let radius = if hc { 0 } else { scale(BACKPLATE_RADIUS) };
    let inset = scale(BACKPLATE_INSET);
    // While a heading (#1291) has focus, the frame of a cell is not drawn. Drawing 2 frames would
    // make "which one has the focus now" unreadable from the screen (treated the same as the rows
    // of the Details display).
    let header_has_focus = group_focus::focused(state).is_some();

    unsafe {
        let canvas = AaCanvas::new(hdc);
        let sel_stroke_brush = CreateSolidBrush(state.palette.sel_stroke);
        let focus_brush = CreateSolidBrush(state.palette.focus_stroke);
        let hover_brush = CreateSolidBrush(state.palette.hover_stroke);

        for index in first..last {
            if !item_touches(state, index, area) {
                continue;
            }
            let Some(cell) = state.layouter.cell_rect(index) else {
                continue;
            };
            let selected = state.selection.is_selected(index);
            let alpha = hover_alpha(state, index);
            // The selection face is the rounded rectangle inset on all four sides from the whole
            // cell.
            let bg = RECT {
                left: cell.x + inset,
                top: cell.y + inset,
                right: cell.x + cell.width - inset,
                bottom: cell.y + cell.height - inset,
            };
            if let Some(color) = backplate.fill(selected, alpha, state.palette.bg) {
                fill_backplate(hdc, canvas.as_ref(), bg, radius, color);
            }
            if hc && alpha > 0.0 && !selected {
                frame_backplate(
                    hdc,
                    canvas.as_ref(),
                    bg,
                    radius,
                    state.palette.hover_stroke,
                    hover_brush,
                );
            }
            // The active selection gets an accent 1px frame (following Explorer, the same
            // compositing as #731).
            if selected && has_focus {
                frame_backplate(
                    hdc,
                    canvas.as_ref(),
                    bg,
                    radius,
                    state.palette.sel_stroke,
                    sel_stroke_brush,
                );
            }
            // The solid frame of the keyboard-focus cell.
            if has_focus && state.selection.current() == Some(index) && !header_has_focus {
                frame_backplate(
                    hdc,
                    canvas.as_ref(),
                    bg,
                    radius,
                    state.palette.focus_stroke,
                    focus_brush,
                );
            }
        }

        let _ = DeleteObject(sel_stroke_brush.into());
        let _ = DeleteObject(focus_brush.into());
        let _ = DeleteObject(hover_brush.into());
    }
}

/// Draws the thumbnail / large icon and the file name label of one cell.
fn draw_grid_cell(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    index: usize,
    roles: &crate::application::item_model::ItemRoles,
    cell: Rect,
) {
    let scale = |v: i32| v * state.dpi as i32 / 96;
    // The side of the frame changes with the icon size tier (#883). It looks at the same tier as
    // the cell geometry (`grid_metrics`).
    let thumb = scale(state.icon_size.thumb_px());
    let top_pad = scale(GRID_CELL_TOP_PADDING);

    // The thumbnail / icon frame (horizontally centered in the cell, aligned to the top).
    let box_x = cell.x + (cell.width - thumb) / 2;
    let box_y = cell.y + top_pad;

    // Look up the thumbnail HBITMAP from the view-side LRU by the stable ID key (drawing is a peek
    // that does not change the LRU order).
    let stable_id = state.model.as_deref().and_then(|m| m.stable_id(index));
    let thumb_raw = stable_id.and_then(|sid| state.thumbnails.peek_raw(sid));
    // The resolved override (stable ID key) takes priority, and otherwise the model's provisional
    // icon. Even while a thumbnail is shown, the shell's overlay (#898) is looked up from here.
    let icon_ref = match stable_id {
        Some(k) => effective_icon(&state.icon_overrides, k, roles.icon),
        None => roles.icon,
    };

    // While being cut (#872), the thumbnail / icon is drawn as a translucent ghost (the background
    // before drawing is noted and put back at 50% after drawing). Both thumbnails and large icons
    // are ghosted through the same route.
    let ghost = if roles.dimmed {
        dim_begin(hdc, box_x, box_y, thumb, thumb)
    } else {
        None
    };
    // Receive the rectangle the picture actually occupies. A thumbnail keeps its aspect ratio and a
    // large icon takes 2/3 of the frame, so either can be smaller than the frame; the position of
    // the overlay is based on **the real drawn rectangle, not the frame**.
    let drawn = if let Some(raw) = thumb_raw {
        blit_thumbnail(hdc, raw, box_x, box_y, thumb, thumb)
    } else {
        // Unresolved: draw the large icon (system / custom image list) scaled to the frame.
        draw_grid_placeholder_icon(hdc, state, icon_ref, box_x, box_y, thumb)
    };
    // Overlay the shell's overlay (#898) at the bottom left of the real drawn rectangle (the
    // computation of the rectangle is separated into a pure function).
    if let Some(r) = drawn {
        let ov = grid_overlay_rect(r, scale(ICON_SIZE));
        draw_shell_overlay(
            hdc,
            state.image_list,
            icon_ref.overlay,
            ov.x,
            ov.y,
            ov.width,
            ov.height,
        );
    }
    if let Some(g) = ghost {
        dim_end(hdc, g);
    }

    // Draw the row overlays / badges (#887) at the corners of the thumbnail / icon frame. The
    // default is empty = the current drawing.
    draw_overlays(hdc, &roles.overlays, box_x, box_y, thumb, thumb, state.dpi);

    // The file name label (at the bottom of the cell, centered, a single line, ellipsis at the
    // end). While being edited in place (#899) it is not drawn, because the EDIT displays the name.
    let label_rect = grid_label_rect(state, cell);
    if inline_edit::is_editing_index(state, index) {
        return;
    }
    unsafe {
        // Label color: the decorator's (#887) `text_color` if there is one, otherwise the default
        // palette. A selected cell defaults to `sel_text`, as rows do (#905). While being cut
        // (#872) it is grayed out by moving it 50% toward the background.
        let default_text = if state.selection.is_selected(index) {
            state.palette.sel_text
        } else {
            state.palette.text
        };
        let base_text = roles.text_color.map(COLORREF).unwrap_or(default_text);
        let label_color = if roles.dimmed {
            dim_toward(base_text, state.palette.bg)
        } else {
            base_text
        };
        SetTextColor(hdc, label_color);
        // Keep the extension by the same rule as the Name column (#1554). The rectangle is shared
        // with the `EDIT` of the inline rename (#899), so it is not moved; only the string is
        // fitted.
        let label = display_name(roles);
        let fitted = fit_name_cached(
            state,
            hdc,
            &label,
            label_rect.right - label_rect.left,
            roles.is_dir,
        );
        let text = fitted.as_deref().unwrap_or(&label);
        // The label is drawn with `DT_CENTER`, so the x of the match range is also found center
        // aligned.
        let highlight = search_highlight_x_range(
            hdc,
            state,
            &roles.name,
            text,
            label_rect,
            TextAlign::Center,
            state.selection.is_checked(index),
        );
        // The vertical range of the band is the label rectangle itself (#2329). The height of the
        // rectangle equals one line of the font chosen for drawing (`state.font`), and a
        // single-line label becomes a line box filling the rectangle regardless of the alignment,
        // so there is no need to go through the Name cell's `highlight_band_y` (going through it
        // would give the same value)
        // (`tests::a_grid_label_rect_is_one_line_box_of_the_drawn_font`).
        if let Some((x0, x1)) = highlight
            && !state.palette.high_contrast
        {
            fill_highlight_backplate(
                hdc,
                x0,
                x1,
                label_rect.top,
                label_rect.bottom,
                state.palette.search_match_fill,
            );
        }
        let mut r = label_rect;
        crate::presentation::text_draw::draw_text(hdc, text, &mut r, grid_label_format());
        if let Some((x0, x1)) = highlight
            && state.palette.high_contrast
        {
            draw_highlight_underline(hdc, x0, x1, label_rect.bottom, label_color);
        }
    }
}

/// Draws the large icon scaled to the frame as a placeholder when the thumbnail is unresolved
/// (#535). The caller decides which icon to look up (the resolved override or the model's
/// provisional icon) = it uses the same [`IconRef`] as the side that overlays the shell's overlay
/// (#898).
///
/// The return value is **the rectangle actually drawn** (smaller than the frame). The caller uses
/// it to overlay the shell's overlay at its bottom left. `None` if nothing could be drawn.
/// The `HICON` an [`IconRef`](crate::application::item_model::IconRef) points at, **owned by the
/// caller** (`DestroyIcon` after drawing); invalid if there is none.
///
/// Three bands: a remote (Drive API, #3067) slot is built by the shared cache at `px`, the size it
/// is drawn at, so a Google kind icon is decoded from its 256 px source instead of being stretched
/// from 16 px; `CUSTOM_ICON_BASE` and above is the view's own list of custom (SVG) icons; anything
/// else is the system image list (a copied snapshot is not used). The remote band lies above the
/// custom one, so it is checked first.
unsafe fn icon_handle(
    state: &ViewState,
    icon_ref: crate::application::item_model::IconRef,
    px: i32,
) -> HICON {
    if let Some(slot) = icon_ref.remote_slot() {
        return crate::infrastructure::google_drive_icons::shared()
            .icon_for(slot, px)
            .unwrap_or_default();
    }
    // SAFETY: both lists are live image lists of this view (the system one is shared, the custom
    // one is destroyed only on `WM_DESTROY`); `ImageList_GetIcon` returns a new icon.
    unsafe {
        if icon_ref.index >= CUSTOM_ICON_BASE {
            match state.custom_image_list {
                Some(list) => {
                    ImageList_GetIcon(list, icon_ref.index - CUSTOM_ICON_BASE, ILD_TRANSPARENT)
                }
                None => HICON::default(),
            }
        } else {
            ImageList_GetIcon(state.image_list, icon_ref.index, ILD_TRANSPARENT)
        }
    }
}

fn draw_grid_placeholder_icon(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    icon_ref: crate::application::item_model::IconRef,
    box_x: i32,
    box_y: i32,
    thumb: i32,
) -> Option<Rect> {
    unsafe {
        // Enlarging a small icon (equivalent to 16px) to a large frame looks coarse, but it is a
        // temporary display until the real thumbnail is resolved. It is centered slightly smaller
        // than the frame (2/3 of the frame) to keep its "icon-likeness".
        let draw = (thumb * 2 / 3).max(1);
        let icon = icon_handle(state, icon_ref, draw);
        if icon.is_invalid() {
            return None;
        }
        let dx = box_x + (thumb - draw) / 2;
        let dy = box_y + (thumb - draw) / 2;
        let _ = DrawIconEx(hdc, dx, dy, icon, draw, draw, 0, None, DI_NORMAL);
        let _ = DestroyIcon(icon);
        Some(Rect {
            x: dx,
            y: dy,
            width: draw,
            height: draw,
        })
    }
}

/// Draws the thumbnail `HBITMAP` (a raw handle value) centered in the frame `(bx, by, bw, bh)`,
/// keeping the aspect ratio. The compositing (`AlphaBlend` for 32bpp, `StretchBlt` otherwise) is
/// left to [`paint::blit_bitmap`].
///
/// The return value is **the rectangle actually drawn** (a side may be smaller than the frame
/// because the aspect ratio is kept). The caller uses it to overlay the shell's overlay (#898) at
/// its bottom left. `None` if nothing could be drawn.
///
/// [`paint::blit_bitmap`]: crate::presentation::paint::blit_bitmap
fn blit_thumbnail(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    raw: isize,
    bx: i32,
    by: i32,
    bw: i32,
    bh: i32,
) -> Option<Rect> {
    let (sw, sh) = crate::presentation::paint::bitmap_size(raw)?;
    // Keep the aspect ratio and fit it to **the full frame after DPI scaling** (#535 P2). The frame
    // grows following the DPI, but the resolver's generation request is fixed at 96px
    // (`DEFAULT_THUMBNAIL_SIZE`), so if enlargement were forbidden here, then at 200% DPI and the
    // like only the real thumbnail would be half the size of the frame, out of line with the
    // placeholder / label. To fit the frame it scales in both directions (at high DPI the
    // enlargement of the 96px source image looks a little soft, but the DPI support on the
    // generation side is the domain of #534).
    let scale = f32::min(bw as f32 / sw as f32, bh as f32 / sh as f32);
    let dw = ((sw as f32 * scale).round() as i32).max(1);
    let dh = ((sh as f32 * scale).round() as i32).max(1);
    let dx = bx + (bw - dw) / 2;
    let dy = by + (bh - dh) / 2;
    let dst = RECT {
        left: dx,
        top: dy,
        right: dx + dw,
        bottom: dy + dh,
    };
    crate::presentation::paint::blit_bitmap(hdc, raw, dst).then_some(Rect {
        x: dx,
        y: dy,
        width: dw,
        height: dh,
    })
}

/// The background noted by the first stage of the two-stage (before / after drawing) helper used
/// for the ghosting of the dimmed display of cut items (#872).
///
/// The background before the icon / thumbnail is drawn (including the selection backplate) is
/// captured into a memory DC, and after the content is drawn it is put back by [`dim_end`] with a
/// constant alpha of 50%. The result is "the icon is 50% opaque against the real background" = a
/// ghost equivalent to Explorer's `LVIS_CUT`, which blends in correctly regardless of the selection
/// state of the row.
struct DimGhost {
    mem: windows::Win32::Graphics::Gdi::HDC,
    bmp: windows::Win32::Graphics::Gdi::HBITMAP,
    old: windows::Win32::Graphics::Gdi::HGDIOBJ,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// Notes the current background of the rectangle `(x,y,w,h)` into a memory DC (#872). `None` on
/// failure (= falls back to normal drawing without a ghost). After drawing the content, the caller
/// must always call [`dim_end`].
fn dim_begin(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Option<DimGhost> {
    unsafe {
        let mem = CreateCompatibleDC(Some(hdc));
        if mem.is_invalid() {
            return None;
        }
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem);
            return None;
        }
        let old = SelectObject(mem, bmp.into());
        let _ = BitBlt(mem, 0, 0, w, h, Some(hdc), x, y, SRCCOPY);
        Some(DimGhost {
            mem,
            bmp,
            old,
            x,
            y,
            w,
            h,
        })
    }
}

/// Puts the noted background back at 50% to complete the ghosting, and releases the memory DC
/// (#872).
fn dim_end(hdc: windows::Win32::Graphics::Gdi::HDC, g: DimGhost) {
    unsafe {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 128,
            AlphaFormat: 0,
        };
        let _ = AlphaBlend(hdc, g.x, g.y, g.w, g.h, g.mem, 0, 0, g.w, g.h, blend);
        SelectObject(g.mem, g.old);
        let _ = DeleteObject(g.bmp.into());
        let _ = DeleteDC(g.mem);
    }
}

/// The label color of the dimmed display of cut items (#872): weakens `color` by moving it 50%
/// toward the background `bg` (grayed out).
fn dim_toward(color: COLORREF, bg: COLORREF) -> COLORREF {
    let (c, b) = (color.0, bg.0);
    let mix = |shift: u32| (((c >> shift) & 0xFF) + ((b >> shift) & 0xFF)) / 2;
    COLORREF(mix(0) | (mix(8) << 8) | (mix(16) << 16))
}

/// The text color of a cell that was merely restored from the persistent cache (#1415). If it is
/// not `stale`, `base` is returned as it is — **the color of a cell that is not stale or of
/// another column must not be changed** (the caller judges per column with
/// `is_cell_override_stale` before passing it).
fn stale_cell_color(base: COLORREF, bg: COLORREF, stale: bool) -> COLORREF {
    if stale { dim_toward(base, bg) } else { base }
}

/// The fill of the rounded backplate (#675). If there is a `canvas`, it is drawn anti-aliased with
/// GDI+, and otherwise it falls back to a right-angled `FillRect`.
fn fill_backplate(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    canvas: Option<&AaCanvas>,
    rect: RECT,
    radius: i32,
    color: COLORREF,
) {
    match canvas {
        Some(c) => c.fill_round_rect(rect, radius, color),
        None => unsafe {
            let brush = CreateSolidBrush(color);
            FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush.into());
        },
    }
}

/// The 1px frame of the rounded backplate (#675). On fallback, a right-angled `FrameRect`.
/// `fallback_brush` is owned and released by the caller.
fn frame_backplate(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    canvas: Option<&AaCanvas>,
    rect: RECT,
    radius: i32,
    color: COLORREF,
    fallback_brush: windows::Win32::Graphics::Gdi::HBRUSH,
) {
    match canvas {
        Some(c) => c.frame_round_rect(rect, radius, color, 1.0),
        None => unsafe {
            let _ = FrameRect(hdc, &rect, fallback_brush);
        },
    }
}

/// The breakdown rectangles of the Name column. The single source of computation so that the
/// drawing of a row and the inline rename (#899) use **the same geometry**. The Name column lines
/// up "checkbox (an expand toggle for the tree) → icon → text", in that order.
pub(super) struct NameCellGeometry {
    /// The indent of the tree (px). The value after the cap (#1907), used so that the hit test and
    /// the drop position line point at the same position as the drawing.
    pub indent: i32,
    /// The glyph rectangle of the checkbox / expand toggle.
    pub glyph: RECT,
    /// The top left of the icon. The size is [`icon_extent`].
    pub icon_x: i32,
    pub icon_y: i32,
    /// The rectangle of the name text.
    pub text: RECT,
}

/// The text width that must always remain in the Name cell (relative to 96 DPI, #1907).
///
/// The indent of the tree grows in proportion to the hierarchy, while the right edge of the Name
/// column stops at the client width (the tree has no horizontal scroll — [`sync_tree_column_width`]
/// puts in `col_width = client_width`). Without a cap, the remaining width drops to 0 or below, and
/// [`draw_name_text`] aborts the drawing itself on `right <= left`, so **neither the name label nor
/// the `EDIT` of the inline rename shows even 1px**. In a measurement at 144 DPI and a tree width
/// of 318px, level 10 showed only "…" and level 11 and beyond showed nothing at all.
///
/// The value borrows the smallest column width that can be made by dragging a column
/// ([`COL_MIN_WIDTH`]). Since a lower bound of the same order, "do not make a cell narrower than
/// this", already exists, one more constant is not added — and no more meaning than that is given.
/// **The `COL_MIN_WIDTH` side is the lower bound of the whole column, and this one is the lower
/// bound of the text rectangle.** The lower-bound width of the Name column is derived from these
/// two by [`name_col_min_width`] (#1911).
///
/// [`sync_tree_column_width`]: super::sync_tree_column_width
const NAME_MIN_TEXT_WIDTH: i32 = COL_MIN_WIDTH;

/// The side of the icon (window DPI basis; [`ICON_SIZE`] at 100%).
pub(super) fn icon_extent(dpi: u32) -> i32 {
    ICON_SIZE * dpi as i32 / 96
}

/// The left offset of the Name cell "other than the indent" (margin + glyph + margin + icon +
/// margin). 41 at 96 DPI and 55 at 144 DPI (the latter half of the measured formula
/// `text.left = 24*level + 55` of #1907).
fn name_cell_fixed_width(dpi: u32) -> i32 {
    let checkbox = (CHECKBOX_SIZE * dpi as i32 / 96).max(1);
    CELL_PADDING + checkbox + CELL_PADDING + icon_extent(dpi) + CELL_PADDING
}

/// The upper limit of the indent (px). It is capped at the position that leaves `min_text` for the
/// name text (#1907).
///
/// `fixed` is [`name_cell_fixed_width`] and `col_width` is the width of the Name column. When the
/// column is narrower than the sum of those three, it is 0 = no indent is applied (it must not
/// stick out to the left with a negative indent).
fn max_name_indent(col_width: i32, fixed: i32, min_text: i32) -> i32 {
    (col_width - CELL_PADDING - fixed - min_text).max(0)
}

/// The lower-bound width to which the Name column can be shrunk (device px, #1911). It is the very
/// boundary at which [`max_name_indent`] returns 0, and at exactly this width the indent is 0 and
/// the text width = `min_text`.
///
/// The left edge of the Name cell starts **inward by the checkbox and the icon**, so applying the
/// same [`COL_MIN_WIDTH`] as a column whose text starts at the left edge inverts the rectangle. In
/// a measurement at 96 DPI and a column width of 40, `text = [41, 36)` = width −5, the name label
/// did not show even 1px (`draw_name_text` aborts on `right <= left`), and the `EDIT` of the
/// inline rename was created with **width 0** (−1 was passed to `CreateWindowExW`). At 144 DPI the
/// lower bound becomes 60px, so it does not invert, but with a text width of 1px and an `EDIT`
/// width of 7px it is unreadable all the same.
///
/// Only [`col_min_width`](super::col_min_width) calls it — the lower bounds of the 3 routes that
/// put in a column width are gathered into that one place.
pub(super) fn name_col_min_width(dpi: u32) -> i32 {
    let min_text = NAME_MIN_TEXT_WIDTH * dpi as i32 / 96;
    CELL_PADDING + name_cell_fixed_width(dpi) + min_text
}

/// The right edge of the name text rectangle. Even when the column is narrower than
/// [`name_col_min_width`], **no inverted rectangle is handed out** (#1911).
///
/// One route remains where the column width cannot be held at the lower bound — the tree has no
/// horizontal scroll and [`sync_tree_column_width`](super::sync_tree_column_width) puts in
/// `col_width = client_width`, so it cannot be stopped from the column-width side. **Whether it
/// actually reaches inversion there has not been measured** (it depends on the combination of the
/// window width and the preview width). What this guarantees is not reachability but only that "no
/// inverted rectangle is returned however it is called", and the collapsed side becomes a
/// rectangle of width 0 — [`draw_name_text`] aborts the drawing, and the `EDIT` of
/// `inline_edit::edit_rect` becomes **`2 * EDIT_PAD_X`** (4px at 96 DPI). It is unreadable, but a
/// negative width is not passed to `CreateWindowExW`.
fn name_text_right(col_x: i32, col_width: i32, text_left: i32) -> i32 {
    (col_x + col_width - CELL_PADDING).max(text_left)
}

/// The indent (px) the Name cell actually uses. The only route that [`name_cell_geometry`] goes
/// through, and **this is also where the tests hit** — `ViewState` can be assembled only through a
/// route that creates an hwnd, so the geometry itself cannot be called from a unit test. A
/// mutation that removes the cap is caught here.
fn name_cell_indent(dpi: u32, col_width: i32, raw_indent: i32) -> i32 {
    let min_text = NAME_MIN_TEXT_WIDTH * dpi as i32 / 96;
    raw_indent.min(max_name_indent(
        col_width,
        name_cell_fixed_width(dpi),
        min_text,
    ))
}

/// Finds the breakdown rectangles of the Name column (`col_x` is the left edge, width
/// `col_width`). `level` is the number of indent steps of the tree.
///
/// The indent is capped by [`name_cell_indent`] (#1907). At a depth where the cap applies, the
/// steps of the hierarchy become unreadable, but without the cap **both the name and the expand
/// toggle would be off the screen** (measured), so looking shallower is taken over being invisible.
pub(super) fn name_cell_geometry(
    state: &ViewState,
    col_x: i32,
    row_y: i32,
    row_h: i32,
    col_width: i32,
    level: u16,
) -> NameCellGeometry {
    let icon = icon_extent(state.dpi);
    let fixed = name_cell_fixed_width(state.dpi);
    let indent = name_cell_indent(state.dpi, col_width, state.layouter.indent_x(level));
    let glyph = checkbox_rect(state, col_x, row_y, row_h, indent);
    let icon_x = glyph.right + CELL_PADDING;
    let icon_y = row_y + (row_h - icon) / 2;
    let text_left = icon_x + icon + CELL_PADDING;
    let text = RECT {
        left: text_left,
        top: row_y,
        right: name_text_right(col_x, col_width, text_left),
        bottom: row_y + row_h,
    };
    // `fixed` is the value with the accumulation above folded. If only one of them is moved, the
    // position of the cap quietly shifts.
    debug_assert_eq!(
        text.left - col_x - indent,
        fixed,
        "name_cell_fixed_width disagrees with the accumulation"
    );
    NameCellGeometry {
        indent,
        glyph,
        icon_x,
        icon_y,
        text,
    }
}

/// Resolves the Name cell geometry of row `index` from the view. The entry point so that the hit
/// test ([`super::input`]) and the drop position line use **the same rectangle as the drawing**.
/// The cap of the indent (#1907) depends on the column width, so leaving a route that looks up
/// [`Layouter::indent_x`] directly from `level` would drift from the drawing.
///
/// The Name column is placed first in canonical order (guaranteed by the metrics construction of
/// `item_list_view` and pinned by its test), so `col_x = 0`.
///
/// [`Layouter::indent_x`]: super::super::layouter::Layouter::indent_x
pub(super) fn row_name_cell_geometry(state: &ViewState, index: usize) -> Option<NameCellGeometry> {
    let row = state.layouter.row_rect(index)?;
    let col = state.metrics.columns.first()?;
    debug_assert_eq!(
        col.column,
        columns::NAME,
        "the Name column is first in canonical order"
    );
    let level = state
        .model
        .as_deref()
        .and_then(|m| m.data(index))
        .map_or(0, |r| r.level);
    Some(name_cell_geometry(
        state, 0, row.y, row.height, col.width, level,
    ))
}

/// The `DT_*` that draws a grid label (#1624). It is **a single line**, centered, and overflow
/// falls to an end ellipsis.
///
/// Wrapping (`DT_WORDBREAK`) is not used because the label frame is one line of the font — or
/// rather the other way around: one line was decided because wrapping gains nothing:
/// `DT_WORDBREAK` wraps **only at whitespace and Japanese**, and a long name delimited by
/// `_`/`-`/`.`/camel case does not wrap and sticks out sideways (measured). Aligning it with the
/// same "one line + a middle ellipsis that keeps the extension (#1554)" as the Name column (#1470)
/// makes the same rule apply to every name.
///
/// The test (`tests::a_grid_label_is_drawn_on_a_single_line`) measures with **the same function**,
/// so putting `DT_WORDBREAK` back here shows up in the check as not fitting the frame.
fn grid_label_format() -> DRAW_TEXT_FORMAT {
    DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX
}

/// The file name label rectangle of a grid cell (#535). As with rows, it is shared by the drawing
/// and the inline rename (#899).
///
/// The height is one line of the measured font (#1624). The cell height
/// ([`IconSize::cell_height_px`]) is derived from the same value, so **when the frame is widened or
/// narrowed, only one of them does not move**.
pub(super) fn grid_label_rect(state: &ViewState, cell: Rect) -> RECT {
    let scale = |v: i32| v * state.dpi as i32 / 96;
    let thumb = scale(state.icon_size.thumb_px());
    let pad = scale(CELL_PADDING);
    let top = cell.y + scale(GRID_CELL_TOP_PADDING) + thumb + scale(GRID_THUMB_LABEL_GAP);
    RECT {
        left: cell.x + pad,
        top,
        right: cell.x + cell.width - pad,
        bottom: top + state.label.line_height().max(1),
    }
}

/// The rectangle of the checkbox glyph in the Name column. `col_x` is the left-edge x of the Name
/// column.
pub(super) fn checkbox_rect(
    state: &ViewState,
    col_x: i32,
    row_y: i32,
    row_h: i32,
    indent: i32,
) -> RECT {
    let size = (CHECKBOX_SIZE * state.dpi as i32 / 96).max(1);
    let left = col_x + CELL_PADDING + indent;
    let top = row_y + (row_h - size) / 2;
    RECT {
        left,
        top,
        right: left + size,
        bottom: top + size,
    }
}

/// Draws only the check mark (✓) when checked, with GDI.
///
/// Draws the accent indicator (a thin vertical bar with rounded corners) at the left edge of a
/// selected row of the tree.
///
/// In Fluent, the selection itself is carried by a subdued gray face, and the accent appears only
/// in this bar (the same as Explorer's navigation pane). The fill of the row is not made accent.
/// If there is a `canvas`, it is drawn anti-aliased with GDI+ (it is drawn in the same pass as the
/// backplate, so GDI and GDI+ need not be called alternately). Otherwise it falls back to GDI's
/// `CreateRoundRectRgn`.
fn draw_selection_indicator(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    canvas: Option<&AaCanvas>,
    row_y: i32,
    row_h: i32,
    dpi: u32,
    color: COLORREF,
) {
    let scale = |v: i32| (v * dpi as i32) / 96;
    let width = scale(3).max(2);
    let left = scale(2).max(1);
    // All of the following are in terms of 96 DPI. WinUI's NavigationView uses 16 against a row
    // height of 40 (a ratio of 0.4), but the row height of this view is only 20, half of that. The
    // same ratio would shrink it to 8 and bury it, and conversely using the absolute value 16 as it
    // is would occupy 80% of the row height and not look like a bar. The middle 2/3 (≒ 13) is
    // taken.
    let height = (row_h * 2 / 3).max(1);
    let top = row_y + (row_h - height) / 2;
    let rect = RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    };
    match canvas {
        // Round the left and right ends of the bar fully (radius = half the width). Equivalent to
        // the ellipse width `width` of GDI's RoundRect.
        Some(c) => c.fill_round_rect(rect, width / 2, color),
        None => unsafe {
            let rgn =
                CreateRoundRectRgn(rect.left, rect.top, rect.right, rect.bottom, width, width);
            let brush = CreateSolidBrush(color);
            let _ = FillRgn(hdc, rgn, brush);
            let _ = DeleteObject(brush.into());
            let _ = DeleteObject(rgn.into());
        },
    }
}

/// As with the state image of the current native ListView, no frame is drawn and nothing is shown
/// when unchecked. `rect` is the check area at the head of the Name column (the rectangle shared
/// with the hit test).
fn draw_checkbox(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    rect: RECT,
    checked: bool,
    color: COLORREF,
) {
    if !checked {
        return;
    }
    unsafe {
        // The check mark. 2 line segments: left middle → bottom → upper right.
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let check_pen: HPEN = CreatePen(PS_SOLID, 2, color);
        let old = SelectObject(hdc, HGDIOBJ(check_pen.0));
        let pts = [
            POINT {
                x: rect.left + w / 5,
                y: rect.top + h / 2,
            },
            POINT {
                x: rect.left + w * 2 / 5,
                y: rect.bottom - h / 5,
            },
            POINT {
                x: rect.right - w / 6,
                y: rect.top + h / 5,
            },
        ];
        let _ = Polyline(hdc, &pts);
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(check_pen.0));
    }
}

/// Draws the expand toggle of the tree (collapsed = ▶ / expanded = ▼) as a small filled triangle
/// within `rect`.
///
/// `rect` is the glyph rectangle shared with the checkbox, and matches the hit test
/// ([`click_in_expander`]).
fn draw_expander(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    rect: RECT,
    expanded: bool,
    color: COLORREF,
) {
    unsafe {
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let s = (w.min(h) * 6 / 10).max(4);
        let cx = rect.left + w / 2;
        let cy = rect.top + h / 2;
        let half = s / 2;
        let pts = if expanded {
            // ▼ pointing down.
            [
                POINT {
                    x: cx - half,
                    y: cy - half,
                },
                POINT {
                    x: cx + half,
                    y: cy - half,
                },
                POINT {
                    x: cx,
                    y: cy + half,
                },
            ]
        } else {
            // ▶ pointing right.
            [
                POINT {
                    x: cx - half,
                    y: cy - half,
                },
                POINT {
                    x: cx + half,
                    y: cy,
                },
                POINT {
                    x: cx - half,
                    y: cy + half,
                },
            ]
        };
        let brush = CreateSolidBrush(color);
        let pen: HPEN = CreatePen(PS_SOLID, 1, color);
        let old_brush = SelectObject(hdc, brush.into());
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let _ = Polygon(hdc, &pts);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(brush.into());
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

/// Returns the file name middle-elided to the width `width` (#1470 / #1554). `None` means "do not
/// use the middle ellipsis" = the caller may draw the original name as it is with
/// `DT_END_ELLIPSIS`.
///
/// A file name that does not fit the width has its stem side middle-elided so that **the extension
/// is always shown** (`長いファイル名….txt`). This avoids not being able to tell what file it is
/// the moment the width narrows. In either of the following cases it falls to the end ellipsis as
/// before.
///
/// - A folder (`is_dir`) — there is no concept of an extension to keep, and treating a folder name
///   such as `v1.2` as having an extension and cutting out the middle is simply a regression
/// - There is no extension, or fitting is not worth it (the rule of [`fit_with_extension`])
///
/// It is shared by the Name column of the Details list / tree and the grid label. **Both are drawn
/// on a single line** (the grid gave up `DT_WORDBREAK` in #1624), so one "single-line width" is
/// enough for the judgment. The idea of judging by the number of lines is not adopted, because
/// `DT_CALCRECT` including wrapping reaches the 0.8ms class for Japanese once (font linking), and
/// applying a binary search to it would reach several ms per cell.
///
/// [`fit_with_extension`]: crate::presentation::text_ellipsis::fit_with_extension
fn fit_name_for_width(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    name: &str,
    width: i32,
    is_dir: bool,
) -> Option<String> {
    if is_dir {
        return None;
    }
    // The width is measured with the same `DrawTextW` (`DT_CALCRECT`) as the drawing. Measuring
    // with another API would shift the rounding, and the `DT_END_ELLIPSIS` would eat the tail of a
    // string built to exactly the width — the extension that was supposed to be kept.
    crate::presentation::text_ellipsis::fit_with_extension(name, width, |s| unsafe {
        crate::presentation::text_draw::measure_width(hdc, s)
    })
}

/// Looks up [`fit_name_for_width`] through the cache of the font generation (#1625). Drawing uses
/// this one.
///
/// Each step of the binary search is a `DrawTextW`, and Japanese goes through font linking
/// (`Segoe UI Variable Text` → `Yu Gothic UI`), so it takes 85.7µs once (96 DPI, measured). One
/// Japanese name that does not fit the frame takes 324µs, and a `WM_PAINT` with several hundred
/// visible cells takes tens of ms. The result does not change for the same font, the same width
/// and the same name, so it is remembered.
///
/// `is_dir` is passed as it is. Rejecting folders is done on the [`LabelLayout::fitted`] side,
/// which is the only gatekeeper **before the cache is touched** (if it were rejected first here,
/// the gatekeeper would split in two, and the tests would stay green even if one were removed).
///
/// [`LabelLayout::fitted`]: super::label_layout::LabelLayout::fitted
fn fit_name_cached(
    state: &ViewState,
    hdc: windows::Win32::Graphics::Gdi::HDC,
    name: &str,
    width: i32,
    is_dir: bool,
) -> Option<String> {
    state.label.fitted(name, width, is_dir, || {
        fit_name_for_width(hdc, name, width, is_dir)
    })
}

/// Draws the text of the Name column (#1470).
///
/// Only the string is fitted and the rectangle is not changed. The rectangle of the Name cell is
/// shared with the `EDIT` of the inline rename (#899 / #1050), so moving it here would shift the
/// edit frame. `DT_END_ELLIPSIS` is left on as insurance so that overflow falls to an ellipsis.
#[allow(clippy::too_many_arguments)]
fn draw_name_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    name: &str,
    orig_name: &str,
    rect: RECT,
    is_dir: bool,
    text_color: COLORREF,
    is_checked: bool,
) {
    if rect.right <= rect.left {
        return;
    }
    let fitted = fit_name_cached(state, hdc, name, rect.right - rect.left, is_dir);
    let text = fitted.as_deref().unwrap_or(name);
    let highlight = search_highlight_x_range(
        hdc,
        state,
        orig_name,
        text,
        rect,
        TextAlign::Left,
        is_checked,
    );
    let band = highlight.map(|(x0, x1)| {
        let h = unsafe { crate::presentation::text_draw::line_height(hdc) };
        (x0, x1, highlight_band_y(rect.top, rect.bottom, h))
    });
    if let Some((x0, x1, (y_top, y_bottom))) = band
        && !state.palette.high_contrast
    {
        fill_highlight_backplate(
            hdc,
            x0,
            x1,
            y_top,
            y_bottom,
            state.palette.search_match_fill,
        );
    }
    draw_text(hdc, text, rect, false);
    if let Some((x0, x1, (_, y_bottom))) = band
        && state.palette.high_contrast
    {
        draw_highlight_underline(hdc, x0, x1, y_bottom, text_color);
    }
}

/// The vertical range `(y_top, y_bottom)` of the band of the match range in a Name cell (#2325).
/// The line box of one line of text (height `line_h`) is placed at the vertical center of the cell
/// `top..bottom`, and the part that sticks out of the cell is cut. Both the fill
/// ([`fill_highlight_backplate`]) and the high-contrast underline (the bottom edge of
/// [`draw_highlight_underline`]) use this band.
///
/// The rectangle of a grid label is itself a one-line line box, so it does not go through this
/// expression and uses the top and bottom edges of the rectangle as the band as they are (#2329;
/// see `draw_grid_cell`).
fn highlight_band_y(top: i32, bottom: i32, line_h: i32) -> (i32, i32) {
    let cy = (top + bottom) / 2;
    let y_top = (cy - line_h / 2).max(top);
    (y_top, (y_top + line_h).min(bottom))
}

/// How to take the horizontal position of the string in which the match range is drawn. It is
/// aligned with the format of `draw_text` (`DT_LEFT` / `DT_CENTER`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextAlign {
    /// The Name column of a row (`DT_LEFT`).
    Left,
    /// The label of the grid (`DT_CENTER`).
    Center,
}

/// The ellipsis that `DT_END_ELLIPSIS` of `DrawTextW` puts at the end.
const DRAWTEXT_END_ELLIPSIS: &str = "...";

/// Maps the match range of [`state.search_highlight`](ViewState::search_highlight) and `orig_name`
/// to an x-coordinate range on the string `drawn_text` that is actually drawn (#1469). `None` if
/// there is no match, the range is empty, no search is running, or it does not touch the visible
/// part. During a mark search (#2293 M2,
/// [`state.search_highlight_marked_only`](ViewState::search_highlight_marked_only)), a row whose
/// `is_checked` is false is rejected with `None` before the measurement.
///
/// The width of the string is measured only when there is a match (the measurement of `DrawTextW`
/// is not added to a normal `WM_PAINT` with no search running; it is the same kind of cost that
/// #1625 removed with the cache).
fn search_highlight_x_range(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    state: &ViewState,
    orig_name: &str,
    drawn_text: &str,
    rect: RECT,
    align: TextAlign,
    is_checked: bool,
) -> Option<(i32, i32)> {
    if state.search_highlight_marked_only && !is_checked {
        return None;
    }
    let matcher = state.search_highlight.as_ref()?;
    let span = matcher.match_span(orig_name)?;
    if span.start >= span.end {
        return None;
    }
    let mapped = search_highlight::drawn_span(orig_name, drawn_text, span)?;
    highlight_fill_x_range(
        drawn_text,
        mapped,
        rect.left,
        rect.right,
        align,
        |s| unsafe { crate::presentation::text_draw::measure_width(hdc, s) },
    )
}

/// A pure function that computes the geometry of [`search_highlight_x_range`] by injecting the
/// measurement function. `text` is the string actually drawn, `span` is the byte range on it, and
/// `left..right` is the horizontal range of the drawing rectangle.
///
/// When `text` does not fit the rectangle (a folder name, no extension, and so on, which is not
/// middle-elided and the `DT_END_ELLIPSIS` of `DrawTextW` elides the end), the string is drawn from
/// the left edge of the rectangle (even when centered, the overflowing width cannot be centered),
/// and anything to the right of the position `right` minus the width of the ellipsis is invisible.
/// The match range is cut at that visible part, and if it does not touch the visible part it is
/// `None` (the same as the middle ellipsis's [`search_highlight::drawn_span`]: "the vanished part
/// is not painted; if it straddles, up to the visible place").
fn highlight_fill_x_range(
    text: &str,
    span: std::ops::Range<usize>,
    left: i32,
    right: i32,
    align: TextAlign,
    measure: impl Fn(&str) -> i32,
) -> Option<(i32, i32)> {
    if span.start >= span.end || span.end > text.len() || right <= left {
        return None;
    }
    let avail = right - left;
    let full = measure(text);
    let (text_left, visible_right) = if full > avail {
        (left, right - measure(DRAWTEXT_END_ELLIPSIS))
    } else {
        let offset = match align {
            TextAlign::Left => 0,
            TextAlign::Center => (avail - full) / 2,
        };
        (left + offset, right)
    };
    let x0 = (text_left + measure(&text[..span.start])).max(left);
    let x1 = (text_left + measure(&text[..span.end])).min(visible_right);
    (x0 < x1).then_some((x0, x1))
}

/// Paints the opaque marker color behind the match range (not called in high contrast).
fn fill_highlight_backplate(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    x0: i32,
    x1: i32,
    y_top: i32,
    y_bottom: i32,
    color: COLORREF,
) {
    unsafe {
        let r = RECT {
            left: x0,
            top: y_top,
            right: x1,
            bottom: y_bottom,
        };
        let brush = CreateSolidBrush(color);
        let _ = FillRect(hdc, &r, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// The underline that shows the match range in high contrast (the current text color, 2px).
fn draw_highlight_underline(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    x0: i32,
    x1: i32,
    y_bottom: i32,
    color: COLORREF,
) {
    unsafe {
        let r = RECT {
            left: x0,
            top: y_bottom - 2,
            right: x1,
            bottom: y_bottom,
        };
        let brush = CreateSolidBrush(color);
        let _ = FillRect(hdc, &r, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// Draws the text of one cell on a single line, vertically centered, with an end ellipsis.
fn draw_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    text: &str,
    mut rect: RECT,
    right_aligned: bool,
) {
    if rect.right <= rect.left {
        return;
    }
    let align = if right_aligned { DT_RIGHT } else { DT_LEFT };
    unsafe {
        crate::presentation::text_draw::draw_text(
            hdc,
            text,
            &mut rect,
            align | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BackplateColors, CELL_PADDING, INDENT_PER_LEVEL, NAME_MIN_TEXT_WIDTH, PaintArea, Rect,
        ScrollGuards, ScrollShift, TextAlign, ViewMode, cell_text_color, dim_toward, dirty_rect,
        draw_name_text, fit_name_for_width, grid_label_format, grid_label_rect, grid_overlay_rect,
        highlight_band_y, highlight_fill_x_range, item_extent_rect, name_cell_fixed_width,
        name_cell_indent, name_col_min_width, name_text_right, overlay_badge_rect, overlay_bleed,
        overlay_step, row_is_striped, scroll_shift, search_highlight_x_range, stale_cell_color,
        state_mut, touches, view_stripe_color,
    };
    use crate::presentation::theme::TextStyle;
    use crate::presentation::theme::typography::create_font;
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::CreateRectRgn;
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, DT_CALCRECT, DT_CENTER, DT_NOPREFIX, DT_WORDBREAK, DeleteDC,
        DeleteObject, HDC, HGDIOBJ, SelectObject,
    };

    const GROUND: COLORREF = COLORREF(0x0000_0000);
    const SELECTED: COLORREF = COLORREF(0x0000_0040);
    const SELECTED_HOVER: COLORREF = COLORREF(0x0000_0080);
    const HOVER: COLORREF = COLORREF(0x0000_0020);

    /// The ground of a row laid with a band of alternating row colors (#1430). A value between the
    /// ground and the hover is chosen.
    const STRIPE: COLORREF = COLORREF(0x0000_0010);

    fn colors(high_contrast: bool) -> BackplateColors {
        BackplateColors {
            selected: SELECTED,
            selected_hover: SELECTED_HOVER,
            hover: HOVER,
            high_contrast,
        }
    }

    #[test]
    fn only_the_modified_column_takes_the_age_color() {
        // The color of #1416 is applied to the Modified column only. The control is taken from
        // the whole column registry — if it were a hand-written table, a column added later
        // (including one of a close meaning such as Created #1500) would quietly bypass the
        // check.
        use crate::application::item_model::ItemRoles;
        use crate::presentation::itemviews::columns;

        const AGE: u32 = 0x0000_00FF;
        let roles = ItemRoles {
            // Put in the color of the Name column (#865 / #1372) too. If the two are crossed, it
            // shows up as the Modified column returning this one, or a column other than the
            // name having a color.
            text_color: Some(0x00FF_0000),
            modified_color: Some(AGE),
            ..Default::default()
        };
        assert_eq!(cell_text_color(columns::MODIFIED, &roles), Some(AGE));
        for id in columns::all_columns().filter(|id| *id != columns::MODIFIED) {
            assert_eq!(
                cell_text_color(id, &roles),
                None,
                "the {} column also carries the elapsed-time color",
                id.as_str()
            );
        }
        // A row with no color stays at the default color (`None`) even in the Modified column.
        assert_eq!(
            cell_text_color(columns::MODIFIED, &ItemRoles::default()),
            None
        );
    }

    #[test]
    fn the_two_date_columns_do_not_cross_their_age_colors() {
        // #1438: the Created column uses `created_color` and the Modified column uses
        // `modified_color`. Since they share the same color table of the bands, even if the roles
        // are mixed up, **the same setting produces the same color and it goes unnoticed** — so we
        // measure with a row where only one is enabled (the other is `None`).
        use crate::application::item_model::ItemRoles;
        use crate::presentation::itemviews::columns;

        const MODIFIED_AGE: u32 = 0x0000_00FF;
        const CREATED_AGE: u32 = 0x0000_FF00;

        let only_created = ItemRoles {
            text_color: Some(0x00FF_0000),
            created_color: Some(CREATED_AGE),
            ..Default::default()
        };
        assert_eq!(
            cell_text_color(columns::CREATED, &only_created),
            Some(CREATED_AGE)
        );
        for id in columns::all_columns().filter(|id| *id != columns::CREATED) {
            assert_eq!(
                cell_text_color(id, &only_created),
                None,
                "the {} column also carries the elapsed-time color of Created",
                id.as_str()
            );
        }

        // In a row that has both, each column yields its own role (neither overwrites the other).
        let both = ItemRoles {
            modified_color: Some(MODIFIED_AGE),
            created_color: Some(CREATED_AGE),
            ..Default::default()
        };
        assert_eq!(
            cell_text_color(columns::MODIFIED, &both),
            Some(MODIFIED_AGE)
        );
        assert_eq!(cell_text_color(columns::CREATED, &both), Some(CREATED_AGE));
    }

    #[test]
    fn the_cell_color_is_actually_wired_into_the_row_drawing() {
        // The check above measures `cell_text_color` only as a pure function, so **it stays green
        // even if the call site disappears** (CI passes even if not a single color is shown). The
        // GDI drawing itself cannot be observed from a unit test, so instead we pin in the
        // product-side source that "the color is put in just before the cell is drawn" (self-review
        // medium).
        //
        // Only the slice before `#[cfg(test)]` is counted — the test code has the same spelling, so
        // `contains` over the whole file would make the count wrong.
        let src = crate::source_of!("renderer.rs");
        let product = src
            .split_once("#[cfg(test)]")
            .expect("the marker of the test module was not found")
            .0;
        assert_eq!(
            product
                .matches("cell_text_color(spec.column, &roles)")
                .count(),
            1,
            "the call of `cell_text_color` has disappeared from the cell drawing (the elapsed-time color stops showing)"
        );
        // The color looked up must be passed to `SetTextColor`. So as not to depend on formatting,
        // we look not at the position of the spelling but at "it is within the 200 characters just
        // before the call" (the surroundings are Japanese comments, so the unit is **characters**.
        // Cutting by bytes would split a UTF-8 boundary and panic).
        let call = product
            .find("cell_text_color(spec.column, &roles)")
            .expect("there is no call");
        let before = &product[..call];
        let window: String = before
            .chars()
            .skip(before.chars().count().saturating_sub(200))
            .collect();
        assert!(
            window.contains("SetTextColor"),
            "the return value of `cell_text_color` is not passed to `SetTextColor`:\n{window}"
        );
    }

    #[test]
    fn a_settled_backplate_matches_the_pre_motion_colors() {
        // The fade (#682) only fills **between** the states, and the resting look stays as #675 /
        // #731. If the ends drift, the colors change in an environment where animation is off.
        let c = colors(false);
        assert_eq!(
            c.fill(false, 0.0, GROUND),
            None,
            "an unselected row without hover is not filled"
        );
        assert_eq!(c.fill(false, 1.0, GROUND), Some(HOVER));
        assert_eq!(c.fill(true, 0.0, GROUND), Some(SELECTED));
        assert_eq!(c.fill(true, 1.0, GROUND), Some(SELECTED_HOVER));
    }

    /// #1430: the starting point of the hover interpolation is **that row's ground**. For a row
    /// laid with a band, it starts from the color of the band.
    ///
    /// If the ground were hard-wired to the view-wide [`Palette::bg`], the band of that row would
    /// vanish and jump to the ground color the moment the hover starts to come on (the smaller
    /// `alpha` is, the larger the difference from the band). `ground` is made an argument for that
    /// reason — if it were left as a field, the type would not tell us even if we forgot to swap it
    /// per row.
    #[test]
    fn a_striped_row_fades_from_the_stripe_not_the_view_ground() {
        let c = colors(false);
        assert_eq!(
            c.fill(false, 0.0, STRIPE),
            None,
            "not filled before the hover (the row's drawing side has already laid the band)"
        );
        let start = c
            .fill(false, 0.01, STRIPE)
            .expect("filled at the start of the hover");
        assert!(
            start.0 >= STRIPE.0 && start.0 < HOVER.0,
            "not heading from the color of the band toward the hover: {start:?}"
        );
        // Even at the same strength, a different ground gives a different result (= the ground is
        // not ignored).
        assert_ne!(
            c.fill(false, 0.5, STRIPE),
            c.fill(false, 0.5, GROUND),
            "the row's ground has no effect on the interpolation"
        );
        // Once fully on, it is the hover color regardless of the ground (the resting look stays as
        // #675).
        assert_eq!(c.fill(false, 1.0, STRIPE), Some(HOVER));
        // The selection face covers the row's ground, so it is the same with or without a band.
        assert_eq!(c.fill(true, 0.0, STRIPE), Some(SELECTED));
        assert_eq!(c.fill(true, 1.0, STRIPE), Some(SELECTED_HOVER));
    }

    #[test]
    fn a_partial_hover_lands_between_the_two_states() {
        let c = colors(false);
        let midway = c
            .fill(false, 0.5, GROUND)
            .expect("a hover partway is filled");
        assert!(
            midway.0 > GROUND.0 && midway.0 < HOVER.0,
            "not between the ground and the hover: {midway:?}"
        );
        let midway = c
            .fill(true, 0.5, GROUND)
            .expect("a selected row is always filled");
        assert!(
            midway.0 > SELECTED.0 && midway.0 < SELECTED_HOVER.0,
            "not between the selection face and the selection + hover face: {midway:?}"
        );
    }

    #[test]
    fn high_contrast_never_fills_an_unselected_hover() {
        // The hover of HC is a 1px frame, not a face (#905). It is not filled regardless of the
        // strength.
        let c = colors(true);
        for alpha in [0.0, 0.5, 1.0] {
            assert_eq!(c.fill(false, alpha, GROUND), None, "alpha={alpha}");
            assert_eq!(
                c.fill(false, alpha, STRIPE),
                None,
                "the same even with a band"
            );
        }
        // The selection face is filled even in HC (without it, you cannot tell which is selected).
        assert_eq!(c.fill(true, 0.0, GROUND), Some(SELECTED));
        assert_eq!(c.fill(true, 1.0, GROUND), Some(SELECTED_HOVER));
    }

    /// #1430: a band is laid only in the Details (List) display.
    ///
    /// The grid and the tree are other modes of the same `ItemListView`, and share the row drawing
    /// route (`draw_row_backplates`) with the tree. Without looking at the mode, **the tree would
    /// get stripes too** — a band on every other row, unrelated to the parent-child relationship,
    /// would be overlaid on a place where the hierarchy is read through indentation.
    #[test]
    fn only_the_details_view_gets_a_stripe() {
        assert_eq!(
            view_stripe_color(ViewMode::List, Some(STRIPE)),
            Some(STRIPE)
        );
        assert_eq!(view_stripe_color(ViewMode::Grid, Some(STRIPE)), None);
        assert_eq!(view_stripe_color(ViewMode::Tree, Some(STRIPE)), None);
        // When the setting is off or in high contrast (`Theme::alternating_row_fill` is `None`), no
        // band is laid regardless of the mode.
        for mode in [ViewMode::List, ViewMode::Grid, ViewMode::Tree] {
            assert_eq!(view_stripe_color(mode, None), None, "{mode:?}");
        }
    }

    /// #1430: the hit judgment of a row is the full client width, the same as the band.
    ///
    /// The band is laid to the client width, not the total column width (if the columns do not
    /// reach the width, the stripes would be cut off in the middle of the screen and a vertical
    /// seam would appear). If only the painting is widened and the judgment is left at the width of
    /// `row_rect`, **that row is skipped in a frame where only the part to the right of the columns
    /// became the update rectangle**, and the right side of the band stays as the ground.
    ///
    /// The cells of the grid are not widened — cells line up with no gaps, so widening would drag
    /// the invalidation of one cell into all the cells of that row.
    #[test]
    fn a_row_is_measured_across_the_client_width_only_while_striped() {
        let row = Rect {
            x: 0,
            y: 40,
            width: 300, // the total column width
            height: 20,
        };
        let widened = item_extent_rect(Some(STRIPE), row, 900);
        assert_eq!((widened.x, widened.width), (0, 900));
        assert_eq!(
            (widened.y, widened.height),
            (row.y, row.height),
            "the vertical is not moved"
        );
        // In a configuration that lays no band (default off, grid, tree) the geometry stays as
        // before #1430. Widening would send every visible row through in a frame where only the
        // part to the right of the columns became the update rectangle, with nothing to draw.
        assert_eq!(
            item_extent_rect(None, row, 900),
            row,
            "widened even though no band is laid"
        );
        for mode in [ViewMode::Grid, ViewMode::Tree] {
            assert_eq!(
                item_extent_rect(view_stripe_color(mode, Some(STRIPE)), row, 900),
                row,
                "{mode:?} lays no band, so it is not widened"
            );
        }
        // When the columns are wider than the client (by the horizontal scroll), it does not
        // narrow.
        assert_eq!(item_extent_rect(Some(STRIPE), row, 100).width, 300);

        // A frame where only the part to the right of the columns is dirty: the widened rectangle
        // picks it up, and the `row_rect` as it is drops it.
        let dirty = RECT {
            left: 500,
            top: 40,
            right: 900,
            bottom: 60,
        };
        let area = PaintArea {
            bounds: dirty,
            region: None,
        };
        assert!(
            area.touches(widened, 0),
            "picked up when measured at the width that lays the band"
        );
        assert!(
            !area.touches(row, 0),
            "dropped at the total column width (this difference is the hole of #1430)"
        );
        assert!(
            !area.touches(item_extent_rect(None, row, 900), 0),
            "with the band off it is still not picked up (the same as before #1430)"
        );
    }

    /// #1430: the stripes start at the 2nd row and continue every other row.
    ///
    /// The first row is left as the ground so that the top of the list matches that of when the
    /// setting is turned off. Painting the even side would "change the color of the topmost row the
    /// moment it is turned on", making it hard to notice that it was switched.
    #[test]
    fn the_stripe_starts_at_the_second_row() {
        let striped: Vec<bool> = (0..6).map(row_is_striped).collect();
        assert_eq!(striped, [false, true, false, true, false, true]);
    }

    #[test]
    fn grid_overlay_sits_at_bottom_left_of_the_drawn_image() {
        // A thumbnail filling the frame (144×144): a square of half the short side = 72 goes to the
        // bottom left.
        let r = grid_overlay_rect(
            Rect {
                x: 10,
                y: 20,
                width: 144,
                height: 144,
            },
            24,
        );
        assert_eq!(
            (r.x, r.y, r.width, r.height),
            (10, 20 + 144 - 72, 72, 72),
            "the left edge aligns with the left edge of the picture and the bottom with its bottom"
        );
    }

    #[test]
    fn grid_overlay_uses_short_side_of_non_square_image() {
        // A thumbnail that became landscape by keeping the aspect ratio: the basis is the short
        // side (the height).
        let r = grid_overlay_rect(
            Rect {
                x: 0,
                y: 0,
                width: 144,
                height: 80,
            },
            24,
        );
        assert_eq!((r.width, r.height), (40, 40));
        // The bottom edge aligns with the bottom of the picture (not the frame).
        assert_eq!(r.y, 80 - 40);
    }

    #[test]
    fn grid_overlay_respects_min_size_but_never_exceeds_the_image() {
        // When the picture is small, half the short side falls below the lower bound, so it is
        // lifted to the lower bound.
        let r = grid_overlay_rect(
            Rect {
                x: 0,
                y: 0,
                width: 40,
                height: 40,
            },
            24,
        );
        assert_eq!((r.width, r.height), (24, 24));
        // But it is not made larger than the picture itself (when the lower bound exceeds the short
        // side).
        let r = grid_overlay_rect(
            Rect {
                x: 0,
                y: 0,
                width: 16,
                height: 16,
            },
            24,
        );
        assert_eq!((r.width, r.height), (16, 16));
        assert_eq!(
            r.y, 0,
            "at the same size as the picture, the top edge matches too"
        );
    }

    #[test]
    fn grid_overlay_stays_positive_for_degenerate_rects() {
        // Even for a degenerate rectangle, a width of 0 or below is not passed to `DrawIconEx`.
        let r = grid_overlay_rect(
            Rect {
                x: 5,
                y: 5,
                width: 0,
                height: 10,
            },
            0,
        );
        assert!(r.width >= 1 && r.height >= 1);
    }

    // ---- The update rectangle of the partial redraw (#1660) ----

    /// The update rectangle. A 100x100 square, from which an item that merely meets at an edge and
    /// an item that overlaps by 1px can be made separately.
    const DIRTY: RECT = RECT {
        left: 100,
        top: 100,
        right: 200,
        bottom: 200,
    };

    /// A 50x50 item (equivalent to a cell) whose top left is `(x, y)`.
    fn item(x: i32, y: i32) -> Rect {
        Rect {
            x,
            y,
            width: 50,
            height: 50,
        }
    }

    #[test]
    fn the_dirty_rect_is_clamped_to_the_client() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        // `rcPaint` can reach outside the client (the update region of BeginPaint temporarily
        // sticks out when the window is moved or resized). Since the background, the clip and the
        // `BitBlt` look at the same rectangle, it is trimmed once, here.
        let wide = RECT {
            left: -20,
            top: -10,
            right: 900,
            bottom: 700,
        };
        assert_eq!(dirty_rect(wide, client), Some(client));
        // The inside is left as it is.
        let inner = RECT {
            left: 10,
            top: 20,
            right: 30,
            bottom: 40,
        };
        assert_eq!(dirty_rect(inner, client), Some(inner));
    }

    #[test]
    fn an_empty_dirty_rect_is_none() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        // Area 0 (`BeginPaint` can be called even when the update region is empty).
        assert_eq!(
            dirty_rect(
                RECT {
                    left: 5,
                    top: 5,
                    right: 5,
                    bottom: 50
                },
                client
            ),
            None
        );
        // It points only outside the client (a view whose size became 0 when there were 0 items,
        // and so on).
        assert_eq!(
            dirty_rect(
                RECT {
                    left: 900,
                    top: 0,
                    right: 1000,
                    bottom: 600
                },
                client
            ),
            None
        );
        assert_eq!(
            dirty_rect(
                inner_rect(),
                RECT {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0
                }
            ),
            None,
            "if the client has 0 width there is nothing to draw"
        );
    }

    // ------------------------------------------------------------
    // Partial redraw on scroll (#1661)
    // ------------------------------------------------------------

    /// Client 800x600, header 24px. The row area is y=24..600 (height 576).
    const CLIENT: RECT = RECT {
        left: 0,
        top: 0,
        right: 800,
        bottom: 600,
    };
    const HEADER_H: i32 = 24;

    /// The state in which no gatekeeper is up.
    const OPEN: ScrollGuards = ScrollGuards {
        rubber_band: false,
        dragging: false,
        inline_edit: false,
    };

    fn shift(prev: i32, next: i32) -> Option<ScrollShift> {
        scroll_shift(prev, next, CLIENT, HEADER_H, OPEN)
    }

    #[test]
    fn scrolling_shifts_the_rows_area_by_the_offset_delta() {
        // Scrolling down (the offset grows) = the content moves up, so dy is negative.
        let down = shift(0, 30).expect("can shift");
        assert_eq!(down.dy, -30);
        // Scrolling up (the offset shrinks) = the content moves down, so dy is positive.
        assert_eq!(shift(30, 0).expect("can shift").dy, 30);
    }

    #[test]
    fn the_header_band_never_moves() {
        // The header (#834) does not scroll. If this were left as `client`, the column headings
        // would flow up and down with it and would not be drawn in the exposed band either
        // (because `paint` always draws the header from y=0).
        let area = shift(0, 30).expect("can shift").area;
        assert_eq!(area.top, HEADER_H);
        assert_eq!(
            (area.left, area.right, area.bottom),
            (CLIENT.left, CLIENT.right, CLIENT.bottom)
        );
    }

    #[test]
    fn a_frame_that_did_not_scroll_falls_back_to_a_full_repaint() {
        // `sync_scroll_pos` is also called from routes that changed the selection or the focus, and
        // leaves their redraw to this full invalidation (`input::apply_outcome` does `return` once
        // it has called). If a frame that did not move fell to the shifting side, **nothing would
        // be invalidated and the selection would not show**.
        assert_eq!(shift(120, 120), None);
    }

    #[test]
    fn a_jump_larger_than_the_rows_area_falls_back_to_a_full_repaint() {
        let height = CLIENT.bottom - HEADER_H;
        assert_eq!(shift(0, height - 1).expect("can shift").dy, -(height - 1));
        // Moving by exactly the height leaves not one row of pixels (the `BitBlt` of
        // `ScrollWindowEx` is wasted).
        assert_eq!(shift(0, height), None);
        assert_eq!(shift(height + 500, 0), None);
    }

    #[test]
    fn a_view_without_a_rows_area_falls_back_to_a_full_repaint() {
        // The header fills the client / there is no width.
        assert_eq!(scroll_shift(0, 30, CLIENT, CLIENT.bottom, OPEN), None);
        let no_width = RECT { right: 0, ..CLIENT };
        assert_eq!(scroll_shift(0, 30, no_width, HEADER_H, OPEN), None);
    }

    #[test]
    fn client_fixed_drawing_falls_back_to_a_full_repaint() {
        // A frame with drawing fixed to client coordinates cannot shift pixels. The 3 are raised
        // **separately** and checked — if combined into one, the check stays green even if one is
        // dropped from the judgment.
        for (name, guards) in [
            (
                "the rubber band (#838) changes shape: origin in content coords, current in client",
                ScrollGuards {
                    rubber_band: true,
                    ..OPEN
                },
            ),
            (
                "DropHighlight::View of D&D (#587) is a frame around the view",
                ScrollGuards {
                    dragging: true,
                    ..OPEN
                },
            ),
            (
                "the EDIT of the inline rename (#899) is a child window and does not move with pixels",
                ScrollGuards {
                    inline_edit: true,
                    ..OPEN
                },
            ),
        ] {
            assert_eq!(
                scroll_shift(0, 30, CLIENT, HEADER_H, guards),
                None,
                "{name}"
            );
        }
    }

    fn inner_rect() -> RECT {
        RECT {
            left: 10,
            top: 10,
            right: 20,
            bottom: 20,
        }
    }

    /// In a frame that invalidated two distant places, an item that is **only inside the bounding
    /// rectangle** is not drawn (#1695).
    ///
    /// The form in which the band exposed by scrolling (full width, thin) and the cell whose
    /// selection changed (narrow, at a distant position) are invalidated in the same frame. When
    /// the judgment used only the bounding rectangle, even the items sandwiched between them were
    /// redrawn (45 cells instead of the expected 3 in a grid measurement).
    #[test]
    fn an_item_inside_the_bounds_but_outside_the_region_is_skipped() {
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 400,
        };
        // The band at the top (0..400 x 0..50) and the cell at the bottom left (0..50 x 350..400).
        let between = item(100, 175);
        unsafe {
            let region = CreateRectRgn(0, 0, 400, 50);
            let cell = CreateRectRgn(0, 350, 50, 400);
            windows::Win32::Graphics::Gdi::CombineRgn(
                Some(region),
                Some(region),
                Some(cell),
                windows::Win32::Graphics::Gdi::RGN_OR,
            );
            let area = PaintArea {
                bounds,
                region: Some(region),
            };
            // Items that touch the band or the cell are drawn.
            assert!(area.touches(item(100, 0), 0), "an item in the exposed band");
            assert!(
                area.touches(item(0, 350), 0),
                "the cell whose selection changed"
            );
            // Inside the bounding rectangle but outside the region = not drawn.
            assert!(
                !area.touches(between, 0),
                "an item between the band and the cell"
            );
            // The margin (corner badges) takes effect in the region judgment too.
            assert!(
                area.touches(item(100, 51), 25),
                "an item sticking out into the band"
            );

            // With no region (`GetUpdateRgn` was unusable) it falls back to the bounding rectangle
            // = the behavior up to #1660. It is the side that draws the same item, so the display
            // does not change.
            let bounds_only = PaintArea {
                bounds,
                region: None,
            };
            assert!(bounds_only.touches(between, 0));

            let _ = DeleteObject(region.into());
            let _ = DeleteObject(cell.into());
        }
    }

    #[test]
    fn only_items_that_overlap_the_dirty_rect_are_drawn() {
        // Completely outside (upper left, lower right).
        assert!(!touches(item(0, 0), DIRTY, 0));
        assert!(!touches(item(300, 300), DIRTY, 0));
        // Merely meeting at an edge = not touching (the update rectangle is a half-open interval).
        // If this were `>=`, the invalidation of one cell would always redraw the neighboring
        // column and row too.
        assert!(
            !touches(item(50, 100), DIRTY, 0),
            "the right edge equals left"
        );
        assert!(
            !touches(item(200, 100), DIRTY, 0),
            "the left edge equals right"
        );
        assert!(
            !touches(item(100, 50), DIRTY, 0),
            "the bottom edge equals top"
        );
        assert!(
            !touches(item(100, 200), DIRTY, 0),
            "the top edge equals bottom"
        );
        // Overlapping by 1px is touching.
        assert!(touches(item(51, 100), DIRTY, 0));
        assert!(touches(item(199, 199), DIRTY, 0));
        assert!(touches(item(100, 51), DIRTY, 0));
        // Inside, and straddling.
        assert!(touches(item(120, 120), DIRTY, 0));
        assert!(touches(
            Rect {
                x: 0,
                y: 0,
                width: 400,
                height: 400
            },
            DIRTY,
            0
        ));
    }

    #[test]
    fn an_item_that_bleeds_into_the_dirty_rect_is_still_drawn() {
        // A corner badge (#887) goes outside the item's rectangle. Place the item where only the
        // side with the margin added touches, and pair "skipped with margin 0" with "drawn with
        // margin 5" — if this is mixed up, the badge disappears in a frame that invalidated only
        // the neighboring item.
        let just_outside = item(45, 100); // right edge 95, 5px before the update rectangle's left edge 100
        assert!(!touches(just_outside, DIRTY, 0));
        assert!(
            !touches(just_outside, DIRTY, 5),
            "with exactly the margin it merely meets"
        );
        assert!(touches(just_outside, DIRTY, 6));
        // The same rule applies vertically.
        let above = item(100, 45);
        assert!(!touches(above, DIRTY, 0));
        assert!(touches(above, DIRTY, 6));
    }

    #[test]
    fn a_corner_badge_never_leaves_the_icon_box_by_more_than_the_bleed() {
        use crate::application::item_model::OverlayCorner;
        // The very grounds for "items that do not touch may be skipped". It pins that the badge
        // diameter, the overlap spacing, the number that fit in the frame (`fits` of
        // `draw_overlays`) and the margin `overlay_bleed` come from the same geometry. If only the
        // diameter is changed and the margin is forgotten, this fails.
        for dpi in [96_u32, 120, 144, 192, 240] {
            // The icon frame of the Details display (16 logical px) and the 3 tiers of the grid
            // (96 / 144 / 192).
            for icon_px in [16, 96, 144, 192] {
                let size = icon_px * dpi as i32 / 96;
                let icon = RECT {
                    left: 40,
                    top: 60,
                    right: 40 + size,
                    bottom: 60 + size,
                };
                let bleed = overlay_bleed(dpi);
                // The number `draw_overlays` actually draws (as many as fit in the frame width).
                let fits = (size / overlay_step(dpi) + 1).max(1);
                for corner in [
                    OverlayCorner::TopLeft,
                    OverlayCorner::TopRight,
                    OverlayCorner::BottomLeft,
                    OverlayCorner::BottomRight,
                ] {
                    for i in 0..fits {
                        let b = overlay_badge_rect(corner, icon, i, dpi);
                        assert!(
                            b.left >= icon.left - bleed
                                && b.top >= icon.top - bleed
                                && b.right <= icon.right + bleed
                                && b.bottom <= icon.bottom + bleed,
                            "the badge stuck out beyond the margin {bleed} \
                             (dpi={dpi}, icon={icon_px}, {corner:?}, i={i}): {b:?} ⊄ {icon:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_corner_badge_really_does_leave_the_row() {
        use crate::application::item_model::OverlayCorner;
        // Control: is the margin needed at all? The Details display has a row height of 20 and an
        // icon of 16 (2 of margin above and below), and the badge at an upper corner goes **outside
        // the row**. If this stops holding (if the design changes so that the badge fits inside the
        // frame), the margin becomes unnecessary and the test above protects nothing.
        let dpi = 96;
        let row_top = 100;
        let icon = RECT {
            left: 40,
            top: row_top + 2,
            right: 56,
            bottom: row_top + 18,
        };
        let b = overlay_badge_rect(OverlayCorner::TopLeft, icon, 0, dpi);
        assert!(
            b.top < row_top,
            "the badge does not go outside the row: {b:?}"
        );
        assert!(
            row_top - b.top <= overlay_bleed(dpi),
            "the margin is insufficient: {b:?}"
        );
    }

    #[test]
    fn dim_toward_blends_each_channel_at_50_percent() {
        // Moving white 50% toward a black background gives 0x7F in each channel.
        assert_eq!(
            dim_toward(COLORREF(0x00FF_FFFF), COLORREF(0)).0,
            0x007F_7F7F
        );
        // The same color is unchanged (a 50% blend with itself).
        assert_eq!(
            dim_toward(COLORREF(0x0012_3456), COLORREF(0x0012_3456)).0,
            0x0012_3456
        );
        // COLORREF is 0x00BBGGRR. Moving only R=0xFF toward a black background puts 0x7F into the R
        // channel.
        assert_eq!(
            dim_toward(COLORREF(0x0000_00FF), COLORREF(0)).0,
            0x0000_007F
        );
    }

    /// Only a stale cell moves toward `dim_toward`. If it is not stale, `base` is returned as it
    /// is — if a mutation that ignores `stale` and always moves it were put in here, even the other
    /// columns (which are not stale) would be drawn faintly.
    #[test]
    fn stale_cell_color_only_dims_when_stale() {
        let base = COLORREF(0x0000_00FF);
        let bg = COLORREF(0);
        assert_eq!(
            stale_cell_color(base, bg, false).0,
            base.0,
            "if not stale it stays base (the color of other columns must not be changed)"
        );
        assert_eq!(
            stale_cell_color(base, bg, true).0,
            dim_toward(base, bg).0,
            "if stale it should give the same result as dim_toward"
        );
        assert_ne!(
            stale_cell_color(base, bg, true).0,
            base.0,
            "the color has not changed even though it is stale"
        );
    }

    // ---- The middle ellipsis of the grid label (#1554) and the one-line operation (#1624) ----
    //
    // Only here do we measure with a **real font** rather than a pseudo measure. The rule itself
    // (trimming the stem until it fits the width) is covered by the pure tests of
    // `presentation::text_ellipsis`, so what this confirms is "a label drawn with the real drawing
    // flags fits in one line of the frame" — the very grounds for reusing the same rule as the Name
    // column for the grid.

    /// Runs `f` on a memory DC that has selected the Body of the type ramp (the list body).
    fn with_body_font<R>(f: impl FnOnce(HDC) -> R) -> R {
        unsafe {
            let hdc = CreateCompatibleDC(None);
            let font = create_font(TextStyle::Body, 96, None, None);
            let old = SelectObject(hdc, HGDIOBJ(font.0));
            let out = f(hdc);
            SelectObject(hdc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = DeleteDC(hdc);
            out
        }
    }

    /// The (width, height) needed when wrapped at the width `width`. The flags are the same as the
    /// label drawing (only `DT_END_ELLIPSIS` is removed — measured with it left on, the width is
    /// rounded to the frame and you cannot tell whether it overflows or fits. Measured: a name of
    /// width 168 comes back as 93).
    fn wrapped_extent(hdc: HDC, text: &str, width: i32) -> (i32, i32) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: 0,
        };
        unsafe {
            crate::presentation::text_draw::draw_text(
                hdc,
                text,
                &mut rect,
                DT_CENTER | DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT,
            );
        }
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    /// The height needed to draw a label into a frame of width `width` with **the real drawing
    /// flags** (#1624).
    ///
    /// The flags go through [`grid_label_format`] — if the test lined up its own `DT_*`, it would
    /// stay at one line and green even if `DT_SINGLELINE` disappeared from the implementation.
    fn label_extent(hdc: HDC, text: &str, width: i32) -> i32 {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: 0,
        };
        unsafe {
            crate::presentation::text_draw::draw_text(
                hdc,
                text,
                &mut rect,
                grid_label_format() | DT_CALCRECT,
            );
        }
        rect.bottom - rect.top
    }

    /// The grid label widths (96 DPI). They match the width that [`grid_label_rect`] makes from the
    /// 3 tiers of `IconSize` (frames 96 / 144 / 192) plus the margins at the left and right.
    const GRID_LABEL_WIDTHS: [i32; 3] = [112, 160, 208];

    /// Names too long to fit the width of any tier, and the extension that must remain.
    const LONG_NAMES: [(&str, &str); 4] = [
        (
            "very-long-report-name-for-the-2026-fiscal-year-final.txt",
            ".txt",
        ),
        (
            "my very long document name here for the 2026 fiscal year.docx",
            ".docx",
        ),
        (
            "とても長い日本語のファイル名です2026年度の集計結果.txt",
            ".txt",
        ),
        (
            "archive-of-something-really-large-and-verbose-2026.tar.gz",
            ".gz",
        ),
    ];

    /// When a label is drawn with the real drawing flags, the height needed is **enough for one
    /// line of the frame** (#1624).
    ///
    /// The old implementation fixed the label frame at 34px relative to 96 DPI (= two lines of the
    /// font at the time of #535) and wrapped with `DT_WORDBREAK`. With the Body 14px row height of
    /// 19px, 2 lines = 38px do not fit the frame, and the 2nd line is cut off vertically at the
    /// bottom edge. Here we pair
    ///
    /// - as a control, first confirming that the name does not fit in one line if wrapping is
    ///   allowed (without this it would be green with "a name that was one line from the start" and
    ///   the check would protect nothing),
    /// - that with the real drawing flags ([`grid_label_format`]) it fits exactly in the row
    ///   height, and
    /// - that the fitted string fits in the single-line width while keeping the extension (#1554)
    ///
    /// together. **Folder names that are not fitted (#1554 returns early on `is_dir`) are included
    /// in the targets** — that was exactly the route that was cut off on a real machine.
    #[test]
    fn a_grid_label_is_drawn_on_a_single_line() {
        with_body_font(|hdc| {
            let lh = unsafe { crate::presentation::text_draw::line_height(hdc) };
            assert!(lh > 0, "the row height was not measured");
            // Folder names with whitespace / in Japanese (the side that is not fitted). Names
            // delimited by `_`/`-` do not wrap to begin with, so they would not be a control.
            const WRAPPING_FOLDERS: [&str; 2] = [
                "Annual Report 2026 Final Version For The Fiscal Committee",
                "とても長い日本語のフォルダー名です2026年度の集計結果と補足資料",
            ];
            for width in GRID_LABEL_WIDTHS {
                for (name, ext) in LONG_NAMES {
                    // Control: before fitting, it does not fit the frame (it overflows sideways, or
                    // wraps to 2 or more lines). Without this it would be green with a name that
                    // "fit from the start" and the check would protect nothing.
                    let (raw_w, raw_h) = wrapped_extent(hdc, name, width);
                    assert!(
                        raw_w > width || raw_h > lh,
                        "the original name fits width {width} = not a target of the check: {name}"
                    );
                    let fitted = fit_name_for_width(hdc, name, width, false)
                        .unwrap_or_else(|| panic!("not fitted at width {width}: {name}"));
                    assert!(
                        fitted.ends_with(ext),
                        "the extension did not remain (width {width}): {fitted}"
                    );
                    // It fits the frame by the very measure used for the fitting decision (the
                    // single-line width).
                    let single =
                        unsafe { crate::presentation::text_draw::measure_width(hdc, &fitted) };
                    assert!(
                        single <= width,
                        "exceeded width {width} on a single line: {fitted}"
                    );
                    assert_eq!(
                        label_extent(hdc, &fitted, width),
                        lh,
                        "the fitted label does not fit in one line (width {width}): {fitted}"
                    );
                }
                for name in WRAPPING_FOLDERS {
                    // Control: if wrapping is allowed it becomes 2 or more lines = a name that was
                    // cut off in the old implementation.
                    assert!(
                        wrapped_extent(hdc, name, width).1 > lh,
                        "still one line even when wrapped = not a control (width {width}): {name}"
                    );
                    // A folder is not fitted (#1554). It still fits in one line of the frame.
                    assert_eq!(fit_name_for_width(hdc, name, width, true), None);
                    assert_eq!(
                        label_extent(hdc, name, width),
                        lh,
                        "the folder name does not fit in one line (width {width}): {name}"
                    );
                }
            }
        });
    }

    #[test]
    fn a_grid_label_that_fits_is_left_alone() {
        // A name that fits is not fitted (`None` = draw the original name as it is). If this
        // started returning `Some`, an `…` would be put in even though it fits.
        with_body_font(|hdc| {
            for width in GRID_LABEL_WIDTHS {
                assert_eq!(fit_name_for_width(hdc, "a.txt", width, false), None);
            }
        });
    }

    #[test]
    fn a_folder_label_falls_back_to_end_ellipsis() {
        // A folder has no concept of an extension. Cutting out the middle of a name such as `v1.2`
        // is a regression, so, as with the Name column (#1470), it falls to the end ellipsis. We
        // pair it with the fact that the same name as a file is fitted — if `is_dir` stopped being
        // looked at, one side alone would not notice.
        with_body_font(|hdc| {
            let name = "very-long-folder-name-for-the-2026-fiscal-year.v1.2";
            assert_eq!(fit_name_for_width(hdc, name, 112, true), None);
            assert!(fit_name_for_width(hdc, name, 112, false).is_some());
        });
    }

    /// The fixed part of the Name cell (the left offset other than the indent). It is the value
    /// that the measured `text.left = 24*level + 55` of #1907 rests on, so changing the
    /// accumulation fails here.
    #[test]
    fn the_name_cell_fixed_offset_matches_the_measured_constant() {
        assert_eq!(name_cell_fixed_width(96), 4 + 13 + 4 + 16 + 4);
        assert_eq!(
            name_cell_fixed_width(144),
            55,
            "144 DPI: 4 + 19 + 4 + 24 + 4"
        );
    }

    /// Even in a deep hierarchy the indent does not eat up the name text (#1907).
    ///
    /// Measured at 144 DPI and a tree width of 318px (the pane width at the time of measurement).
    /// What is hit is [`name_cell_indent`], which the geometry really goes through —
    /// `name_cell_geometry` needs a `ViewState` and cannot be called in a unit test, but the
    /// decision that determines the indent is confined to this one function, so a mutation that
    /// removes the cap is caught here.
    ///
    /// The side without the cap (`raw`) has **a negative remaining width at level 11**, and
    /// `draw_name_text` aborts the drawing on `right <= left` = neither the label nor the `EDIT`
    /// shows even 1px (on a real machine levels 11/12 showed nothing and level 10 showed only "…").
    #[test]
    fn a_deep_tree_indent_keeps_a_minimum_name_width() {
        const DPI: i32 = 144;
        const COL_WIDTH: i32 = 318;
        let fixed = name_cell_fixed_width(DPI as u32);
        let min_text = NAME_MIN_TEXT_WIDTH * DPI / 96;
        let indent_per = INDENT_PER_LEVEL * DPI / 96;
        // The same subtraction as the text.left / text.right of `name_cell_geometry`.
        let text_width = |indent: i32| COL_WIDTH - CELL_PADDING - fixed - indent;

        for level in 0..20i32 {
            let raw = level * indent_per;
            let indent = name_cell_indent(DPI as u32, COL_WIDTH, raw);
            assert!(
                text_width(indent) >= min_text,
                "level {level}: the remaining width after the cap fell below the minimum width"
            );
            // A hierarchy that fits keeps the plain indent (steps do not become unreadable on the
            // shallow side).
            if text_width(raw) >= min_text {
                assert_eq!(
                    indent, raw,
                    "level {level}: capped even a hierarchy that fits"
                );
            }
        }

        // The reason the cap is needed (pinned by expression to match the measurement). The loop
        // above checks that `name_cell_indent` prevents the state these 2 lines show.
        assert!(
            text_width(11 * indent_per) <= 0,
            "the plain indent of level 11 makes the remaining width 0 or below"
        );
        assert!(
            text_width(10 * indent_per) < min_text,
            "level 10 shows only \"…\""
        );
    }

    /// Even when the Name column is narrower than the fixed part + the minimum text width, the
    /// indent does not go negative (#1907).
    ///
    /// `col_width = 0` is the value passed by the side that measures the column width (`autofit`)
    /// in order to subtract `text.left`. There `level = 0`, so `text.left` does not change with or
    /// without the cap.
    #[test]
    fn a_narrow_name_column_gets_no_indent_instead_of_a_negative_one() {
        for col_width in [0, 50, 85] {
            // 85 = CELL_PADDING + fixed(41) + min_text(40) - 0
            assert_eq!(
                name_cell_indent(96, col_width, 10 * INDENT_PER_LEVEL),
                0,
                "col_width={col_width}: no indent is applied if there is no room"
            );
        }
        // It takes effect by exactly the room there is (it does not stay stuck at the lower bound).
        assert_eq!(name_cell_indent(96, 200, 10 * INDENT_PER_LEVEL), 115);
        // A hierarchy shallower than the upper limit is left as it is.
        assert_eq!(name_cell_indent(96, 200, 3 * INDENT_PER_LEVEL), 48);
    }

    /// At exactly the lower-bound width of the Name column, the whole minimum width remains for the
    /// text (#1911).
    ///
    /// Below the lower bound by 1px, the minimum width cannot be satisfied — a check that **that
    /// 1px makes the "borrowed `COL_MIN_WIDTH`" and the "lower bound of the Name cell" different
    /// things**. In the measurement (96 DPI, column width 40) they did not match here, the text
    /// width became −5, and neither the name label nor the `EDIT` showed.
    #[test]
    fn the_name_column_minimum_width_leaves_the_whole_minimum_text_width() {
        for dpi in [96u32, 120, 144, 192] {
            let d = dpi as i32;
            let min_w = name_col_min_width(dpi);
            let min_text = NAME_MIN_TEXT_WIDTH * d / 96;
            // The same subtraction as the text.left / text.right of `name_cell_geometry`.
            let text_width = |col_width: i32| {
                col_width
                    - CELL_PADDING
                    - name_cell_fixed_width(dpi)
                    - name_cell_indent(dpi, col_width, 0)
            };
            assert_eq!(
                text_width(min_w),
                min_text,
                "dpi={dpi}: the minimum width does not remain for the text at the lower-bound width"
            );
            assert!(
                text_width(min_w - 1) < min_text,
                "dpi={dpi}: the lower bound is 1px loose (the minimum width is satisfied even when narrower)"
            );
            // Even in a deep hierarchy no indent is applied at the lower-bound width (the same
            // point as the boundary of the cap, #1907).
            assert_eq!(
                name_cell_indent(dpi, min_w, 10 * INDENT_PER_LEVEL * d / 96),
                0
            );
        }
        // Pin the 96 DPI measured value by expression: 4 (padding) + 41 (fixed) + 40 (min_text).
        assert_eq!(name_col_min_width(96), 85);
    }

    /// Even when the column width is below the lower bound, the name text rectangle is not inverted
    /// (#1911).
    ///
    /// A route that cannot hold the column width remains in the tree (`col_width = client_width`),
    /// so the geometry side takes it too. An inverted rectangle is not something `draw_name_text`
    /// can simply discard; a **negative width** is passed to `CreateWindowExW` through
    /// [`inline_edit::edit_rect`] (measured: at 96 DPI and a column width of 40 the width of the
    /// `EDIT` became 0).
    ///
    /// [`inline_edit::edit_rect`]: super::super::inline_edit
    #[test]
    fn a_narrow_name_column_never_yields_an_inverted_text_rect() {
        const TEXT_LEFT: i32 = 41; // the fixed part at 96 DPI (level 0, col_x = 0)
        for col_width in 0..=120 {
            let right = name_text_right(0, col_width, TEXT_LEFT);
            assert!(
                right >= TEXT_LEFT,
                "col_width={col_width}: the rectangle inverted (right={right} < left={TEXT_LEFT})"
            );
        }
        // When there is room, the plain right edge is kept (the normalization does not bite into
        // the wide side).
        assert_eq!(name_text_right(0, 240, TEXT_LEFT), 236);
        assert_eq!(name_text_right(100, 240, TEXT_LEFT), 336);
    }

    // ---- The match range highlight of the incremental search (#1469 M2) ----

    /// The x0/x1 of [`highlight_fill_x_range`] call the measurement function exactly at the byte
    /// offsets of the match range (a pure function, a pseudo measure).
    #[test]
    fn highlight_fill_x_range_uses_the_span_boundaries() {
        // Pseudo measure: 1 byte = width 1 (assuming ASCII).
        let measure = |s: &str| s.len() as i32;
        let (x0, x1) =
            highlight_fill_x_range("kessan.txt", 0..4, 10, 300, TextAlign::Left, measure)
                .expect("there is a match");
        assert_eq!(
            (x0, x1),
            (10, 14),
            "the offset from text_left follows the match range"
        );
    }

    /// An empty range or an out-of-range one is not painted.
    #[test]
    fn highlight_fill_x_range_rejects_empty_or_out_of_bounds_spans() {
        let measure = |s: &str| s.len() as i32;
        assert_eq!(
            highlight_fill_x_range("name.txt", 2..2, 0, 300, TextAlign::Left, measure),
            None
        );
        assert_eq!(
            highlight_fill_x_range("name.txt", 0..100, 0, 300, TextAlign::Left, measure),
            None
        );
    }

    /// A grid label (`DT_CENTER`) is shifted right by the centering amount if the string fits.
    #[test]
    fn highlight_fill_x_range_centers_a_fitting_label() {
        let measure = |s: &str| s.len() as i32;
        // 10 characters (width 10) in a frame of width 100 → the left edge is 45.
        assert_eq!(
            highlight_fill_x_range("kessan.txt", 0..4, 0, 100, TextAlign::Center, measure),
            Some((45, 49))
        );
    }

    /// A string that does not fit the frame and is end-elided by `DT_END_ELLIPSIS` (a folder name,
    /// etc.) is drawn from the left edge even when centered. The match range is cut at the visible
    /// part to the left of the ellipsis, and is not painted if it hits only the invisible part.
    /// Applying the centering correction as it is would shift it left of the left edge and paint a
    /// different character (#1469 self-review).
    #[test]
    fn highlight_fill_x_range_clips_an_end_ellipsized_label() {
        let measure = |s: &str| s.len() as i32;
        let long = "a-very-long-folder-name-kessan-2026"; // 35 characters, the frame is 20
        for align in [TextAlign::Left, TextAlign::Center] {
            // A match at the head starts from the left edge.
            assert_eq!(
                highlight_fill_x_range(long, 0..6, 0, 20, align, measure),
                Some((0, 6)),
                "{align:?}"
            );
            // A match straddling the ellipsis (width 3) is cut at 20 - 3 = 17.
            assert_eq!(
                highlight_fill_x_range(long, 12..23, 0, 20, align, measure),
                Some((12, 17)),
                "{align:?}"
            );
            // A match that hits only the part invisible because of the elision is not painted.
            assert_eq!(
                highlight_fill_x_range(long, 24..30, 0, 20, align, measure),
                None,
                "{align:?}"
            );
        }
    }

    /// If the line box is lower than the cell, the band is placed at the vertical center of the
    /// cell with the height of the line (#2325).
    #[test]
    fn highlight_band_y_centers_line_in_cell() {
        // A line height of 16 in the cell 0..24 (center 12) → 4..20.
        assert_eq!(highlight_band_y(0, 24, 16), (4, 20));
        // Even if the top of the cell is not 0, the center is the basis (100..124 → 104..120).
        assert_eq!(highlight_band_y(100, 124, 16), (104, 120));
        // If the line height is odd, the truncated half is moved up, so the remaining 1px goes to
        // the lower side (12 - 7 = 5).
        assert_eq!(highlight_band_y(0, 24, 15), (5, 20));
    }

    /// If the line box is taller than the cell, the band is cut at the top and bottom of the cell
    /// and becomes exactly the cell. The fill and the high-contrast underline use the same band, so
    /// the bottom edge of the underline also aligns with the bottom edge of the cell (#2325).
    #[test]
    fn highlight_band_y_clips_to_cell_when_line_is_taller() {
        assert_eq!(highlight_band_y(0, 24, 30), (0, 24));
        assert_eq!(highlight_band_y(100, 110, 25), (100, 110));
    }

    /// The grid label rectangle is itself the one-line line box of the font chosen for drawing
    /// (`state.font`) (#2329). On that premise, `draw_grid_cell` uses the top and bottom edges of
    /// the rectangle as they are for the band of the match range (it does not go through
    /// [`highlight_band_y`]). It fails in either of the following cases, and in both the band
    /// drifts off the line box of the text:
    ///
    /// - only the height of the rectangle was widened / narrowed (the band stretches and shrinks to
    ///   the rectangle and drifts from the line of text; depending on the alignment, the position
    ///   of the text moves too),
    /// - the row height of the label (`state.label`) was measured from a font different from the
    ///   one used for drawing.
    ///
    /// As long as the heights match, a single-line label fills the rectangle regardless of the
    /// alignment, so the format ([`grid_label_format`]) is not tied down here.
    #[test]
    fn a_grid_label_rect_is_one_line_box_of_the_drawn_font() {
        use crate::presentation::itemviews::item_list_view::ItemListView;
        use crate::presentation::theme::Theme;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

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
        .expect("failed to create the verification window");
        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("failed to create the list view");

        let (label_h, drawn_line_h) = unsafe {
            let state = state_mut(view.get_handle()).expect("state exists right after creation");
            let cell = Rect {
                x: 10,
                y: 20,
                width: 120,
                height: 200,
            };
            let label = grid_label_rect(state, cell);
            // As in drawing (`paint`), measure the height of one line on a DC that has selected
            // `state.font`.
            let hdc = CreateCompatibleDC(None);
            let old = SelectObject(hdc, HGDIOBJ(state.font.0));
            let lh = crate::presentation::text_draw::line_height(hdc);
            SelectObject(hdc, old);
            let _ = DeleteDC(hdc);
            (label.bottom - label.top, lh)
        };
        drop(view);
        unsafe {
            let _ = DestroyWindow(host);
        }

        assert!(drawn_line_h > 0, "the row height was not measured");
        assert_eq!(
            label_h, drawn_line_h,
            "the label rectangle height differs from one line of the drawing font = the rectangle cannot be used as the band"
        );
    }

    /// The result of drawing one Name cell in [`highlight_fill_lands_under_matched_chars`].
    struct NameCellShot {
        /// The pixels of the 32bpp DIB, lined up from top to bottom (rearranged into the same
        /// 0x00BBGGRR as `COLORREF`).
        pixels: Vec<COLORREF>,
        /// The x range of the match range (the same geometry as the real drawing; `None` when drawn
        /// without a highlight).
        span_x: Option<(i32, i32)>,
        /// The vertical range of the band of the match range (the same [`highlight_band_y`] as
        /// `draw_name_text`. The fill is this range, and the HC underline is the bottom 2px of it).
        /// It is made from the same function as the drawing, so what the pixel test protects is
        /// "the drawing uses this band", and the correctness of the band's expression itself is
        /// carried by the pure-function tests `highlight_band_y_*`.
        band_y: (i32, i32),
    }

    impl NameCellShot {
        const WIDTH: i32 = 400;
        const HEIGHT: i32 = 40;

        fn at(&self, x: i32, y: i32) -> COLORREF {
            self.pixels[(y * Self::WIDTH + x) as usize]
        }
    }

    /// The ground color (a sentinel to tell it apart from places that were not drawn).
    const SHOT_GROUND: COLORREF = COLORREF(0x00FF_FFFF);
    /// The text color of the name.
    const SHOT_TEXT: COLORREF = COLORREF(0x0000_0000);

    /// Draws `name` with `draw_name_text` using the font, palette and matcher of `state` as they
    /// are, and returns the pixels.
    ///
    /// The drawing target is a memory DC + a 32bpp DIB section that does not depend on the screen
    /// DC (it is not affected by the color depth of the screen, a lock or sleep).
    unsafe fn shoot_name_cell(state: &super::ViewState, name: &str, rect: RECT) -> NameCellShot {
        use windows::Win32::Graphics::Gdi::{
            BACKGROUND_MODE, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection,
            CreateSolidBrush, DIB_RGB_COLORS, FillRect, GdiFlush, SetBkMode, SetTextColor,
            TRANSPARENT,
        };
        unsafe {
            let memdc = CreateCompatibleDC(None);
            assert!(!memdc.is_invalid(), "failed to create the memory DC");
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: NameCellShot::WIDTH,
                    // A top-down DIB (so that it can be indexed without caring about the direction
                    // of the scan lines).
                    biHeight: -NameCellShot::HEIGHT,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dib = CreateDIBSection(Some(memdc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .expect("failed to create the DIB");
            let old_bmp = SelectObject(memdc, dib.into());
            let old_font = SelectObject(memdc, HGDIOBJ(state.font.0));
            // Draw with a transparent background, as in the real drawing (`paint`). Left at the
            // default OPAQUE, `DrawTextW` would paint a white background rectangle over the line
            // box of the text and erase the fill of the match range laid just before.
            SetBkMode(memdc, BACKGROUND_MODE(TRANSPARENT.0));

            let ground = CreateSolidBrush(SHOT_GROUND);
            let full = RECT {
                left: 0,
                top: 0,
                right: NameCellShot::WIDTH,
                bottom: NameCellShot::HEIGHT,
            };
            let _ = FillRect(memdc, &full, ground);
            let _ = DeleteObject(ground.into());

            // The name fits the width, so there is no middle ellipsis = `name` is the string drawn
            // as it is.
            let span_x =
                search_highlight_x_range(memdc, state, name, name, rect, TextAlign::Left, true);
            SetTextColor(memdc, SHOT_TEXT);
            draw_name_text(memdc, state, name, name, rect, false, SHOT_TEXT, true);

            let band_y = highlight_band_y(
                rect.top,
                rect.bottom,
                crate::presentation::text_draw::line_height(memdc),
            );

            let _ = GdiFlush();
            let raw = std::slice::from_raw_parts(
                bits as *const u32,
                (NameCellShot::WIDTH * NameCellShot::HEIGHT) as usize,
            );
            // The DIB is 0x00RRGGBB and COLORREF is 0x00BBGGRR.
            let pixels = raw
                .iter()
                .map(|&p| COLORREF(((p & 0xFF) << 16) | (p & 0xFF00) | ((p >> 16) & 0xFF)))
                .collect();

            SelectObject(memdc, old_font);
            SelectObject(memdc, old_bmp);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(memdc);

            NameCellShot {
                pixels,
                span_x,
                band_y,
            }
        }
    }

    /// On **the real drawing route**, the area behind the match range is the `search_match_fill`
    /// color and the margin outside the range is the ground color (in high contrast it is not
    /// painted, and a text-color underline is drawn instead). The tests of the pure function
    /// ([`highlight_fill_x_range`]) alone cannot protect that `draw_name_text` actually calls it,
    /// so here `draw_name_text` is called directly using the state of a real view made with
    /// `ItemListView::new`.
    ///
    /// The palette is fixed, cut off from the OS settings. `Theme::new` reads the high-contrast
    /// state of the real machine, so running with a contrast theme enabled on the OS fell to the
    /// underline route, and the check that expects a fill failed by picking up the text-color
    /// underline drawn at the bottom edge of the band.
    ///
    /// The ink of the text (including the ClearType edges) is excluded as the places where the
    /// pixel of the same cell **drawn without a highlight** is not the ground color. Looking at a
    /// fixed single pixel would hit the glyph depending on the font and DPI. The premise is "a
    /// pixel that rounds to coverage 0 on a white ground also has coverage 0 over the fill color"
    /// (if there were a pixel whose rounding of a tiny coverage changes with the ground color
    /// because of ClearType's gamma correction, that pixel would escape the check).
    #[test]
    fn highlight_fill_lands_under_matched_chars() {
        use crate::application::incremental_matcher::{IncrementalMatchMode, IncrementalMatcher};
        use crate::presentation::itemviews::item_list_view::ItemListView;
        use crate::presentation::theme::Theme;
        use std::sync::Arc;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

        const FILL: COLORREF = COLORREF(0x007A_E2FF);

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
        .expect("failed to create the verification window");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("failed to create the list view");

        let orig_name = "kessan.txt";
        let matcher = Arc::new(IncrementalMatcher::new(
            "kess",
            None,
            IncrementalMatchMode::Prefix,
        ));
        assert_eq!(
            matcher.match_span(orig_name),
            Some(0..4),
            "premise: the match range is the first 4 bytes"
        );

        let rect = RECT {
            left: 10,
            top: 0,
            right: 300,
            bottom: 24,
        };

        let (plain, filled, underlined) = unsafe {
            let state = state_mut(view.get_handle()).expect("state exists right after creation");
            state.palette.search_match_fill = FILL;

            state.search_highlight = None;
            state.palette.high_contrast = false;
            let plain = shoot_name_cell(state, orig_name, rect);

            state.search_highlight = Some(matcher);
            let filled = shoot_name_cell(state, orig_name, rect);

            state.palette.high_contrast = true;
            let underlined = shoot_name_cell(state, orig_name, rect);

            (plain, filled, underlined)
        };
        drop(view);
        unsafe {
            let _ = DestroyWindow(host);
        }

        assert_eq!(
            plain.span_x, None,
            "premise: no range comes out without a highlight"
        );
        let (x0, x1) = filled
            .span_x
            .expect("there is a match, so a range comes out");
        assert_eq!(
            underlined.span_x,
            Some((x0, x1)),
            "premise: the geometry does not depend on the color scheme"
        );
        let (y_top, y_bottom) = filled.band_y;
        assert!(
            x0 < x1 && y_top + 2 < y_bottom && x1 < rect.right,
            "premise: the band is not collapsed x0={x0} x1={x1} y={y_top}..{y_bottom}"
        );
        // Look only at pixels with no ink (that remain the ground color when drawn without a
        // highlight).
        let ink_free = |x: i32, y: i32| plain.at(x, y) == SHOT_GROUND;

        // Fill: inside the band of the match range everything except ink is the fill color, and to
        // the right of the range (the rest of the name and the margin after it) everything except
        // ink is the ground color.
        let mut inside = 0;
        let mut outside = 0;
        for y in y_top..y_bottom {
            for x in x0..x1 {
                if ink_free(x, y) {
                    inside += 1;
                    assert_eq!(
                        filled.at(x, y),
                        FILL,
                        "the area behind the match range is not the search_match_fill color (x={x}, y={y})"
                    );
                }
            }
            for x in x1..rect.right {
                if ink_free(x, y) {
                    outside += 1;
                    assert_eq!(
                        filled.at(x, y),
                        SHOT_GROUND,
                        "outside the match range is not the ground color (x={x}, y={y})"
                    );
                }
            }
        }
        assert!(
            inside > 0 && outside > 0,
            "no pixel was verified (inside={inside}, outside={outside})"
        );

        // High contrast: nothing is painted, and a text-color underline of the width of the match
        // range is drawn at the bottom 2px of the band.
        for y in y_top..y_bottom {
            let on_underline = y >= y_bottom - 2;
            for x in x0..x1 {
                if on_underline {
                    assert_eq!(
                        underlined.at(x, y),
                        SHOT_TEXT,
                        "the high-contrast underline is not under the match range (x={x}, y={y})"
                    );
                } else if ink_free(x, y) {
                    assert_eq!(
                        underlined.at(x, y),
                        SHOT_GROUND,
                        "the match range is painted in high contrast (x={x}, y={y})"
                    );
                }
            }
            for x in x1..rect.right {
                if ink_free(x, y) {
                    assert_eq!(
                        underlined.at(x, y),
                        SHOT_GROUND,
                        "something is drawn outside the match range in high contrast (x={x}, y={y})"
                    );
                }
            }
        }
    }

    /// During a mark search (#2293 M2, `search_highlight_marked_only`), the match places of
    /// unchecked rows are rejected before the measurement, and checked rows are painted. If the
    /// flag is false, even unchecked rows are painted (the behavior of M1).
    #[test]
    fn highlight_skips_unmarked_rows_in_marked_only() {
        use crate::application::incremental_matcher::{IncrementalMatchMode, IncrementalMatcher};
        use crate::presentation::itemviews::item_list_view::ItemListView;
        use crate::presentation::theme::Theme;
        use std::sync::Arc;
        use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC, SelectObject};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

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
        .expect("failed to create the verification window");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("failed to create the list view");

        let orig_name = "kessan.txt";
        let matcher = Arc::new(IncrementalMatcher::new(
            "kess",
            None,
            IncrementalMatchMode::Prefix,
        ));
        let rect = RECT {
            left: 10,
            top: 0,
            right: 300,
            bottom: 24,
        };

        let result = unsafe {
            let state = state_mut(view.get_handle()).expect("state exists right after creation");
            state.search_highlight = Some(matcher);

            let screen = GetDC(None);
            let old_font = SelectObject(screen, HGDIOBJ(state.font.0));

            // Flag false: painted even when unchecked (as in M1).
            state.search_highlight_marked_only = false;
            let unmarked_off = search_highlight_x_range(
                screen,
                state,
                orig_name,
                orig_name,
                rect,
                TextAlign::Left,
                false,
            );

            // Flag true, unchecked: None before the measurement.
            state.search_highlight_marked_only = true;
            let unmarked_on = search_highlight_x_range(
                screen,
                state,
                orig_name,
                orig_name,
                rect,
                TextAlign::Left,
                false,
            );

            // Flag true, checked: painted.
            let marked_on = search_highlight_x_range(
                screen,
                state,
                orig_name,
                orig_name,
                rect,
                TextAlign::Left,
                true,
            );

            SelectObject(screen, old_font);
            ReleaseDC(None, screen);

            (unmarked_off, unmarked_on, marked_on)
        };
        unsafe {
            let _ = DestroyWindow(host);
        }

        let (unmarked_off, unmarked_on, marked_on) = result;
        assert!(
            unmarked_off.is_some(),
            "with the flag false, unchecked rows are painted too (the behavior of M1)"
        );
        assert!(
            unmarked_on.is_none(),
            "unchecked rows must not be painted during a mark search"
        );
        assert!(
            marked_on.is_some(),
            "checked rows are painted even during a mark search"
        );
    }

    /// Even if only `marked_only` is changed with the same matcher, the state is updated (it is not
    /// swallowed as a no-op).
    #[test]
    fn set_search_highlight_updates_on_flag_change_only() {
        use crate::application::incremental_matcher::{IncrementalMatchMode, IncrementalMatcher};
        use crate::presentation::itemviews::item_list_view::ItemListView;
        use crate::presentation::theme::Theme;
        use std::sync::Arc;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        use windows::core::{PCWSTR, w};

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
        .expect("failed to create the verification window");

        let theme = Theme::new(&None);
        let view = ItemListView::new(host, 1, &theme).expect("failed to create the list view");

        let matcher = Arc::new(IncrementalMatcher::new(
            "kess",
            None,
            IncrementalMatchMode::Prefix,
        ));
        view.set_search_highlight(Some(matcher.clone()), false);
        unsafe {
            let state = state_mut(view.get_handle()).expect("state exists right after creation");
            assert!(
                !state.search_highlight_marked_only,
                "premise: the flag is false"
            );
        }

        // Change only marked_only to true, keeping the same matcher.
        view.set_search_highlight(Some(matcher.clone()), true);
        unsafe {
            let state = state_mut(view.get_handle()).expect("state exists");
            assert!(
                state.search_highlight_marked_only,
                "a change of marked_only should be reflected even with the same matcher"
            );
            assert!(
                Arc::ptr_eq(
                    state
                        .search_highlight
                        .as_ref()
                        .expect("the matcher stays attached"),
                    &matcher
                ),
                "the matcher was not changed, so the same one should remain"
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }
}
