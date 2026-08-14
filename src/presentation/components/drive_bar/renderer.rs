//! DriveBar（#832）の描画。
//!
//! Mica 帯（#822）上で「不透明の島」として見せるため、島（角丸フィールド）を
//! [`AaCanvas`] のアンチエイリアス角丸で**アルファ 255**に塗り、その上へドライブ名と
//! ドロップダウン用シェブロンを載せる。テキストはグラス上で `DrawTextW` がアルファ 0 を
//! 残して消えるため、[`TextTheme`]（`DrawThemeTextEx` の `DTT_COMPOSITED`）で描く。
//!
//! Mica が無効な環境（延長なし）では帯地＋不透明フィールドの従来どおりの見た目に落ちる。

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

/// WM_PAINT ハンドラー。ダブルバッファリングで島を描画する。
///
/// Mica 有効時は 32bpp DIB（[`GlassBuffer`]）へ描き、島の外周を塗らずに Mica を透かす。
/// 無効／DIB 生成失敗時は従来 DDB＋不透明背景へフォールバックする。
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
            // 島の領域を不透明化する（角丸の外周はアルファ 0 のまま Mica を透かす）。
            //
            // GDI+ の塗りはアルファ 255 を自分で書くので通常経路では冗長だが、GDI+ が
            // 使えない環境のフォールバック（GDI の `FillRect`）は書かない。島が透けると
            // ドライブ名が読めなくなるため、経路によらずここで立てる。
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

/// バッファ DC（`hdc`）へ島の中身を描く。`glass` のときは外周を塗らず（Mica を残す）、
/// テキストをアルファ付きで描く。島の不透明化（アルファ）は呼び出し側が `opacify_round_rect`
/// で行う。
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
            // 非 Mica は島の外周を帯地で塗り、コマンドバーと溶け込ませる。
            let bg_brush = CreateSolidBrush(colors.band_bg);
            let _ = FillRect(hdc, client_rect, bg_brush);
            let _ = DeleteObject(bg_brush.into());
        }

        let canvas = AaCanvas::new(hdc);

        // 島（フィールド）本体。グラス上でもアルファ 255 で載るよう GDI+ の角丸塗りを使う。
        //
        // ハイコントラスト（#905）では角丸を落とし、hover を面ではなく**枠の色**で示す。
        // 面はシステム配色の 2 値（地か選択か）しか無く、hover 用の中間色を作れないため。
        let hc = colors.high_contrast;
        let radius = if hc { 0 } else { layout.radius };
        let hover_alpha = state.hover_alpha();
        // 島は不透明に塗る（グラス上でもアルファ 255）ので、地の色が分かっており
        // 補間で足りる（#682）。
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

/// 選択中のドライブ名を島の左側へ描く。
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

/// ドロップダウン用の下向きシェブロンを島の右端へ描く。HICON を都度作らずアイコンフォントで描く。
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
