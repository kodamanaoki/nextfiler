use super::state::{BreadcrumbState, HitZone, SegmentLayout};
use crate::presentation::constants::layout::BREADCRUMB_CORNER_RADIUS;
use crate::presentation::glyph_icon;
use crate::presentation::theme::BreadcrumbColors;
use windows::Win32::Foundation::{HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateRoundRectRgn, CreateSolidBrush,
    DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, FillRect, FillRgn, HDC, HRGN, PAINTSTRUCT, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// セグメント間に置く Fluent のシェブロン（ChevronRight）。
const GLYPH_CHEVRON_RIGHT: u16 = 0xE76C;

/// 幅不足で先頭側を省略したときに描く記号。
const OVERFLOW_MARK: &str = "…";

/// WM_PAINT ハンドラ。ダブルバッファリングで全セグメントを描画する。
pub(crate) unsafe fn paint(window: HWND, state: &BreadcrumbState) -> LRESULT {
    unsafe {
        let mut client_rect = RECT::default();
        let _ = GetClientRect(window, &mut client_rect);
        let width = client_rect.right;
        let height = client_rect.bottom;

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);

        // ダブルバッファリング（ちらつき防止）
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, width, height);
        let old_bmp = SelectObject(mem_dc, bmp.into());

        let bg_brush = CreateSolidBrush(state.colors.bg);
        let _ = FillRect(mem_dc, &client_rect, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        let _ = SetBkMode(mem_dc, TRANSPARENT);

        if state.overflowed {
            draw_overflow_mark(mem_dc, state, &client_rect);
        }

        for layout in &state.layouts {
            let Some(segment) = state.segments.get(layout.index) else {
                continue;
            };
            draw_segment(
                mem_dc,
                layout,
                &segment.label,
                state.hovered == Some(layout.index),
                state.pressed == Some(HitZone::Segment(layout.index)),
                state,
            );
        }

        let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(window, &ps);
        LRESULT(0)
    }
}

/// 省略記号を帯の左端へ描く。
///
/// クリックしても何も起きない（省略された祖先へのフライアウトは #825 の範囲）。
/// ここでの役割は「左に続きがある」ことを示し、末尾（カレント）を必ず見せること。
unsafe fn draw_overflow_mark(hdc: HDC, state: &BreadcrumbState, client_rect: &RECT) {
    unsafe {
        if !state.font.is_invalid() {
            SelectObject(hdc, state.font.into());
        }
        let _ = SetTextColor(hdc, state.colors.chevron_color);
        let mut wide: Vec<u16> = OVERFLOW_MARK.encode_utf16().collect();
        let mut rect = RECT {
            left: super::side_padding(state.dpi),
            top: client_rect.top,
            right: super::side_padding(state.dpi) + super::overflow_mark_width(state.dpi),
            bottom: client_rect.bottom,
        };
        let _ = DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
    }
}

/// セグメント 1 つ（バックプレート + ラベル + 直後のシェブロン）を描画する。
unsafe fn draw_segment(
    hdc: HDC,
    layout: &SegmentLayout,
    label: &str,
    is_hovered: bool,
    is_pressed: bool,
    state: &BreadcrumbState,
) {
    unsafe {
        let colors: &BreadcrumbColors = &state.colors;

        // hover / 押下のバックプレート。角丸はリスト/ツリーの選択（#675）と揃えて 2px。
        if is_hovered || is_pressed {
            let bg = if is_pressed {
                colors.pressed_bg
            } else {
                colors.hover_bg
            };
            let brush = CreateSolidBrush(bg);
            let radius = BREADCRUMB_CORNER_RADIUS * state.dpi as i32 / 96;
            let diameter = radius * 2;
            let r = &layout.segment_rect;
            let rgn: HRGN =
                CreateRoundRectRgn(r.left, r.top, r.right, r.bottom, diameter, diameter);
            let _ = FillRgn(hdc, rgn, brush);
            let _ = DeleteObject(rgn.into());
            let _ = DeleteObject(brush.into());
        }

        // ラベル
        if !state.font.is_invalid() {
            SelectObject(hdc, state.font.into());
        }
        let _ = SetTextColor(hdc, colors.text_color);
        let mut wide: Vec<u16> = label.encode_utf16().collect();
        let mut text_rect = layout.text_rect;
        let _ = DrawTextW(
            hdc,
            &mut wide,
            &mut text_rect,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        // 直後のシェブロン。HICON を都度作らず、アイコンフォントのまま描く。
        if let Some(chevron_rect) = layout.chevron_rect {
            let size = super::chevron_glyph_size(state.dpi);
            let font = glyph_icon::icon_font(size);
            let old = SelectObject(hdc, font.into());
            let _ = SetTextColor(hdc, colors.chevron_color);
            let mut glyph = [GLYPH_CHEVRON_RIGHT];
            let mut rect = chevron_rect;
            let _ = DrawTextW(
                hdc,
                &mut glyph,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(hdc, old);
        }
    }
}
