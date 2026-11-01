//! Drawing of the command bar (#677).
//!
//! Following WinUI's `AppBarButton`, a button draws neither a frame nor a fill in the normal
//! state and blends into the bar. Only on hover / pressed is a rounded backplate laid down, with
//! the glyph placed on top. The rounded corners use the anti-aliased drawing of [`AaCanvas`]
//! introduced in #675 (GDI's `RoundRect` leaves the corners stair-stepped and muddy). When GDI+
//! is unavailable it falls back to a rectangle without rounded corners.

use super::state::{ButtonItem, ButtonLayout, CommandBarState};
use crate::presentation::constants::layout::COMMAND_BAR_CORNER_RADIUS;
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::glass_buffer::GlassBuffer;
use crate::presentation::motion;
use crate::presentation::theme::CommandBarColors;
use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC,
    DeleteObject, EndPaint, FillRect, HDC, PAINTSTRUCT, SRCCOPY, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx, GetClientRect};

/// The WM_PAINT handler. Draws the whole bar with double buffering.
///
/// When the Mica band (#822) is enabled it draws into a 32bpp DIB ([`GlassBuffer`]) and lets
/// Mica show through without painting the background. The icons (`DrawIconEx`) and the rounded
/// backplates (GDI+) carry alpha, so they sit on the glass as they are. When disabled it falls
/// back to a DDB plus an opaque background as before.
pub(crate) unsafe fn paint(window: HWND, state: &CommandBarState) -> LRESULT {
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
            buf.commit(hdc);
            let _ = EndPaint(window, &ps);
            return LRESULT(0);
        }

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

/// Draws the contents of the bar into the buffer DC (`hdc`). When `glass`, the background is not
/// painted (Mica is left in place) and the separators are drawn with alpha (GDI+) too.
unsafe fn paint_into(hdc: HDC, client_rect: &RECT, state: &CommandBarState, glass: bool) {
    unsafe {
        if !glass {
            // The bar's background. It has the same color as the parent's WM_PAINT, so it blends
            // in with no visible seam.
            let bg_brush = CreateSolidBrush(state.colors.bar_bg);
            let _ = FillRect(hdc, client_rect, bg_brush);
            let _ = DeleteObject(bg_brush.into());
        }

        // One AaCanvas per WM_PAINT (creating one per row would add creation cost).
        let canvas = AaCanvas::new(hdc);

        for &sep in &state.separators {
            // On glass, draw with GDI+, which has alpha (GDI's FillRect disappears at alpha 0).
            match canvas.as_ref() {
                Some(c) if glass => c.fill_round_rect(sep, 0, state.colors.separator),
                _ => {
                    let brush = CreateSolidBrush(state.colors.separator);
                    let _ = FillRect(hdc, &sep, brush);
                    let _ = DeleteObject(brush.into());
                }
            }
        }

        for (i, layout) in state.layouts.iter().enumerate() {
            if let Some(button) = state.button_at(i) {
                draw_button(
                    hdc,
                    canvas.as_ref(),
                    layout,
                    button,
                    state.hover.alpha(i),
                    state.pressed == Some(i),
                    state.focused == Some(i),
                    &state.colors,
                    state.dpi,
                );
            }
        }
    }
}

/// Draws one button.
///
/// A disabled button gets no hover / pressed backplate (showing by its look that it cannot be
/// touched).
#[allow(clippy::too_many_arguments)]
unsafe fn draw_button(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    layout: &ButtonLayout,
    button: &ButtonItem,
    hover_alpha: f32,
    is_pressed: bool,
    is_focused: bool,
    colors: &CommandBarColors,
    dpi: u32,
) {
    unsafe {
        // In high contrast, drop the rounded corners and show hover / pressed with a 1px frame
        // rather than a fill (#905). The icon is an `HICON` whose color was baked in at the time of
        // `apply_theme`, so painting the surface with `COLOR_HIGHLIGHT` would leave only the
        // foreground behind and break the contrast.
        let radius = if colors.high_contrast {
            0
        } else {
            COMMAND_BAR_CORNER_RADIUS * dpi as i32 / 96
        };

        if button.enabled {
            if colors.high_contrast {
                // HC uses a 1px frame, not a fill. It does not fade (#682 can only be expressed by
                // the density of a surface), so only whether there is hover is looked at.
                if is_pressed || hover_alpha > 0.0 {
                    frame_backplate(hdc, canvas, layout.rect, radius, colors.hover_stroke);
                }
            } else if is_pressed {
                // A press is tactile feedback, so it is not made to wait (only hover fades).
                fill_backplate(hdc, canvas, layout.rect, radius, colors.button_pressed_bg);
            } else {
                fade_backplate(
                    hdc,
                    canvas,
                    layout.rect,
                    radius,
                    colors.button_hover_bg,
                    colors.bar_bg,
                    hover_alpha,
                );
            }
        }

        // The keyboard focus frame is drawn regardless of hover/pressed and of enabled / disabled
        // (to prevent losing track of where the focus is).
        if is_focused {
            frame_backplate(hdc, canvas, layout.rect, radius, colors.focus_stroke);
        }

        let icon = if button.enabled {
            button.icon
        } else {
            button.icon_disabled
        };
        if let Some(icon) = icon
            && !icon.is_invalid()
        {
            let _ = DrawIconEx(
                hdc,
                layout.icon_rect.left,
                layout.icon_rect.top,
                icon,
                layout.icon_rect.right - layout.icon_rect.left,
                layout.icon_rect.bottom - layout.icon_rect.top,
                0,
                None,
                DI_NORMAL,
            );
        }
    }
}

/// A rounded fill. When GDI+ is unavailable, a rectangle without rounded corners substitutes.
unsafe fn fill_backplate(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    rect: RECT,
    radius: i32,
    color: COLORREF,
) {
    match canvas {
        Some(c) => c.fill_round_rect(rect, radius, color),
        None => unsafe {
            let brush = CreateSolidBrush(color);
            let _ = FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush.into());
        },
    }
}

/// Lays down the hover backplate at density `alpha` (0..=1) (#682).
///
/// On the Mica band (#822) the background is not painted and the glass shows through, so there is
/// no "background color" to serve as the start of the interpolation. If GDI+ is available,
/// **overlaying** with alpha lets both routes be handled by the same single path. Only when GDI+
/// is absent does it fall to interpolating with `ground` (the bar's background) — this fallback
/// matches the conventional opaque fill at `alpha == 1`, so the hover itself never disappears
/// even on glass.
unsafe fn fade_backplate(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    rect: RECT,
    radius: i32,
    color: COLORREF,
    ground: COLORREF,
    alpha: f32,
) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return;
    }
    match canvas {
        Some(c) => c.fill_round_rect_alpha(rect, radius, color, (alpha * 255.0).round() as u8),
        None => unsafe {
            let blended = motion::lerp_color(ground, color, alpha);
            let brush = CreateSolidBrush(blended);
            let _ = FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush.into());
        },
    }
}

/// A rounded 1px frame. When GDI+ is unavailable, it falls back to a square-cornered `FrameRect`.
///
/// In high contrast (#905) this frame is the very expression of hover / pressed, so it cannot be
/// left undrawn even without GDI+ (unlike a fill, it is not a decoration that "is understood
/// even when absent").
unsafe fn frame_backplate(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    rect: RECT,
    radius: i32,
    color: COLORREF,
) {
    match canvas {
        Some(c) => c.frame_round_rect(rect, radius, color, 1.0),
        None => unsafe {
            let brush = CreateSolidBrush(color);
            let _ = windows::Win32::Graphics::Gdi::FrameRect(hdc, &rect, brush);
            let _ = DeleteObject(brush.into());
        },
    }
}
