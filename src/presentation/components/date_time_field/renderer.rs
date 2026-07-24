//! 日時入力欄の採寸と描画（#996）。
//!
//! 配色は [`dialog_theme::palette_for`] から取る。ダイアログ本体には作成時のモードが
//! 凍結されている（#903）ので、親を引いて同じ面を使えば開いている窓の中で明暗が混ざらない。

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

/// Fluent アイコンの上下シェブロン。スピンボタンのグリフに使う。
const GLYPH_CHEVRON_UP: u16 = 0xE70E;
const GLYPH_CHEVRON_DOWN: u16 = 0xE70D;

/// 96 DPI 基準の左右余白。
const PADDING_X: i32 = 5;
/// 96 DPI 基準のスピンボタン幅。標準の up-down コントロールに合わせる。
const SPIN_WIDTH: i32 = 17;
/// 96 DPI 基準のシェブロン描画サイズ。
const CHEVRON_SIZE: i32 = 8;

fn scale(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

pub(crate) fn dpi_of(window: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(window) };
    if dpi == 0 { 96 } else { dpi }
}

/// 採寸結果。クリック位置の判定と描画で共用する。
pub(crate) struct Layout {
    /// セグメントごとの矩形（`Editor::segments` と同じ添字）。
    pub rects: Vec<RECT>,
    /// スピンボタン全体。上半分が増、下半分が減。
    pub spin: RECT,
}

impl Layout {
    /// 点を含むセグメントの添字。
    pub fn segment_at(&self, x: i32, y: i32) -> Option<usize> {
        self.rects
            .iter()
            .position(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    }

    pub fn hits_spin(&self, x: i32, y: i32) -> bool {
        x >= self.spin.left && x < self.spin.right && y >= self.spin.top && y < self.spin.bottom
    }
}

/// このダイアログ（親）に凍結された配色。
pub(crate) fn palette(window: HWND) -> DialogPalette {
    let host = unsafe { GetParent(window) }.unwrap_or(window);
    dialog_theme::palette_for(host)
}

/// セグメント列を左から並べて採寸する。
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

/// `WM_PAINT` ハンドラ。ダブルバッファリングで枠・値・スピンボタンを描く。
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
            // スピンボタンへ食い込む分は描かない（狭い幅で値が潜り込むのを防ぐ）。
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
            let mut wide: Vec<u16> = state.editor.segment_text(index).encode_utf16().collect();
            let mut r = draw_rect;
            let _ = DrawTextW(
                hdc,
                &mut wide,
                &mut r,
                DRAW_TEXT_FORMAT((DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX).0),
            );
        }

        draw_spin(hdc, window, &layout, state, &p);
    }
}

/// 上下 2 段のスピンボタンを描く。押下中の段はテーマの選択色で塗る。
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
