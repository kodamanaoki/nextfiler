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

/// セグメント間に置く Fluent のシェブロン（ChevronRight）。
const GLYPH_CHEVRON_RIGHT: u16 = 0xE76C;

/// 幅不足で先頭側を省略したときに描く記号。
const OVERFLOW_MARK: &str = "…";

/// WM_PAINT ハンドラー。ダブルバッファリングで全セグメントを描画する。
///
/// Mica 帯（#822）が有効なときは、帯の地を塗らずに 32bpp DIB（[`GlassBuffer`]）へ描き、
/// 入力欄の島（#2609）だけを不透明化して載せる（島の外周と角丸の隅は Mica を透かす）。
/// テキストは `DrawThemeTextEx`（アルファ保持）で島の上へ載せる。無効なときは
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
            // 島の領域を不透明化する（角丸の外周はアルファ 0 のまま Mica を透かす）。
            //
            // GDI+ の塗りはアルファ 255 を自分で書くので通常経路では冗長だが、GDI+ が
            // 使えない環境のフォールバック（GDI の `FillRect`）は書かない。島が透けると
            // 文字が読めなくなるため、経路によらずここで立てる（DriveBar の paint と同型）。
            let (field, radius) = field_layout(client_rect, state.dpi, state.colors.high_contrast);
            buf.opacify_round_rect(field, radius);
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

/// バッファ DC（`hdc`）へ帯の中身を描く。`glass` のときは帯の地を塗らず（Mica を残す）、
/// 島の上へテキストをアルファ付きで描く。島の不透明化（アルファ）は呼び出し側が
/// `opacify_round_rect` で行う。
unsafe fn paint_into(hdc: HDC, client_rect: &RECT, state: &BreadcrumbState, glass: bool) {
    unsafe {
        if !glass {
            // 非 Mica は従来どおり不透明背景を敷く。
            let bg_brush = CreateSolidBrush(state.colors.bg);
            let _ = FillRect(hdc, client_rect, bg_brush);
            let _ = DeleteObject(bg_brush.into());
        }

        // hover / pressed バックプレートと同じ GDI+ の描画面。島もこれで描く。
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

        // グラス時はテーマハンドルを 1 枚だけ開いて全テキストで使い回す（非グラス時は使わない）。
        let text_theme = if glass { Some(TextTheme::open()) } else { None };

        // hover / pressed バックプレートはアンチエイリアス角丸で描く（グラス上でもアルファ 255）。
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

/// 島の (面, 枠) の色。非 HC は面を `field_bg` から `field_hover_bg` へ `hover_alpha` で補間し、
/// HC（#905）は面を変えず、hover 中だけ枠を `hover_stroke` にする（DriveBar と同じ規則）。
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

/// 入力欄の島（#2609）を描く。面は `field_bg`、縁は `field_border` の 1px 枠。
///
/// グラス上でもアルファ 255 で載るよう GDI+ の角丸塗りを使う（無いときは GDI 矩形で、
/// 不透明化は呼び出し側の `opacify_round_rect` が担う）。帯全体への hover は
/// `hover_alpha`（0..=1）で面（HC では枠）の色へ反映する。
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

/// hover / 押下のバックプレートを描く。
///
/// 角丸はリスト/ツリーの選択（#675）と揃えて 2px。グラス上でもアルファ 255 で載るよう、
/// GDI の `FillRgn` ではなく GDI+ の角丸塗りを使う（GDI+ が使えないフォールバック時のみ
/// GDI 矩形へ落ちる）。
///
/// ハイコントラスト（#905）では角丸を落とし、塗りの代わりに `hover_stroke` の 1px 枠で
/// 示す。ラベルは地の文字色のまま読めるので、面を作らないほうが確実。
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
        // 押下は手応えなので待たせない。hover だけを濃さで表す（#682）。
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
        // バックプレートは島（`field_bg`、不透明）の上に載る。GDI+ が使えるならアルファ付きで
        // 重ね、無いときだけ島の面との補間へ落とす（`alpha == 1` で従来の不透明塗りに一致する）。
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

/// 省略記号を帯の左端へ描く。
///
/// 「左に続きがある」ことを示すとともに、クリックで省略された祖先のフライアウトを出す
/// 入口でもある（#825）ため、hover / 押下のバックプレートを持つ。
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

/// セグメント 1 つ（バックプレート + ラベル + 直後のシェブロン）を描画する。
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
            // 押せる要素（子フォルダーのフライアウト, #825）なので hover / 押下を返す。
            // 子一覧の取得待ち（`pending_chevron`）も押下として描き、待っていることを見せる。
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
        assert_ne!(c.hover_stroke, c.field_border, "前提: 枠色が切り替わる");
    }

    /// Mica の島（#2609）: 描いて不透明化すると、島の中央はアルファ 255・角丸の隅は 0（Mica を
    /// 透かす）になる。GDI+ 経路と GDI フォールバック経路の両方で同じ結果になること
    /// （後者は描画がアルファを書かないので `opacify_round_rect` が無いと中央も 0 に落ちる）。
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
                    assert!(canvas.is_some(), "GDI+ が使えない");
                }
                draw_field(buf.hdc(), canvas.as_ref(), field, radius, &colors, 0.0);
                buf.opacify_round_rect(field, radius);
            }
            let center = unsafe { buf.pixel_for_test(32, 12) };
            let corner = unsafe { buf.pixel_for_test(0, 0) };
            unsafe { buf.commit(HDC::default()) };
            assert_eq!(
                center.3, 0xFF,
                "use_gdiplus={use_gdiplus}: 島の中央が透ける"
            );
            assert_eq!(
                corner.3, 0,
                "use_gdiplus={use_gdiplus}: 角丸の隅が塗られている"
            );
        }
        if let Some(t) = token {
            gdiplus::shutdown(t);
        }
    }
}
