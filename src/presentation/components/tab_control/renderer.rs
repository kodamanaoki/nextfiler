use super::scroll::{self, ScrollDir};
use super::state::{TabDropTarget, TabHoverTarget, TabItem, TabLayout, TabState};
use super::{drag, new_tab_button, spinner};
use crate::presentation::constants::layout::{
    TAB_CORNER_RADIUS, TAB_NEW_BUTTON_GLYPH_SIZE, TAB_SCROLL_GLYPH_SIZE,
};
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::glyph_icon;
use crate::presentation::motion;
use crate::presentation::theme::TabColors;
use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{
    BS_SOLID, BeginPaint, BeginPath, BitBlt, CombineRgn, CreateCompatibleBitmap,
    CreateCompatibleDC, CreatePen, CreateRectRgn, CreateRoundRectRgn, CreateSolidBrush, DT_CENTER,
    DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, EndPaint,
    EndPath, ExtCreatePen, FillRect, FillRgn, FrameRect, HDC, HFONT, HRGN, IntersectClipRect,
    LOGBRUSH, LineTo, MoveToEx, PAINTSTRUCT, PS_ENDCAP_ROUND, PS_ENDCAP_SQUARE, PS_GEOMETRIC,
    PS_JOIN_MITER, PS_SOLID, RGN_OR, RestoreDC, SRCCOPY, SaveDC, SelectObject, SetBkMode,
    SetTextColor, StrokePath, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx, GetClientRect};

/// Material needed to draw one tab that is not tied to the tab itself.
///
/// In addition to colors, font and DPI, it carries the GDI+ drawing surface (rounded corners and
/// the spinner) and the spinner's frame number. It is assembled once per `WM_PAINT` and reused for
/// all tabs (creating an [`AaCanvas`] per row would add creation cost).
pub(crate) struct DrawContext<'a> {
    pub(crate) colors: &'a TabColors,
    pub(crate) font: HFONT,
    pub(crate) dpi: u32,
    /// `None` when GDI+ is unavailable. The caller falls back to GDI drawing.
    pub(crate) canvas: Option<&'a AaCanvas>,
    /// Frame number of the loading spinner (#679).
    pub(crate) spinner_phase: u32,
}

/// The strength of hover applied to one tab (0..=1).
///
/// Normally this is the hover fade (#682), but **only the tab targeted by the right-click menu is
/// held at the maximum even after the pointer has left** (#1734). When the popup takes the
/// capture, `WM_MOUSELEAVE` reaches the tab bar and the hover disappears, so without this, at the
/// moment of choosing "Close Other Tabs" / "Close Tabs to the Left" / "Close Tabs to the Right",
/// nothing on screen would show which tab is the base.
///
/// Applying it to the selected tab changes nothing visible, since [`draw_tab`] prefers the
/// selection color — there the emphasis of the selection itself is the marker.
pub(crate) fn tab_hover_alpha(state: &TabState, index: usize) -> f32 {
    if state.menu_target == Some(index) {
        return 1.0;
    }
    state.hover.alpha(TabHoverTarget::Tab(index))
}

/// WM_PAINT handler. Draws all tabs with double buffering.
pub(crate) unsafe fn paint(window: HWND, state: &TabState) -> LRESULT {
    unsafe {
        let mut client_rect = RECT::default();
        let _ = GetClientRect(window, &mut client_rect);
        let width = client_rect.right;
        let height = client_rect.bottom;

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);

        // Double buffering (prevents flicker)
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, width, height);
        let old_bmp = SelectObject(mem_dc, bmp.into());

        // Fill the whole background
        let bg_brush = CreateSolidBrush(state.colors.tab_normal_bg);
        let _ = FillRect(mem_dc, &client_rect, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        // Finish drawing the contents before `mem_dc` is deleted. The GDI+ drawing surface
        // (`AaCanvas`) is tied to the HDC, and keeping it alive past `DeleteDC` would touch an
        // invalid DC on release, so it is confined here.
        paint_into(mem_dc, state, client_rect);

        // Copy mem_dc → hdc
        let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(window, &ps);
        LRESULT(0)
    }
}

/// Draws the contents of the tab bar (all tabs and the tab bar's attachments) into the buffer DC
/// (`hdc`).
///
/// Tabs are drawn **only inside the viewport**. With horizontal scrolling (#1257) the tab strip
/// continues beyond the viewport, so drawing without clipping would cover the chevrons and the +
/// button. The attachments are drawn after removing the clip.
unsafe fn paint_into(hdc: HDC, state: &TabState, client: RECT) {
    unsafe {
        // Create the GDI+ drawing surface **after** setting the clip (`Graphics` inherits the clip
        // of the HDC at creation time, so setting it later does not affect the spinner's arc).
        let saved = SaveDC(hdc);
        let _ = IntersectClipRect(
            hdc,
            state.geometry.viewport_left,
            client.top,
            state.geometry.viewport_right,
            client.bottom,
        );
        paint_tabs(hdc, state);
        paint_cross_drop_slot(hdc, state, client);
        let _ = RestoreDC(hdc, saved);

        // The tab bar's attachments (chevrons #1257 / + button #679) are outside the clip.
        let canvas = AaCanvas::new(hdc);
        let ctx = draw_context(state, canvas.as_ref());
        if state.geometry.overflow {
            for dir in [ScrollDir::Left, ScrollDir::Right] {
                draw_scroll_button(
                    hdc,
                    &scroll::button_rect(dir, state.client_width, state.dpi),
                    dir,
                    state.hover.alpha(TabHoverTarget::Scroll(dir)),
                    scroll::can_scroll(&state.geometry, state.scroll_x, dir),
                    &ctx,
                );
            }
        }
        draw_new_tab_button(
            hdc,
            &new_tab_button::rect_for(
                &state.layouts,
                &state.geometry,
                state.client_width,
                state.dpi,
            ),
            // While a tab from the opposite pane is carried onto the + (the duplicate of #1417), it
            // is shown with the same look as hover.
            if state.cross_drop_hint == Some(TabDropTarget::NewTab) {
                1.0
            } else {
                state.hover.alpha(TabHoverTarget::NewTab)
            },
            &ctx,
        );
    }
}

/// Draws a vertical line at the insertion position of a tab carried from the opposite pane
/// (#1417).
///
/// No indicator is drawn for reordering (#901) because the grabbed tab would overlap the line;
/// across panes the grabbed tab is not in this tab bar, so the line is visible as is.
unsafe fn paint_cross_drop_slot(hdc: HDC, state: &TabState, client: RECT) {
    let Some(TabDropTarget::Slot(slot)) = state.cross_drop_hint else {
        return;
    };
    let Some(x) = cross_drop_line_x(state, slot) else {
        return;
    };
    let width = super::layout::scale(2, state.dpi).max(1);
    let rect = RECT {
        left: x - width / 2,
        top: client.top,
        right: x - width / 2 + width,
        bottom: client.bottom,
    };
    unsafe {
        let brush = CreateSolidBrush(state.colors.tab_selected_text_color);
        let _ = FillRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// The x (client coordinates) of the vertical line for slot `slot`. At the end, the right edge of
/// the last tab; with no tabs, the left edge of the visible range.
pub(crate) fn cross_drop_line_x(state: &TabState, slot: usize) -> Option<i32> {
    match state.layouts.get(slot) {
        Some(layout) => Some(layout.tab_rect.left),
        None => Some(
            state
                .layouts
                .last()
                .map_or(state.geometry.viewport_left, |l| l.tab_rect.right),
        ),
    }
}

/// Draws the tabs inside the viewport (the caller has set the clip).
unsafe fn paint_tabs(hdc: HDC, state: &TabState) {
    unsafe {
        // The anti-aliased drawing surface for the rounded backplate and the spinner. Create just
        // one and reuse it.
        let canvas = AaCanvas::new(hdc);
        let ctx = draw_context(state, canvas.as_ref());

        // During a drag reorder (#901), repack the tabs that are not grabbed into the "order after
        // the drop", and make only the grabbed tab follow the pointer and draw it last (on top of
        // the other tabs). While it is carried over the opposite pane's tab bar or the right edge
        // of the list (#1417 / #1497) it is not a reorder, so the grabbed tab is drawn back at its
        // original position (so the drop target does not appear to be in its own tab bar).
        let dragging = state
            .drag
            .as_ref()
            .filter(|d| !d.is_carried_out())
            .map(|d| {
                let target = drag::drop_index(&state.layouts, d.index, d.dx, &state.geometry);
                (
                    d.index,
                    drag::clamp_offset(&state.layouts, d.index, d.dx, &state.geometry),
                    drag::slide_offsets(&state.layouts, d.index, target),
                )
            });

        // Draw each tab
        for (i, layout) in state.layouts.iter().enumerate() {
            if let Some((dragged, _, _)) = &dragging
                && *dragged == i
            {
                continue;
            }
            if let Some(item) = state.items.get(i) {
                let is_selected = state.selected_index == Some(i);
                let hover_alpha = tab_hover_alpha(state, i);
                let close_alpha = state.close_hover.alpha(i);
                let offset = dragging.as_ref().map_or(0, |(_, _, offsets)| offsets[i]);
                let slid = drag::offset_layout(layout, offset);
                draw_tab(
                    hdc,
                    &slid,
                    item,
                    is_selected,
                    hover_alpha,
                    close_alpha,
                    &ctx,
                );
            }
        }

        if let Some((dragged, dx, _)) = dragging
            && let (Some(layout), Some(item)) =
                (state.layouts.get(dragged), state.items.get(dragged))
        {
            // While grabbed, draw it as hovered so it looks lifted off the background (the selected
            // tab stays as is, since `draw_tab` prefers the selection color). The hover of the ×
            // button is not shown.
            draw_tab(
                hdc,
                &drag::offset_layout(layout, dx),
                item,
                state.selected_index == Some(dragged),
                1.0,
                0.0,
                &ctx,
            );
        }
    }
}

fn draw_context<'a>(state: &'a TabState, canvas: Option<&'a AaCanvas>) -> DrawContext<'a> {
    DrawContext {
        colors: &state.colors,
        font: state.font,
        dpi: state.dpi,
        canvas,
        spinner_phase: state.spinner_phase,
    }
}

/// Draws one tab with GDI.
///
/// - `is_selected`: the selected tab (the bottom separator line is not drawn)
/// - `hover_alpha`: the strength of hover applied to the tab body (0..=1, #682)
/// - `close_alpha`: the strength of hover applied to the × button (0..=1, #682)
pub(crate) unsafe fn draw_tab(
    hdc: HDC,
    layout: &TabLayout,
    item: &TabItem,
    is_selected: bool,
    hover_alpha: f32,
    close_alpha: f32,
    ctx: &DrawContext,
) {
    let (colors, font, dpi) = (ctx.colors, ctx.font, ctx.dpi);
    let is_hovered = hover_alpha > 0.0;
    unsafe {
        // Tab background. Hover moves from the tab bar's background toward the hover color (#682).
        // The selected tab stays on the selection surface even when hovered (the treatment since
        // #679).
        let bg_color = if is_selected {
            colors.tab_selected_bg
        } else {
            motion::lerp_color(colors.tab_normal_bg, colors.tab_hover_bg, hover_alpha)
        };
        let bg_brush = CreateSolidBrush(bg_color);

        // In high contrast (#905) the rounded top corners are dropped, and hover is shown with a
        // 1px frame instead of a fill. Only the selected tab is painted with a fill
        // (`COLOR_HIGHLIGHT`) — the background and the layer are the same color, so without
        // creating a fill it would be impossible to tell which tab is selected. The text and the ×
        // switch to `tab_selected_text_color`.
        if colors.high_contrast {
            let _ = FillRect(hdc, &layout.tab_rect, bg_brush);
            if is_hovered && !is_selected {
                let hover_brush = CreateSolidBrush(colors.hover_stroke);
                let _ =
                    windows::Win32::Graphics::Gdi::FrameRect(hdc, &layout.tab_rect, hover_brush);
                let _ = DeleteObject(hover_brush.into());
            }
        } else if is_selected || is_hovered {
            // Rounded corners on the top edge only: OR-combine the rounded region and the bottom
            // rectangle
            let radius = TAB_CORNER_RADIUS * dpi as i32 / 96;
            let diameter = radius * 2;
            let r = &layout.tab_rect;
            let round_rgn: HRGN =
                CreateRoundRectRgn(r.left, r.top, r.right, r.bottom, diameter, diameter);
            let bottom_rgn: HRGN = CreateRectRgn(r.left, r.bottom - radius, r.right, r.bottom);
            let combined_rgn: HRGN = CreateRectRgn(0, 0, 0, 0);
            let _ = CombineRgn(
                Some(combined_rgn),
                Some(round_rgn),
                Some(bottom_rgn),
                RGN_OR,
            );
            let _ = FillRgn(hdc, combined_rgn, bg_brush);
            let _ = DeleteObject(round_rgn.into());
            let _ = DeleteObject(bottom_rgn.into());
            let _ = DeleteObject(combined_rgn.into());
        } else {
            let _ = FillRect(hdc, &layout.tab_rect, bg_brush);
        }
        let _ = DeleteObject(bg_brush.into());

        // Bottom separator line (not drawn for the selected tab)
        if !is_selected {
            let sep_pen = CreatePen(PS_SOLID, 1, colors.tab_separator_color);
            let old_pen = SelectObject(hdc, sep_pen.into());
            let _ = MoveToEx(hdc, layout.tab_rect.left, layout.tab_rect.bottom - 1, None);
            let _ = LineTo(hdc, layout.tab_rect.right, layout.tab_rect.bottom - 1);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(sep_pen.into());
        }

        // Color coding of the tab (#1437). It is drawn **after** the bottom separator line and
        // covers the line. It is drawn on the selected tab too (so that the selection does not
        // hide the color). In high contrast `TabColors::accent_for` always returns `None`, so it
        // is not drawn.
        if let Some(color) = item.color
            && let Some(accent) = colors.accent_for(color)
        {
            let height = ((3 * dpi as i32) / 96).max(1);
            let accent_rect = RECT {
                left: layout.tab_rect.left,
                top: layout.tab_rect.bottom - height,
                right: layout.tab_rect.right,
                bottom: layout.tab_rect.bottom,
            };
            let accent_brush = CreateSolidBrush(accent);
            let _ = FillRect(hdc, &accent_rect, accent_brush);
            let _ = DeleteObject(accent_brush.into());
        }

        // While listing (#679), draw the spinner instead of the icon. The folder icon is left in
        // place, so once it completes and `loading` is cleared it returns to the original picture
        // as is.
        if item.loading {
            draw_spinner(hdc, &layout.icon_rect, ctx);
        } else if let Some(icon) = item.icon
            && !icon.is_invalid()
        {
            let icon_w = layout.icon_rect.right - layout.icon_rect.left;
            let icon_h = layout.icon_rect.bottom - layout.icon_rect.top;
            let _ = DrawIconEx(
                hdc,
                layout.icon_rect.left,
                layout.icon_rect.top,
                icon,
                icon_w,
                icon_h,
                0,
                None,
                DI_NORMAL,
            );
        }

        // Text drawing
        if !font.is_invalid() {
            SelectObject(hdc, font.into());
        }
        let _ = SetBkMode(hdc, TRANSPARENT);
        // The selected tab is drawn in a text color that suits its own background. In light/dark it
        // has the same value as a normal tab (#905).
        let text_color = if is_selected {
            colors.tab_selected_text_color
        } else {
            colors.tab_text_color
        };
        let _ = SetTextColor(hdc, text_color);
        let mut text_rect = layout.text_rect;
        let _ = crate::presentation::text_draw::draw_text(
            hdc,
            &item.caption,
            &mut text_rect,
            DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        // Draw the × button. On the selected tab it is aligned to the same color as the text (to
        // keep it from sinking into the selection surface in high contrast. In light/dark it stays
        // the auxiliary color to preserve the previous look, #905).
        let close_base = if is_selected && colors.high_contrast {
            colors.tab_selected_text_color
        } else {
            colors.tab_close_normal_color
        };
        if item.locked {
            // While locked (#1395) the tab cannot be closed, so draw a padlock instead of the ×.
            // Pressing it does not close the tab, so neither the hover surface (backplate) nor the
            // shift toward the warning color is shown — it has the same color as the × in the
            // normal state and always looks still.
            let size =
                glyph_icon::round_size(layout.close_btn_rect.right - layout.close_btn_rect.left);
            let font = glyph_icon::icon_font(size);
            let old = SelectObject(hdc, font.into());
            let _ = SetTextColor(hdc, close_base);
            let glyph = String::from_utf16_lossy(&[glyph_icon::glyph::LOCK]);
            let mut rect = layout.close_btn_rect;
            let _ = crate::presentation::text_draw::draw_text(
                hdc,
                &glyph,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(hdc, old);
        } else {
            // Shift toward the warning color by the strength of hover (#682). In high contrast the
            // fade is stopped and `close_alpha` takes only 0 or 1, so even with interpolation it
            // stays the previous two colors.
            let close_color =
                motion::lerp_color(close_base, colors.tab_close_hover_color, close_alpha);
            draw_close_button(hdc, &layout.close_btn_rect, close_color, dpi);
        }
    }
}

/// Draws the new-tab (+) button (#679).
///
/// Following the command bar's `AppBarButton` (#677), in the normal state it draws neither frame
/// nor fill and blends into the tab bar. Only on hover does it lay a rounded backplate and put the
/// Fluent `Add` glyph on top of it. In high contrast (#905) it is shown with a 1px frame instead of
/// a fill — the same treatment as tab hover.
pub(crate) unsafe fn draw_new_tab_button(
    hdc: HDC,
    rect: &RECT,
    hover_alpha: f32,
    ctx: &DrawContext,
) {
    unsafe {
        draw_bar_button(
            hdc,
            rect,
            glyph_icon::glyph::ADD,
            TAB_NEW_BUTTON_GLYPH_SIZE,
            ctx.colors.tab_text_color,
            hover_alpha,
            ctx,
        );
    }
}

/// Draws a horizontal-scroll chevron (#1257).
///
/// Its look is built the same way as the + button. The side that can scroll no further is drawn in
/// a faded color to show that pressing does nothing (the hover backplate is not shown either — the
/// caller drops the strength to 0).
pub(crate) unsafe fn draw_scroll_button(
    hdc: HDC,
    rect: &RECT,
    dir: ScrollDir,
    hover_alpha: f32,
    is_enabled: bool,
    ctx: &DrawContext,
) {
    let glyph = match dir {
        ScrollDir::Left => glyph_icon::glyph::CHEVRON_LEFT,
        ScrollDir::Right => glyph_icon::glyph::CHEVRON_RIGHT,
    };
    let color = if is_enabled {
        ctx.colors.tab_text_color
    } else {
        ctx.colors.tab_disabled_text_color
    };
    unsafe {
        draw_bar_button(
            hdc,
            rect,
            glyph,
            TAB_SCROLL_GLYPH_SIZE,
            color,
            if is_enabled { hover_alpha } else { 0.0 },
            ctx,
        );
    }
}

/// Common drawing for the tab bar's attached buttons (+ / chevron).
///
/// In the normal state it draws neither frame nor fill and blends into the tab bar; only on hover
/// does it lay a rounded backplate and put the glyph on it. In high contrast (#905) it is a 1px
/// frame instead of a fill — the same treatment as tab hover.
unsafe fn draw_bar_button(
    hdc: HDC,
    rect: &RECT,
    glyph: u16,
    glyph_size: i32,
    color: COLORREF,
    hover_alpha: f32,
    ctx: &DrawContext,
) {
    unsafe {
        let colors = ctx.colors;
        if hover_alpha > 0.0 {
            if colors.high_contrast {
                let brush = CreateSolidBrush(colors.hover_stroke);
                let _ = FrameRect(hdc, rect, brush);
                let _ = DeleteObject(brush.into());
            } else {
                // Move from the tab bar's background toward the hover color (#682). The tab bar is
                // filled with `tab_normal_bg`, so the background color is known and interpolation
                // is enough (it is not glass).
                let fill =
                    motion::lerp_color(colors.tab_normal_bg, colors.tab_hover_bg, hover_alpha);
                let radius = TAB_CORNER_RADIUS * ctx.dpi as i32 / 96;
                match ctx.canvas {
                    Some(canvas) => canvas.fill_round_rect(*rect, radius, fill),
                    None => {
                        let brush = CreateSolidBrush(fill);
                        let _ = FillRect(hdc, rect, brush);
                        let _ = DeleteObject(brush.into());
                    }
                }
            }
        }

        // No HICON is created; draw with the icon font as is (the same as the breadcrumb chevron
        // #676).
        let glyph_px = glyph_icon::round_size(glyph_size * ctx.dpi as i32 / 96);
        let old_font = SelectObject(hdc, glyph_icon::icon_font(glyph_px).into());
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, color);
        let mut glyph_rect = *rect;
        let _ = crate::presentation::text_draw::draw_text(
            hdc,
            &String::from_utf16_lossy(&[glyph]),
            &mut glyph_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old_font);
    }
}

/// Draws the loading spinner (#679) inside `icon_rect`.
///
/// When GDI+ is available it is an anti-aliased arc; when not, GDI's `AngleArc` is the substitute
/// (the direction of the angle may not match GDI+, but it still conveys that it is spinning).
unsafe fn draw_spinner(hdc: HDC, icon_rect: &RECT, ctx: &DrawContext) {
    let ring = spinner::ring_rect(icon_rect, ctx.dpi);
    let thickness = spinner::thickness(ctx.dpi);
    let start = spinner::arc_start_degrees(ctx.spinner_phase);
    let color = ctx.colors.tab_spinner_color;

    if let Some(canvas) = ctx.canvas {
        canvas.draw_arc(ring, color, thickness, start, spinner::SWEEP_DEGREES);
        return;
    }

    unsafe {
        let radius = ((ring.right - ring.left).min(ring.bottom - ring.top) / 2) - 1;
        if radius <= 0 {
            return;
        }
        let (cx, cy) = ((ring.left + ring.right) / 2, (ring.top + ring.bottom) / 2);
        let lb = LOGBRUSH {
            lbStyle: BS_SOLID,
            lbColor: color,
            lbHatch: 0,
        };
        let pen = ExtCreatePen(
            PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_ROUND | PS_JOIN_MITER,
            thickness as u32,
            &lb,
            None,
        );
        let old_pen = SelectObject(hdc, pen.into());
        // `AngleArc` draws a line from the current position to the start of the arc, so move to
        // the start point before calling it.
        let radians = start.to_radians();
        let _ = MoveToEx(
            hdc,
            cx + (radius as f32 * radians.cos()) as i32,
            cy - (radius as f32 * radians.sin()) as i32,
            None,
        );
        let _ = windows::Win32::Graphics::Gdi::AngleArc(
            hdc,
            cx,
            cy,
            radius as u32,
            start,
            spinner::SWEEP_DEGREES,
        );
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(pen.into());
    }
}

/// Draws the × button with two diagonal lines.
pub(crate) unsafe fn draw_close_button(hdc: HDC, rect: &RECT, color: COLORREF, dpi: u32) {
    unsafe {
        // Pen width: 2px at 96dpi, scaled in proportion to DPI
        let pen_width = (dpi as i32 * 2 / 96).max(2);
        let lb = LOGBRUSH {
            lbStyle: BS_SOLID,
            lbColor: color,
            lbHatch: 0,
        };
        let pen = ExtCreatePen(
            PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_SQUARE | PS_JOIN_MITER,
            pen_width as u32,
            &lb,
            None,
        );
        let old_pen = SelectObject(hdc, pen.into());

        let m = (rect.right - rect.left) / 4;
        // Define the path with BeginPath + StrokePath and then draw it in one go.
        // StrokePath treats both ends symmetrically, so the asymmetry problem of LineTo being
        // exclusive does not arise.
        let _ = BeginPath(hdc);
        let _ = MoveToEx(hdc, rect.left + m, rect.top + m, None);
        let _ = LineTo(hdc, rect.right - m, rect.bottom - m);
        let _ = MoveToEx(hdc, rect.left + m, rect.bottom - m, None);
        let _ = LineTo(hdc, rect.right - m, rect.top + m);
        let _ = EndPath(hdc);
        let _ = StrokePath(hdc);

        SelectObject(hdc, old_pen);
        let _ = DeleteObject(pen.into());
    }
}
