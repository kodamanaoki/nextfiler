//! Drawing of the DriveBar (#832).
//!
//! To show up as "an opaque island" on the Mica band (#822), the island (a rounded-corner
//! field) is painted with **alpha 255** using the anti-aliased rounded corners of [`AaCanvas`],
//! and the drive name and the dropdown chevron are placed on top of it. On glass, `DrawTextW`
//! leaves alpha 0 and the text disappears, so the text is drawn with [`TextTheme`]
//! (`DTT_COMPOSITED` of `DrawThemeTextEx`).
//!
//! In an environment where Mica is disabled (no extension), it falls back to the look it had
//! before: the band background plus an opaque field.

use super::layout::{FieldLayout, compute_layout};
use super::state::DriveBarState;
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::glass_buffer::{GlassBuffer, TextTheme};
use crate::presentation::glyph_icon::{self, glyph};
use crate::presentation::motion;
use crate::presentation::theme::DriveBarColors;
use windows::Win32::Foundation::{HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, HDC, PAINTSTRUCT, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// The WM_PAINT handler. Draws the island with double buffering.
///
/// When Mica is enabled, it draws into a 32bpp DIB ([`GlassBuffer`]) and lets Mica show through
/// without painting the outer edge of the island. When it is disabled or DIB creation fails, it
/// falls back to the previous DDB plus an opaque background.
pub(crate) unsafe fn paint(window: HWND, state: &DriveBarState) -> LRESULT {
    unsafe {
        let mut client_rect = RECT::default();
        let _ = GetClientRect(window, &mut client_rect);
        let width = client_rect.right;
        let height = client_rect.bottom;

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);

        let layout = compute_layout(client_rect, state.dpi.get());

        if state.mica_active.get()
            && let Some(buf) = GlassBuffer::begin(hdc, width, height)
        {
            paint_into(buf.hdc(), &client_rect, &layout, state, true);
            // Make the island area opaque (the outer edge of the rounded corners stays at alpha 0
            // and lets Mica show through).
            //
            // GDI+ fills write alpha 255 themselves, so this is redundant on the normal route,
            // but the fallback for an environment where GDI+ is unavailable (GDI's `FillRect`)
            // does not write it. If the island were see-through, the drive name could not be
            // read, so it is set here regardless of the route.
            buf.opacify_round_rect(layout.field, layout.radius);
            buf.commit(hdc);
            let _ = EndPaint(window, &ps);
            return LRESULT(0);
        }

        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, width, height);
        let old_bmp = SelectObject(mem_dc, bmp.into());
        paint_into(mem_dc, &client_rect, &layout, state, false);
        let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(window, &ps);
        LRESULT(0)
    }
}

/// Draws the contents of the island into the buffer DC (`hdc`). In the `glass` case, the outer
/// edge is not painted (Mica is left) and the text is drawn with alpha. Making the island
/// opaque (alpha) is done by the caller with `opacify_round_rect`.
unsafe fn paint_into(
    hdc: HDC,
    client_rect: &RECT,
    layout: &FieldLayout,
    state: &DriveBarState,
    glass: bool,
) {
    unsafe {
        let colors = state.colors.get();

        if !glass {
            // Without Mica, paint the outer edge of the island with the band background so that it
            // blends into the command bar.
            let bg_brush = CreateSolidBrush(colors.band_bg);
            let _ = FillRect(hdc, client_rect, bg_brush);
            let _ = DeleteObject(bg_brush.into());
        }

        let canvas = AaCanvas::new(hdc);

        // The island itself (the field). Use GDI+ rounded-corner fills so that it lands with
        // alpha 255 even on glass.
        //
        // In high contrast (#905), the rounded corners are dropped and the hover is shown by the
        // **border color** instead of the fill. The fill has only two values of the system
        // colors (background or selection), so no intermediate color for hover can be made.
        let hc = colors.high_contrast;
        let radius = if hc { 0 } else { layout.radius };
        let hover_alpha = state.hover_alpha();
        // The island is painted opaque (alpha 255 even on glass), so the background color is
        // known and interpolation is enough (#682).
        let field_bg = if hc {
            colors.field_bg
        } else {
            motion::lerp_color(colors.field_bg, colors.field_hover_bg, hover_alpha)
        };
        let border = if hc && hover_alpha > 0.0 {
            colors.hover_stroke
        } else {
            colors.field_border
        };
        match canvas.as_ref() {
            Some(c) => {
                c.fill_round_rect(layout.field, radius, field_bg);
                c.frame_round_rect(layout.field, radius, border, 1.0);
                if state.focused.get() {
                    c.frame_round_rect(layout.field, radius, colors.focus_stroke, 1.0);
                }
            }
            None => {
                let brush = CreateSolidBrush(field_bg);
                let _ = FillRect(hdc, &layout.field, brush);
                let _ = DeleteObject(brush.into());
                let border_brush = CreateSolidBrush(border);
                let _ = windows::Win32::Graphics::Gdi::FrameRect(hdc, &layout.field, border_brush);
                let _ = DeleteObject(border_brush.into());
            }
        }

        let _ = SetBkMode(hdc, TRANSPARENT);
        let text_theme = if glass { Some(TextTheme::open()) } else { None };

        draw_label(hdc, layout, state, &colors, text_theme.as_ref());
        draw_chevron(hdc, layout, &colors, text_theme.as_ref());
    }
}

/// Draws the selected drive name on the left side of the island.
unsafe fn draw_label(
    hdc: HDC,
    layout: &FieldLayout,
    state: &DriveBarState,
    colors: &DriveBarColors,
    text_theme: Option<&TextTheme>,
) {
    let Some(label) = state.selected_drive() else {
        return;
    };
    unsafe {
        let font = state.font.get();
        if !font.is_invalid() {
            SelectObject(hdc, font.into());
        }
        let flags = (DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX).0;
        match text_theme {
            Some(tt) => tt.draw(hdc, &label, layout.text, colors.text_color, flags),
            None => {
                let _ = SetTextColor(hdc, colors.text_color);
                let mut r = layout.text;
                let _ = crate::presentation::text_draw::draw_text(
                    hdc,
                    &label,
                    &mut r,
                    DRAW_TEXT_FORMAT(flags),
                );
            }
        }
    }
}

/// Draws the downward chevron for the dropdown at the right end of the island. It is drawn with
/// the icon font instead of creating an HICON every time.
unsafe fn draw_chevron(
    hdc: HDC,
    layout: &FieldLayout,
    colors: &DriveBarColors,
    text_theme: Option<&TextTheme>,
) {
    unsafe {
        let size = glyph_icon::round_size(layout.chevron.right - layout.chevron.left);
        let font = glyph_icon::icon_font(size);
        let old = SelectObject(hdc, font.into());
        let flags = (DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX).0;
        let g = String::from_utf16_lossy(&[glyph::CHEVRON_DOWN]);
        match text_theme {
            Some(tt) => tt.draw(hdc, &g, layout.chevron, colors.chevron_color, flags),
            None => {
                let _ = SetTextColor(hdc, colors.chevron_color);
                let mut glyph_w = [glyph::CHEVRON_DOWN];
                let mut r = layout.chevron;
                let _ = DrawTextW(hdc, &mut glyph_w, &mut r, DRAW_TEXT_FORMAT(flags));
            }
        }
        SelectObject(hdc, old);
    }
}
