//! Drawing of the persistent bookmark folder bar (#1431).
//!
//! As with the command bar (#677), in the normal state neither the border nor the fill of a
//! button is drawn, so it merges with the band, and a rounded-corner backplate is laid down
//! only on hover / pressed / when it is the target of a drag. As with the breadcrumb (#676), the
//! label is put on with alpha using `DrawThemeTextEx` ([`TextTheme`]) on Mica (GDI's `DrawTextW`
//! disappears with alpha 0).

use super::state::{FolderBarState, HitZone};
use super::{CORNER_RADIUS, scale};
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::glass_buffer::{GlassBuffer, TextTheme};
use crate::presentation::motion;
use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, EndPaint, FillRect, HDC, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx, GetClientRect};

/// The entry point to the bookmarks that did not fit. The same "»" as a browser's bookmarks bar
/// is drawn in the UI font (the command bar's "…" is the overflow of commands, which means
/// something different, so the shape is kept distinct too).
const CHEVRON_TEXT: &str = "»";

pub(crate) unsafe fn paint(window: HWND, state: &FolderBarState) -> LRESULT {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(window, &mut client);
        let (width, height) = (client.right, client.bottom);
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);

        if state.mica_active
            && let Some(buf) = GlassBuffer::begin(hdc, width, height)
        {
            paint_into(buf.hdc(), &client, state, true);
            buf.commit(hdc);
            let _ = EndPaint(window, &ps);
            return LRESULT(0);
        }

        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, width, height);
        let old_bmp = SelectObject(mem_dc, bmp.into());
        paint_into(mem_dc, &client, state, false);
        let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(window, &ps);
        LRESULT(0)
    }
}

unsafe fn paint_into(hdc: HDC, client: &RECT, state: &FolderBarState, glass: bool) {
    unsafe {
        let colors = &state.colors;
        if !glass {
            let bg = CreateSolidBrush(colors.bar.bar_bg);
            let _ = FillRect(hdc, client, bg);
            let _ = DeleteObject(bg.into());
        }
        let canvas = AaCanvas::new(hdc);
        let text_theme = if glass { Some(TextTheme::open()) } else { None };
        let _ = SetBkMode(hdc, TRANSPARENT);
        if !state.font.is_invalid() {
            SelectObject(hdc, state.font.into());
        }

        if let Some(rect) = state.hint_rect {
            let flags = (DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX).0;
            draw_text(
                hdc,
                text_theme.as_ref(),
                &crate::fl!("folder-bar-empty-hint"),
                rect,
                colors.hint,
                flags,
            );
            return;
        }

        let radius = if colors.bar.high_contrast {
            0
        } else {
            scale(CORNER_RADIUS, state.dpi)
        };

        for layout in &state.layouts {
            let zone = HitZone::Button(layout.index);
            let pressed = state.pressed == Some(zone)
                || state.middle_pressed == Some(zone)
                || state.drag_hover == Some(layout.index);
            draw_backplate(
                hdc,
                canvas.as_ref(),
                layout.rect,
                radius,
                pressed,
                state.hover.alpha(zone),
                state.focused == Some(zone),
                state,
            );
            if let Some(icon) = state.folder_icon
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
            if let Some(item) = state.items.get(layout.index) {
                let flags =
                    (DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX).0;
                draw_text(
                    hdc,
                    text_theme.as_ref(),
                    &item.label,
                    layout.text_rect,
                    colors.text,
                    flags,
                );
            }
        }

        if let Some(rect) = state.chevron_rect {
            let zone = HitZone::Chevron;
            draw_backplate(
                hdc,
                canvas.as_ref(),
                rect,
                radius,
                state.pressed == Some(zone),
                state.hover.alpha(zone),
                state.focused == Some(zone),
                state,
            );
            let flags = (DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX).0;
            draw_text(
                hdc,
                text_theme.as_ref(),
                CHEVRON_TEXT,
                rect,
                colors.text,
                flags,
            );
        }
    }
}

unsafe fn draw_text(
    hdc: HDC,
    text_theme: Option<&TextTheme>,
    text: &str,
    rect: RECT,
    color: COLORREF,
    flags: u32,
) {
    unsafe {
        match text_theme {
            Some(tt) => tt.draw(hdc, text, rect, color, flags),
            None => {
                let _ = SetTextColor(hdc, color);
                let mut r = rect;
                let _ = crate::presentation::text_draw::draw_text(
                    hdc,
                    text,
                    &mut r,
                    DRAW_TEXT_FORMAT(flags),
                );
            }
        }
    }
}

/// The backplate for hover / press / drag target / focus.
///
/// The same rules as the command bar's `draw_button`: high contrast (#905) gets a 1px border
/// without a fill, a press is immediate, hover uses the intensity of the fade (#682), and the
/// focus frame is drawn regardless of the state.
#[allow(clippy::too_many_arguments)]
unsafe fn draw_backplate(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    rect: RECT,
    radius: i32,
    pressed: bool,
    hover_alpha: f32,
    focused: bool,
    state: &FolderBarState,
) {
    unsafe {
        let c = &state.colors.bar;
        if c.high_contrast {
            if pressed || hover_alpha > 0.0 {
                frame(hdc, canvas, rect, radius, c.hover_stroke);
            }
        } else if pressed {
            match canvas {
                Some(cv) => cv.fill_round_rect(rect, radius, c.button_pressed_bg),
                None => {
                    let b = CreateSolidBrush(c.button_pressed_bg);
                    let _ = FillRect(hdc, &rect, b);
                    let _ = DeleteObject(b.into());
                }
            }
        } else if hover_alpha > 0.0 {
            let alpha = hover_alpha.clamp(0.0, 1.0);
            match canvas {
                Some(cv) => cv.fill_round_rect_alpha(
                    rect,
                    radius,
                    c.button_hover_bg,
                    (alpha * 255.0).round() as u8,
                ),
                None => {
                    let b =
                        CreateSolidBrush(motion::lerp_color(c.bar_bg, c.button_hover_bg, alpha));
                    let _ = FillRect(hdc, &rect, b);
                    let _ = DeleteObject(b.into());
                }
            }
        }
        if focused {
            frame(hdc, canvas, rect, radius, c.focus_stroke);
        }
    }
}

unsafe fn frame(hdc: HDC, canvas: Option<&AaCanvas>, rect: RECT, radius: i32, color: COLORREF) {
    match canvas {
        Some(c) => c.frame_round_rect(rect, radius, color, 1.0),
        None => unsafe {
            let b = CreateSolidBrush(color);
            let _ = windows::Win32::Graphics::Gdi::FrameRect(hdc, &rect, b);
            let _ = DeleteObject(b.into());
        },
    }
}
