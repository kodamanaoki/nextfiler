use super::field_layout;
use super::state::{BreadcrumbState, HitZone, SegmentLayout};
use crate::presentation::constants::layout::BREADCRUMB_CORNER_RADIUS;
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::glass_buffer::{GlassBuffer, TextTheme};
use crate::presentation::glyph_icon;
use crate::presentation::motion;
use crate::presentation::theme::BreadcrumbColors;
use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, HDC, PAINTSTRUCT, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// Fluent's chevron (ChevronRight) placed between segments.
const GLYPH_CHEVRON_RIGHT: u16 = 0xE76C;

/// The mark drawn when leading segments are omitted for lack of width.
const OVERFLOW_MARK: &str = "…";

/// The WM_PAINT handler. Draws all the segments with double buffering.
///
/// When the Mica band (#822) is enabled, it draws into a 32bpp DIB ([`GlassBuffer`]) without
/// painting the band's background, and puts only the input field's island (#2609) on it made
/// opaque (the island's outer rim and the rounded corners let Mica show through). The text is
/// placed over the island with `DrawThemeTextEx` (which preserves alpha). When disabled, it falls
/// back to the opaque DDB + GDI drawing as before.
pub(crate) unsafe fn paint(window: HWND, state: &BreadcrumbState) -> LRESULT {
    unsafe {
        let mut client_rect = RECT::default();
        let _ = GetClientRect(window, &mut client_rect);
        let width = client_rect.right;
        let height = client_rect.bottom;

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);

        // When Mica is enabled, draw into a 32bpp DIB to let Mica show through. If creating the DIB
        // fails, or when not on Mica, fall back to the conventional DDB drawing below.
        if state.mica_active
            && let Some(buf) = GlassBuffer::begin(hdc, width, height)
        {
            paint_into(buf.hdc(), &client_rect, state, true);
            // Make the island's area opaque (the rounded outer rim stays at alpha 0 and lets Mica
            // show through).
            //
            // A GDI+ fill writes alpha 255 itself, so this is redundant on the normal route, but
            // the fallback for environments where GDI+ is unavailable (GDI's `FillRect`) does not.
            // If the island were see-through the text would become unreadable, so it is set here
            // regardless of the route (the same shape as DriveBar's paint).
            let (field, radius) = field_layout(client_rect, state.dpi, state.colors.high_contrast);
            buf.opacify_round_rect(field, radius);
            buf.commit(hdc);
            let _ = EndPaint(window, &ps);
            return LRESULT(0);
        }

        // The conventional DDB double buffer (non-Mica, or the fallback).
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, width, height);
        let old_bmp = SelectObject(mem_dc, bmp.into());
        paint_into(mem_dc, &client_rect, state, false);
        let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(window, &ps);
        LRESULT(0)
    }
}

/// Draws the contents of the bar into the buffer DC (`hdc`). When `glass`, the bar's background is
/// not painted (Mica is left in place) and the text is drawn over the island with alpha. Making
/// the island opaque (alpha) is done by the caller with `opacify_round_rect`.
unsafe fn paint_into(hdc: HDC, client_rect: &RECT, state: &BreadcrumbState, glass: bool) {
    unsafe {
        if !glass {
            // Non-Mica lays down an opaque background as before.
            let bg_brush = CreateSolidBrush(state.colors.bg);
            let _ = FillRect(hdc, client_rect, bg_brush);
            let _ = DeleteObject(bg_brush.into());
        }

        // The same GDI+ drawing surface as the hover / pressed backplate. The island is drawn with
        // it too.
        let canvas = AaCanvas::new(hdc);
        let (field, radius) = field_layout(*client_rect, state.dpi, state.colors.high_contrast);
        draw_field(
            hdc,
            canvas.as_ref(),
            field,
            radius,
            &state.colors,
            state.field_hover.alpha(()),
        );

        let _ = SetBkMode(hdc, TRANSPARENT);

        // On glass, open just one theme handle and reuse it for all the text (not used when not on
        // glass).
        let text_theme = if glass { Some(TextTheme::open()) } else { None };

        // The hover / pressed backplates are drawn with anti-aliased rounded corners (alpha 255 on
        // glass too).
        if state.overflow_rect.is_some() {
            draw_overflow_mark(hdc, canvas.as_ref(), state, text_theme.as_ref());
        }

        for layout in &state.layouts {
            let Some(segment) = state.segments.get(layout.index) else {
                continue;
            };
            draw_segment(
                hdc,
                canvas.as_ref(),
                text_theme.as_ref(),
                layout,
                &segment.label,
                state,
            );
        }
    }
}

/// The (surface, border) colors of the island. Non-HC interpolates the surface from `field_bg` to
/// `field_hover_bg` by `hover_alpha`; HC (#905) leaves the surface unchanged and makes the border
/// `hover_stroke` only while hovered (the same rule as DriveBar).
fn field_paint_colors(colors: &BreadcrumbColors, hover_alpha: f32) -> (COLORREF, COLORREF) {
    if colors.high_contrast {
        let border = if hover_alpha > 0.0 {
            colors.hover_stroke
        } else {
            colors.field_border
        };
        (colors.field_bg, border)
    } else {
        (
            motion::lerp_color(colors.field_bg, colors.field_hover_bg, hover_alpha),
            colors.field_border,
        )
    }
}

/// Draws the input field's island (#2609). The surface is `field_bg` and the edge is a 1px frame of
/// `field_border`.
///
/// To sit at alpha 255 on glass too, it uses GDI+'s rounded fill (without it, a GDI rectangle,
/// and making it opaque is the job of the caller's `opacify_round_rect`). Hover over the whole bar
/// is reflected into the color of the surface (the border in HC) by `hover_alpha` (0..=1).
unsafe fn draw_field(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    field: RECT,
    radius: i32,
    colors: &BreadcrumbColors,
    hover_alpha: f32,
) {
    unsafe {
        let (fill, border_color) = field_paint_colors(colors, hover_alpha);
        match canvas {
            Some(c) => {
                c.fill_round_rect(field, radius, fill);
                c.frame_round_rect(field, radius, border_color, 1.0);
            }
            None => {
                let brush = CreateSolidBrush(fill);
                let _ = FillRect(hdc, &field, brush);
                let _ = DeleteObject(brush.into());
                let border = CreateSolidBrush(border_color);
                let _ = windows::Win32::Graphics::Gdi::FrameRect(hdc, &field, border);
                let _ = DeleteObject(border.into());
            }
        }
    }
}

/// Draws the hover / pressed backplate.
///
/// The rounded corners are 2px, matching the list / tree selection (#675). To sit at alpha 255 on
/// glass too, it uses GDI+'s rounded fill rather than GDI's `FillRgn` (only in the fallback where
/// GDI+ is unavailable does it drop to a GDI rectangle).
///
/// In high contrast (#905) the rounded corners are dropped and, instead of a fill, it is shown
/// with a 1px frame of `hover_stroke`. The label stays readable in the background's text color, so
/// not creating a surface is safer.
unsafe fn draw_backplate(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    rect: RECT,
    is_pressed: bool,
    hover_alpha: f32,
    state: &BreadcrumbState,
) {
    unsafe {
        let colors = &state.colors;
        // A press is tactile feedback, so it is not made to wait. Only hover is expressed by
        // density (#682).
        let alpha = if is_pressed { 1.0 } else { hover_alpha };
        if alpha <= 0.0 {
            return;
        }
        let bg = if is_pressed {
            colors.pressed_bg
        } else {
            colors.hover_bg
        };
        if colors.high_contrast {
            match canvas {
                Some(c) => c.frame_round_rect(rect, 0, colors.hover_stroke, 1.0),
                None => {
                    let brush = CreateSolidBrush(colors.hover_stroke);
                    let _ = windows::Win32::Graphics::Gdi::FrameRect(hdc, &rect, brush);
                    let _ = DeleteObject(brush.into());
                }
            }
            return;
        }
        let radius = BREADCRUMB_CORNER_RADIUS * state.dpi as i32 / 96;
        // The backplate sits on top of the island (`field_bg`, opaque). If GDI+ is available it is
        // overlaid with alpha, and only when it is not does it fall to interpolating with the
        // island's surface (at `alpha == 1` this matches the conventional opaque fill).
        match canvas {
            Some(c) => c.fill_round_rect_alpha(rect, radius, bg, (alpha * 255.0).round() as u8),
            None => {
                let brush = CreateSolidBrush(motion::lerp_color(colors.field_bg, bg, alpha));
                let _ = FillRect(hdc, &rect, brush);
                let _ = DeleteObject(brush.into());
            }
        }
    }
}

/// Draws the ellipsis at the left end of the bar.
///
/// It indicates that "there is more to the left" and is also the entry point that shows the
/// flyout of the omitted ancestors on click (#825), so it has hover / pressed backplates.
unsafe fn draw_overflow_mark(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    state: &BreadcrumbState,
    text_theme: Option<&TextTheme>,
) {
    unsafe {
        let Some(rect) = state.overflow_rect else {
            return;
        };
        draw_backplate(
            hdc,
            canvas,
            rect,
            state.pressed == Some(HitZone::Overflow),
            state.hover.alpha(HitZone::Overflow),
            state,
        );
        let flags = (DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX).0;
        if !state.font.is_invalid() {
            SelectObject(hdc, state.font.into());
        }
        match text_theme {
            Some(tt) => tt.draw(hdc, OVERFLOW_MARK, rect, state.colors.chevron_color, flags),
            None => {
                let _ = SetTextColor(hdc, state.colors.chevron_color);
                let mut wide: Vec<u16> = OVERFLOW_MARK.encode_utf16().collect();
                let mut r = rect;
                let _ = DrawTextW(hdc, &mut wide, &mut r, DRAW_TEXT_FORMAT(flags));
            }
        }
    }
}

/// Draws one segment (backplate + label + the chevron right after it).
unsafe fn draw_segment(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    text_theme: Option<&TextTheme>,
    layout: &SegmentLayout,
    label: &str,
    state: &BreadcrumbState,
) {
    unsafe {
        let colors: &BreadcrumbColors = &state.colors;
        let zone = HitZone::Segment(layout.index);
        let is_pressed = state.pressed == Some(zone);

        draw_backplate(
            hdc,
            canvas,
            layout.segment_rect,
            is_pressed,
            state.hover.alpha(zone),
            state,
        );

        // The label
        if !state.font.is_invalid() {
            SelectObject(hdc, state.font.into());
        }
        let label_flags = (DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX).0;
        match text_theme {
            Some(tt) => tt.draw(hdc, label, layout.text_rect, colors.text_color, label_flags),
            None => {
                let _ = SetTextColor(hdc, colors.text_color);
                let mut text_rect = layout.text_rect;
                let _ = crate::presentation::text_draw::draw_text(
                    hdc,
                    label,
                    &mut text_rect,
                    DRAW_TEXT_FORMAT(label_flags),
                );
            }
        }

        // The chevron right after it. No HICON is created each time; it is drawn with the icon font
        // as it is.
        if let Some(chevron_rect) = layout.chevron_rect {
            // It is a pressable element (the child folders' flyout, #825), so it responds to hover
            // / press. Waiting for the child list to be fetched (`pending_chevron`) is also drawn
            // as pressed, to show that it is waiting.
            let chevron_zone = HitZone::Chevron(layout.index);
            let chevron_pressed =
                state.pressed == Some(chevron_zone) || state.pending_chevron == Some(layout.index);
            draw_backplate(
                hdc,
                canvas,
                chevron_rect,
                chevron_pressed,
                state.hover.alpha(chevron_zone),
                state,
            );
            let size = super::chevron_glyph_size(state.dpi);
            let font = glyph_icon::icon_font(size);
            let old = SelectObject(hdc, font.into());
            let chevron_flags = (DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX).0;
            let glyph = String::from_utf16_lossy(&[GLYPH_CHEVRON_RIGHT]);
            match text_theme {
                Some(tt) => tt.draw(
                    hdc,
                    &glyph,
                    chevron_rect,
                    colors.chevron_color,
                    chevron_flags,
                ),
                None => {
                    let _ = SetTextColor(hdc, colors.chevron_color);
                    let mut g = [GLYPH_CHEVRON_RIGHT];
                    let mut r = chevron_rect;
                    let _ = DrawTextW(hdc, &mut g, &mut r, DRAW_TEXT_FORMAT(chevron_flags));
                }
            }
            SelectObject(hdc, old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::gdiplus;
    use crate::presentation::theme::{AccentColors, ColorTokens};

    #[test]
    fn field_hover_blends_the_field_toward_the_hover_color() {
        let c = BreadcrumbColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT));
        assert_eq!(field_paint_colors(&c, 0.0), (c.field_bg, c.field_border));
        assert_eq!(
            field_paint_colors(&c, 1.0),
            (c.field_hover_bg, c.field_border)
        );
        let mid = field_paint_colors(&c, 0.5).0;
        assert_ne!(mid, c.field_bg);
        assert_ne!(mid, c.field_hover_bg);
    }

    #[test]
    fn field_hover_in_high_contrast_changes_only_the_border() {
        let sys = crate::presentation::theme::SystemColors {
            window: COLORREF(0x00_10_20_30),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        };
        let c = BreadcrumbColors::from_tokens(&ColorTokens::high_contrast(sys));
        assert_eq!(field_paint_colors(&c, 0.0), (c.field_bg, c.field_border));
        assert_eq!(field_paint_colors(&c, 0.3), (c.field_bg, c.hover_stroke));
        assert_ne!(
            c.hover_stroke, c.field_border,
            "premise: the border color switches"
        );
    }

    /// The Mica island (#2609): after drawing and making it opaque, the island's center has alpha
    /// 255 and the rounded corners have 0 (letting Mica show through). The result must be the same
    /// on both the GDI+ route and the GDI fallback route (the latter's drawing does not write
    /// alpha, so without `opacify_round_rect` even the center would fall to 0).
    #[test]
    fn the_mica_field_is_opaque_inside_and_clear_at_the_corners() {
        let token = gdiplus::startup();
        let colors = BreadcrumbColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT));
        let client = RECT {
            left: 0,
            top: 0,
            right: 64,
            bottom: 24,
        };
        let (field, radius) = field_layout(client, 96, false);
        for use_gdiplus in [true, false] {
            let buf = unsafe { GlassBuffer::begin(HDC::default(), 64, 24) }.expect("DIB");
            unsafe {
                let canvas = if use_gdiplus {
                    AaCanvas::new(buf.hdc())
                } else {
                    None
                };
                if use_gdiplus {
                    assert!(canvas.is_some(), "GDI+ is unavailable");
                }
                draw_field(buf.hdc(), canvas.as_ref(), field, radius, &colors, 0.0);
                buf.opacify_round_rect(field, radius);
            }
            let center = unsafe { buf.pixel_for_test(32, 12) };
            let corner = unsafe { buf.pixel_for_test(0, 0) };
            unsafe { buf.commit(HDC::default()) };
            assert_eq!(
                center.3, 0xFF,
                "use_gdiplus={use_gdiplus}: the island's center is see-through"
            );
            assert_eq!(
                corner.3, 0,
                "use_gdiplus={use_gdiplus}: the rounded corner is painted"
            );
        }
        if let Some(t) = token {
            gdiplus::shutdown(t);
        }
    }
}
