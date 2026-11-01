//! Drawing of the custom popup menu (#853).
//!
//! In one `WM_PAINT`, it draws into a [`GlassBuffer`] in the order background → selection
//! backplate → icon → text → separator → scroll arrows, and transfers it.
//!
//! # Handling of alpha
//!
//! While Acrylic ([`window::apply_acrylic`](super::window)) is in effect, the whole client area is
//! the extended frame, and **the material shows through wherever the alpha is 0**.
//!
//! The alpha wanted here **does not match the value the fill writes**, so after painting, the
//! intended value is placed with [`GlassBuffer::set_alpha_round_rect`] (the color is
//! premultiplied beforehand). GDI `FillRect` does not write alpha and a GDI+ fill writes 255
//! (opaque), but what the background needs is the opacity of the tint that lets the material show
//! through (`TINT_ALPHA`), whereas the 1px outer border, the selection backplate and the band of
//! the scroll arrows need 255. Only the text and icons are left alone, because
//! `DrawThemeTextEx(DTT_COMPOSITED)` ([`TextTheme`]) draws them with alpha included.
//!
//! When Acrylic is not in effect (an unsupported OS, high contrast, an environment where the
//! attribute was rejected), the background is painted opaque. The DWM does not look at alpha, but
//! `DTT_COMPOSITED` blends on the premise of a **premultiplied surface**, so the alpha of the
//! background must be set to 255 before the text is drawn (if this is skipped, the edges of the
//! anti-aliasing turn dark).

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, EndPaint, FillRect, HDC, IntersectClipRect, PAINTSTRUCT,
    SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, GetClientRect};

use super::window::{PopupWindowState, RenderItem, state_of};
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::glass_buffer::{GlassBuffer, TextTheme};
use crate::presentation::glyph_icon;

/// The body of `WM_PAINT`.
///
/// # Safety
///
/// Call it from the WndProc of the popup in response to `WM_PAINT`.
pub(crate) unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        if let Some(state) = state_of(hwnd) {
            draw(hdc, state, client);
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

/// Draws the whole of `client`.
unsafe fn draw(target: HDC, state: &PopupWindowState, client: RECT) {
    let width = client.right - client.left;
    let height = client.bottom - client.top;
    let Some(buffer) = (unsafe { GlassBuffer::begin(target, width, height) }) else {
        return;
    };
    let hdc = buffer.hdc();
    let m = state.metrics;
    let corner = if state.rounded { m.corner_radius } else { 0 };

    unsafe {
        draw_background(&buffer, hdc, state, client, corner);
        draw_items(&buffer, hdc, state, client);
        draw_scroll_arrows(&buffer, hdc, state, client);
        buffer.commit(target);
    }
}

/// The background and the outer border.
unsafe fn draw_background(
    buffer: &GlassBuffer,
    hdc: HDC,
    state: &PopupWindowState,
    client: RECT,
    corner: i32,
) {
    let colors = state.colors;
    let canvas = AaCanvas::new(hdc);
    unsafe {
        if state.acrylic {
            // **Lay the background color thinly over the material** (do not let it show through
            // completely).
            //
            // The surface that the DWM's Acrylic returns is far from `solid_background_base`
            // (measured: `#545454` in dark, while the token background is in the `#202020`
            // range). If a palette derived from the background color is placed on it, it breaks
            // down, and in particular the hover backplate becomes **darker than its
            // surroundings**, the opposite of Fluent. If the background color is laid over it
            // almost opaque here, the surface returns close to the token background and only the
            // fluctuation of the material remains (which is how Acrylic looks).
            // Since the surface is premultiplied, the color is darkened beforehand by the opacity
            // and then painted.
            let tinted = premultiply(colors.background, TINT_ALPHA);
            match &canvas {
                Some(c) => {
                    c.fill_round_rect(client, corner, tinted);
                    c.frame_round_rect(client, corner, colors.border, 1.0);
                }
                // In an environment where GDI+ is unavailable, give up the rounded corners and
                // paint a plain rectangle. If only the alpha were set without painting here, the
                // background would stay black (the initial value of the DIB), overlap the material
                // and turn pitch dark.
                None => fill_solid(hdc, client, tinted),
            }
            // Make only the 1px outer ring opaque, and give the inside the opacity of the
            // background tint.
            buffer.set_alpha_round_rect(client, corner, 0xFF);
            buffer.set_alpha_round_rect(inset(client, 1), (corner - 1).max(0), TINT_ALPHA);
        } else {
            match &canvas {
                Some(c) => {
                    c.fill_round_rect(client, corner, colors.background);
                    c.frame_round_rect(client, corner, colors.border, 1.0);
                }
                // In an environment where GDI+ is unavailable, give up the rounded corners and
                // paint a plain rectangle.
                None => fill_solid(hdc, client, colors.background),
            }
            // Make it a premultiplied opaque surface before placing the text (see the module
            // comment).
            buffer.set_alpha_round_rect(client, corner, 0xFF);
        }
    }
}

/// The band of items. When scrolling, it is clipped to the range between the arrows.
unsafe fn draw_items(buffer: &GlassBuffer, hdc: HDC, state: &PopupWindowState, client: RECT) {
    let m = state.metrics;
    let l = &state.layout;
    let viewport_top = l.viewport_top(m);
    let viewport_bottom = viewport_top + l.viewport_height(m);
    let scroll = state.scroll.get();
    let selected = state.selected.get();

    unsafe {
        // AaCanvas takes in the clip at creation time, so set the clip first and then create it.
        let _ = IntersectClipRect(
            hdc,
            client.left,
            viewport_top,
            client.right,
            viewport_bottom,
        );
        let canvas = AaCanvas::new(hdc);
        let theme = TextTheme::open();
        let old_font = SelectObject(hdc, state.font.into());

        for (index, item) in state.items.iter().enumerate() {
            let top = viewport_top - scroll + l.tops[index];
            let bottom = top + l.heights[index];
            if bottom <= viewport_top || top >= viewport_bottom {
                continue; // outside the band
            }
            let rect = RECT {
                left: client.left + m.pad_x,
                top,
                right: client.right - m.pad_x,
                bottom,
            };
            if item.separator {
                draw_separator(hdc, state, rect);
                continue;
            }
            let is_selected = selected == Some(index);
            if is_selected {
                match &canvas {
                    Some(c) => c.fill_round_rect(rect, m.item_radius, state.colors.hover_fill),
                    None => fill_solid(hdc, rect, state.colors.hover_fill),
                }
                if state.acrylic {
                    // Make the selection backplate an opaque island on top of the material.
                    buffer.set_alpha_round_rect(rect, m.item_radius, 0xFF);
                }
            }
            draw_item_content(hdc, &theme, state, item, rect, is_selected);
        }

        SelectObject(hdc, old_font);
        drop(theme);
        drop(canvas);
        // Remove the clip (the scroll arrows are drawn outside the band afterwards).
        let _ = windows::Win32::Graphics::Gdi::SelectClipRgn(hdc, None);
    }
}

/// The icon, the text and the submenu arrow.
unsafe fn draw_item_content(
    hdc: HDC,
    theme: &TextTheme,
    state: &PopupWindowState,
    item: &RenderItem,
    rect: RECT,
    selected: bool,
) {
    let m = state.metrics;
    let color = state.colors.foreground(item.enabled, selected);

    unsafe {
        // The icon column. If checked, a check mark is placed in preference to the glyph (the same
        // position and meaning as `MF_CHECKED` of the standard menu).
        let icon = if item.checked {
            Some(glyph_icon::glyph::CHECK)
        } else {
            item.glyph
        };
        if let Some(code) = icon {
            let box_rect = RECT {
                left: rect.left + m.icon_left,
                top: rect.top,
                right: rect.left + m.icon_left + m.icon_size,
                bottom: rect.bottom,
            };
            draw_glyph(hdc, theme, code, m.icon_size, box_rect, color);
        }

        // The text.
        let arrow = if item.has_submenu { m.submenu_arrow } else { 0 };
        let text_rect = RECT {
            left: rect.left + m.text_left,
            top: rect.top,
            right: rect.right - m.text_right_pad - arrow,
            bottom: rect.bottom,
        };
        let old = SelectObject(hdc, state.font.into());
        // The shortcut notation (from `\t` on) is aligned to the right edge, and the text is
        // truncated before it (#2372).
        let (name, keys) = super::layout::split_shortcut(&item.label);
        let mut name_rect = text_rect;
        if let Some(keys) = keys {
            let keys_width = super::window::text_width(hdc, keys);
            theme.draw(
                hdc,
                keys,
                text_rect,
                color,
                super::LABEL_TEXT_FLAGS | DT_RIGHT.0,
            );
            name_rect.right = (text_rect.right - keys_width - m.shortcut_gap).max(text_rect.left);
        }
        theme.draw(
            hdc,
            name,
            name_rect,
            color,
            super::LABEL_TEXT_FLAGS | DT_END_ELLIPSIS.0,
        );
        SelectObject(hdc, old);

        // The submenu arrow.
        if item.has_submenu {
            let box_rect = RECT {
                left: rect.right - m.text_right_pad - m.submenu_arrow,
                top: rect.top,
                right: rect.right - m.text_right_pad,
                bottom: rect.bottom,
            };
            draw_glyph(
                hdc,
                theme,
                glyph_icon::glyph::CHEVRON_RIGHT,
                m.icon_size,
                box_rect,
                color,
            );
        }
    }
}

/// The separator line. The left and right ends are pulled slightly inward from the full width
/// that includes the icon column.
unsafe fn draw_separator(hdc: HDC, state: &PopupWindowState, rect: RECT) {
    let y = (rect.top + rect.bottom) / 2;
    let thickness = (state.dpi as i32 / 96).max(1);
    let line = RECT {
        left: rect.left + state.metrics.icon_left,
        top: y,
        right: rect.right - state.metrics.icon_left,
        bottom: y + thickness,
    };
    unsafe { fill_solid(hdc, line, state.colors.separator) }
}

/// The arrow bands shown at the top and bottom when scrolling is needed. The side that has
/// reached its end is dimmed to show "it cannot move any further".
unsafe fn draw_scroll_arrows(
    buffer: &GlassBuffer,
    hdc: HDC,
    state: &PopupWindowState,
    client: RECT,
) {
    if !state.layout.scrollable {
        return;
    }
    let m = state.metrics;
    let scroll = state.scroll.get();
    let theme = unsafe { TextTheme::open() };

    for (code, rect, dimmed) in [
        (
            glyph_icon::glyph::CHEVRON_UP,
            RECT {
                left: client.left,
                top: client.top,
                right: client.right,
                bottom: client.top + m.scroll_arrow_height,
            },
            scroll <= 0,
        ),
        (
            glyph_icon::glyph::CHEVRON_DOWN,
            RECT {
                left: client.left,
                top: client.bottom - m.scroll_arrow_height,
                right: client.right,
                bottom: client.bottom,
            },
            scroll >= state.layout.max_scroll,
        ),
    ] {
        let color = if dimmed {
            state.colors.text_disabled
        } else {
            state.colors.text
        };
        unsafe {
            if state.acrylic {
                // The arrow band is an island that sits on top of the material. If it were left
                // transparent, the items below would show through and look overlapped with the
                // arrow.
                buffer.set_alpha_round_rect(rect, 0, 0xFF);
                if let Some(c) = AaCanvas::new(hdc) {
                    c.fill_round_rect(rect, 0, state.colors.background);
                }
                buffer.set_alpha_round_rect(rect, 0, 0xFF);
            }
            draw_glyph(hdc, &theme, code, m.icon_size, rect, color);
        }
    }
}

/// Draws the glyph of `code` in `color` at the center of `rect`.
unsafe fn draw_glyph(
    hdc: HDC,
    theme: &TextTheme,
    code: u16,
    size_px: i32,
    rect: RECT,
    color: COLORREF,
) {
    // A custom icon (#2607) is not in the font, so it is baked as an icon and placed (it would be
    // blank with `DrawTextW`). An `HICON` has alpha, so it sits on Acrylic as it is (the same as
    // the command bar).
    if glyph_icon::is_custom(code) {
        if let Some(icon) = glyph_icon::render_hicon(code, size_px, color) {
            let x = rect.left + (rect.right - rect.left - size_px) / 2;
            let y = rect.top + (rect.bottom - rect.top - size_px) / 2;
            unsafe {
                let _ = DrawIconEx(hdc, x, y, icon, size_px, size_px, 0, None, DI_NORMAL);
                let _ = DestroyIcon(icon);
            }
        }
        return;
    }
    // The icon font renders crisply only at the recommended sizes (16/20/24/32).
    let font = glyph_icon::icon_font(glyph_icon::round_size(size_px));
    let text = String::from_utf16_lossy(&[code]);
    unsafe {
        let old = SelectObject(hdc, font.into());
        theme.draw(
            hdc,
            &text,
            rect,
            color,
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX).0,
        );
        SelectObject(hdc, old);
    }
}

/// The opacity (85%) of the background laid over Acrylic.
///
/// The higher it is, the closer to the token background; the lower, the stronger the material
/// shows. At 85% it looks close to a Windows 11 menu: "the palette does not break down, but the
/// brightness behind it shows through faintly".
const TINT_ALPHA: u8 = 0xD9;

/// The color `color` **premultiplied** by the opacity `alpha`.
///
/// A 32bpp DIB on the extended frame is composited with premultiplied alpha, so a fill that should
/// look translucent must have its color darkened first (if only the alpha is lowered, the color
/// stays bright and looks muddy).
fn premultiply(color: COLORREF, alpha: u8) -> COLORREF {
    let scale = |shift: u32| {
        let channel = (color.0 >> shift) & 0xFF;
        (channel * alpha as u32 / 255) << shift
    };
    COLORREF(scale(0) | scale(8) | scale(16))
}

/// Pulls every side of `rect` inward by `amount`.
fn inset(rect: RECT, amount: i32) -> RECT {
    RECT {
        left: rect.left + amount,
        top: rect.top + amount,
        right: rect.right - amount,
        bottom: rect.bottom - amount,
    }
}

/// A GDI solid fill (the fallback for when GDI+ is unavailable, and for thin lines).
unsafe fn fill_solid(hdc: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, HGDIOBJ,
    };

    /// Passing the identifier of a custom icon (#2607) puts a picture in the icon column.
    ///
    /// If it were sent down the route that draws with the font, the code point of the identifier is
    /// not in the font, so it would be blank (the icon would silently stop appearing in the menu).
    #[test]
    fn draw_glyph_paints_custom_icon() {
        const SIZE: i32 = 32;
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: SIZE,
                    biHeight: -SIZE,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let dib =
                CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).expect("DIB");
            let old = SelectObject(dc, HGDIOBJ(dib.0));
            let theme = TextTheme::open();
            let rect = RECT {
                left: 0,
                top: 0,
                right: SIZE,
                bottom: SIZE,
            };
            draw_glyph(
                dc,
                &theme,
                glyph_icon::glyph::SPLIT,
                16,
                rect,
                COLORREF(0x00FF_FFFF),
            );
            let px = std::slice::from_raw_parts(bits as *const u8, (SIZE * SIZE * 4) as usize);
            let painted = px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
            drop(theme);
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(dib.0));
            let _ = DeleteDC(dc);
            assert!(
                painted > 0,
                "the custom icon was not drawn in the icon column"
            );
        }
    }
}
