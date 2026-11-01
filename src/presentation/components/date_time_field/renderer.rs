//! Measuring and drawing of the date-time input field (#996).
//!
//! The colors are taken from [`dialog_theme::palette_for`]. The dialog itself has the mode at the
//! time of its creation frozen in (#903), so if we look up the parent and use the same surface,
//! light and dark do not get mixed inside an open window.

use super::model::Segment;
use super::state::FieldState;
use crate::presentation::dialogs::dialog_theme::{self, DialogPalette};
use crate::presentation::glyph_icon;
use windows::Win32::Foundation::{HWND, LRESULT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect, GetDC, GetTextExtentPoint32W, HDC,
    PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetParent};

/// The up and down chevrons of the Fluent icons. Used as the glyphs of the spin button.
const GLYPH_CHEVRON_UP: u16 = 0xE70E;
const GLYPH_CHEVRON_DOWN: u16 = 0xE70D;

/// Left and right padding at the 96 DPI baseline.
const PADDING_X: i32 = 5;
/// Spin button width at the 96 DPI baseline. Matches the standard up-down control.
const SPIN_WIDTH: i32 = 17;
/// Chevron drawing size at the 96 DPI baseline.
const CHEVRON_SIZE: i32 = 8;

fn scale(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

pub(crate) fn dpi_of(window: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(window) };
    if dpi == 0 { 96 } else { dpi }
}

/// The measurement result. Shared by click-position hit testing and drawing.
pub(crate) struct Layout {
    /// The rectangle of each segment (same indexes as `Editor::segments`).
    pub rects: Vec<RECT>,
    /// The whole spin button. The upper half increments, the lower half decrements.
    pub spin: RECT,
}

impl Layout {
    /// The index of the segment containing the point.
    pub fn segment_at(&self, x: i32, y: i32) -> Option<usize> {
        self.rects
            .iter()
            .position(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    }

    pub fn hits_spin(&self, x: i32, y: i32) -> bool {
        x >= self.spin.left && x < self.spin.right && y >= self.spin.top && y < self.spin.bottom
    }
}

/// The colors frozen into this dialog (the parent).
pub(crate) fn palette(window: HWND) -> DialogPalette {
    let host = unsafe { GetParent(window) }.unwrap_or(window);
    dialog_theme::palette_for(host)
}

/// Measures the segment sequence by laying it out from the left.
pub(crate) fn compute(window: HWND, state: &FieldState) -> Layout {
    let dpi = dpi_of(window);
    let mut client = RECT::default();
    let _ = unsafe { GetClientRect(window, &mut client) };

    let spin = RECT {
        left: (client.right - scale(SPIN_WIDTH, dpi) - 1).max(client.left),
        top: client.top + 1,
        right: client.right - 1,
        bottom: client.bottom - 1,
    };

    let hdc = unsafe { GetDC(Some(window)) };
    let mut rects = Vec::with_capacity(state.editor.segments().len());
    let mut x = client.left + 1 + scale(PADDING_X, dpi);
    if !hdc.is_invalid() {
        let old = if state.font.is_invalid() {
            None
        } else {
            Some(unsafe { SelectObject(hdc, state.font.into()) })
        };
        for index in 0..state.editor.segments().len() {
            let text = state.editor.segment_text(index);
            let width = text_width(hdc, &text);
            rects.push(RECT {
                left: x,
                top: client.top + 1,
                right: x + width,
                bottom: client.bottom - 1,
            });
            x += width;
        }
        if let Some(old) = old {
            unsafe { SelectObject(hdc, old) };
        }
        unsafe { ReleaseDC(Some(window), hdc) };
    }

    Layout { rects, spin }
}

fn text_width(hdc: HDC, text: &str) -> i32 {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut size = SIZE::default();
    if unsafe { GetTextExtentPoint32W(hdc, &wide, &mut size) }.as_bool() {
        size.cx
    } else {
        0
    }
}

/// The `WM_PAINT` handler. Draws the border, the value and the spin button with double
/// buffering.
pub(crate) unsafe fn paint(window: HWND, state: &FieldState) -> LRESULT {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(window, &mut client);

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);

        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, client.right, client.bottom);
        let old_bmp = SelectObject(mem_dc, bmp.into());

        paint_into(mem_dc, window, &client, state);

        let _ = BitBlt(
            hdc,
            0,
            0,
            client.right,
            client.bottom,
            Some(mem_dc),
            0,
            0,
            SRCCOPY,
        );
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(window, &ps);
        LRESULT(0)
    }
}

unsafe fn paint_into(hdc: HDC, window: HWND, client: &RECT, state: &FieldState) {
    unsafe {
        let p = palette(window);
        let enabled = state.enabled;

        let bg = CreateSolidBrush(p.field_bg);
        let _ = FillRect(hdc, client, bg);
        let _ = DeleteObject(bg.into());

        let border = CreateSolidBrush(p.field_border);
        let _ = FrameRect(hdc, client, border);
        let _ = DeleteObject(border.into());

        let _ = SetBkMode(hdc, TRANSPARENT);
        let layout = compute(window, state);
        let text_color = if enabled {
            p.field_text
        } else {
            p.text_disabled
        };
        let selected = state.editor.selected_index();

        if !state.font.is_invalid() {
            SelectObject(hdc, state.font.into());
        }
        for (index, rect) in layout.rects.iter().enumerate() {
            // Do not draw what cuts into the spin button (keeps the value from running under it
            // when the width is narrow).
            if rect.left >= layout.spin.left {
                break;
            }
            let mut draw_rect = *rect;
            draw_rect.right = draw_rect.right.min(layout.spin.left);

            let is_selected = enabled
                && state.focused
                && selected == Some(index)
                && matches!(state.editor.segments().get(index), Some(Segment::Field(_)));
            if is_selected {
                let fill = CreateSolidBrush(p.field_selection);
                let _ = FillRect(hdc, &draw_rect, fill);
                let _ = DeleteObject(fill.into());
            }
            let _ = SetTextColor(
                hdc,
                if is_selected {
                    p.field_selection_text
                } else {
                    text_color
                },
            );
            let mut r = draw_rect;
            let _ = crate::presentation::text_draw::draw_text(
                hdc,
                &state.editor.segment_text(index),
                &mut r,
                DRAW_TEXT_FORMAT((DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX).0),
            );
        }

        draw_spin(hdc, window, &layout, state, &p);
    }
}

/// Draws the two-tier (up and down) spin button. The tier being pressed is filled with the
/// theme's selection color.
unsafe fn draw_spin(
    hdc: HDC,
    window: HWND,
    layout: &Layout,
    state: &FieldState,
    p: &DialogPalette,
) {
    unsafe {
        let dpi = dpi_of(window);
        let middle = (layout.spin.top + layout.spin.bottom) / 2;
        let halves = [
            (
                RECT {
                    bottom: middle,
                    ..layout.spin
                },
                GLYPH_CHEVRON_UP,
                1,
            ),
            (
                RECT {
                    top: middle,
                    ..layout.spin
                },
                GLYPH_CHEVRON_DOWN,
                -1,
            ),
        ];

        let font = glyph_icon::icon_font(glyph_icon::round_size(scale(CHEVRON_SIZE, dpi)));
        let old = SelectObject(hdc, font.into());
        for (rect, glyph, direction) in halves {
            let pressed = state.enabled && state.spin_pressed == Some(direction);
            if pressed {
                let fill = CreateSolidBrush(p.field_selection);
                let _ = FillRect(hdc, &rect, fill);
                let _ = DeleteObject(fill.into());
            }
            let _ = SetTextColor(
                hdc,
                match (state.enabled, pressed) {
                    (false, _) => p.text_disabled,
                    (_, true) => p.field_selection_text,
                    _ => p.field_text,
                },
            );
            let mut wide = [glyph];
            let mut r = rect;
            let _ = DrawTextW(
                hdc,
                &mut wide,
                &mut r,
                DRAW_TEXT_FORMAT((DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX).0),
            );
        }
        SelectObject(hdc, old);
    }
}
