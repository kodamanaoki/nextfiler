use super::state::{BreadcrumbState, HitZone, SegmentLayout};
use crate::presentation::constants::layout::BREADCRUMB_CORNER_RADIUS;
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::glass_buffer::{GlassBuffer, TextTheme};
use crate::presentation::glyph_icon;
use crate::presentation::theme::BreadcrumbColors;
use windows::Win32::Foundation::{HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, HDC, PAINTSTRUCT, SRCCOPY, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// セグメント間に置く Fluent のシェブロン（ChevronRight）。
const GLYPH_CHEVRON_RIGHT: u16 = 0xE76C;

/// 幅不足で先頭側を省略したときに描く記号。
const OVERFLOW_MARK: &str = "…";

/// WM_PAINT ハンドラ。ダブルバッファリングで全セグメントを描画する。
///
/// Mica 帯（#822）が有効なときは、背景を塗らずに 32bpp DIB（[`GlassBuffer`]）へ描き、
/// テキストは `DrawThemeTextEx`（アルファ保持）で載せて Mica を透かす。無効なときは
/// 従来どおり DDB＋GDI の不透明描画へフォールバックする。
pub(crate) unsafe fn paint(window: HWND, state: &BreadcrumbState) -> LRESULT {
    unsafe {
        let mut client_rect = RECT::default();
        let _ = GetClientRect(window, &mut client_rect);
        let width = client_rect.right;
        let height = client_rect.bottom;

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);

        // Mica 有効時は 32bpp DIB へ描いて Mica を透かす。DIB 生成に失敗、または非 Mica の
        // ときは下の従来 DDB 描画へフォールバックする。
        if state.mica_active
            && let Some(buf) = GlassBuffer::begin(hdc, width, height)
        {
            paint_into(buf.hdc(), &client_rect, state, true);
            buf.commit(hdc);
            let _ = EndPaint(window, &ps);
            return LRESULT(0);
        }

        // 従来の DDB ダブルバッファ（非 Mica、またはフォールバック）。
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

/// バッファ DC（`hdc`）へ帯の中身を描く。`glass` のときは背景を塗らず（Mica を残す）、
/// テキストをアルファ付きで描く。
unsafe fn paint_into(hdc: HDC, client_rect: &RECT, state: &BreadcrumbState, glass: bool) {
    unsafe {
        if !glass {
            // 非 Mica は従来どおり不透明背景を敷く。
            let bg_brush = CreateSolidBrush(state.colors.bg);
            let _ = FillRect(hdc, client_rect, bg_brush);
            let _ = DeleteObject(bg_brush.into());
        }

        let _ = SetBkMode(hdc, TRANSPARENT);

        // グラス時はテーマハンドルを 1 枚だけ開いて全テキストで使い回す（非グラス時は使わない）。
        let text_theme = if glass { Some(TextTheme::open()) } else { None };

        if state.overflowed {
            draw_overflow_mark(hdc, state, client_rect, text_theme.as_ref());
        }

        // hover / pressed バックプレートはアンチエイリアス角丸で描く（グラス上でもアルファ 255）。
        let canvas = AaCanvas::new(hdc);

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
                state.hovered == Some(layout.index),
                state.pressed == Some(HitZone::Segment(layout.index)),
                state,
            );
        }
    }
}

/// 省略記号を帯の左端へ描く。
///
/// クリックしても何も起きない（省略された祖先へのフライアウトは #825 の範囲）。
/// ここでの役割は「左に続きがある」ことを示し、末尾（カレント）を必ず見せること。
unsafe fn draw_overflow_mark(
    hdc: HDC,
    state: &BreadcrumbState,
    client_rect: &RECT,
    text_theme: Option<&TextTheme>,
) {
    unsafe {
        let rect = RECT {
            left: super::side_padding(state.dpi),
            top: client_rect.top,
            right: super::side_padding(state.dpi) + super::overflow_mark_width(state.dpi),
            bottom: client_rect.bottom,
        };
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

/// セグメント 1 つ（バックプレート + ラベル + 直後のシェブロン）を描画する。
#[allow(clippy::too_many_arguments)]
unsafe fn draw_segment(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    text_theme: Option<&TextTheme>,
    layout: &SegmentLayout,
    label: &str,
    is_hovered: bool,
    is_pressed: bool,
    state: &BreadcrumbState,
) {
    unsafe {
        let colors: &BreadcrumbColors = &state.colors;

        // hover / 押下のバックプレート。角丸はリスト/ツリーの選択（#675）と揃えて 2px。
        // グラス上でもアルファ 255 で載るよう、GDI の FillRgn ではなく GDI+ の角丸塗りを使う
        // （GDI+ が使えないフォールバック時のみ GDI 矩形へ落ちる）。
        //
        // ハイコントラスト（#905）では角丸を落とし、塗りの代わりに `hover_stroke` の 1px 枠で
        // 示す。ラベルは地の文字色のまま読めるので、面を作らないほうが確実。
        if is_hovered || is_pressed {
            let bg = if is_pressed {
                colors.pressed_bg
            } else {
                colors.hover_bg
            };
            let radius = if colors.high_contrast {
                0
            } else {
                BREADCRUMB_CORNER_RADIUS * state.dpi as i32 / 96
            };
            if colors.high_contrast {
                match canvas {
                    Some(c) => c.frame_round_rect(
                        layout.segment_rect,
                        radius,
                        colors.hover_stroke,
                        1.0,
                    ),
                    None => {
                        let brush = CreateSolidBrush(colors.hover_stroke);
                        let _ = windows::Win32::Graphics::Gdi::FrameRect(
                            hdc,
                            &layout.segment_rect,
                            brush,
                        );
                        let _ = DeleteObject(brush.into());
                    }
                }
            } else {
                match canvas {
                    Some(c) => c.fill_round_rect(layout.segment_rect, radius, bg),
                    None => {
                        let brush = CreateSolidBrush(bg);
                        let _ = FillRect(hdc, &layout.segment_rect, brush);
                        let _ = DeleteObject(brush.into());
                    }
                }
            }
        }

        // ラベル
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

        // 直後のシェブロン。HICON を都度作らず、アイコンフォントのまま描く。
        if let Some(chevron_rect) = layout.chevron_rect {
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
