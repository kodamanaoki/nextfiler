//! コマンドバー（#677）の描画。
//!
//! WinUI の `AppBarButton` に倣い、通常時はボタンの枠も塗りも描かず帯と一体にする。
//! hover / pressed のときだけ角丸バックプレートを敷き、その上へグリフを載せる。
//! 角丸は #675 で導入した [`AaCanvas`] のアンチエイリアス描画を使う（GDI の `RoundRect` は
//! 角が階段状に濁る）。GDI+ が使えない場合は角丸なしの矩形へフォールバックする。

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

/// WM_PAINT ハンドラー。ダブルバッファリングでバー全体を描画する。
///
/// Mica 帯（#822）が有効なときは 32bpp DIB（[`GlassBuffer`]）へ描き、背景を塗らずに
/// Mica を透かす。アイコン（`DrawIconEx`）と角丸バックプレート（GDI+）はアルファを持つため
/// グラス上でもそのまま載る。無効なときは従来どおり DDB＋不透明背景へフォールバックする。
pub(crate) unsafe fn paint(window: HWND, state: &CommandBarState) -> LRESULT {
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

/// バッファ DC（`hdc`）へバーの中身を描く。`glass` のときは背景を塗らず（Mica を残す）、
/// 区切り線もアルファ付き（GDI+）で描く。
unsafe fn paint_into(hdc: HDC, client_rect: &RECT, state: &CommandBarState, glass: bool) {
    unsafe {
        if !glass {
            // 帯の地。親の WM_PAINT と同色のため、境目が見えないまま溶け込む。
            let bg_brush = CreateSolidBrush(state.colors.bar_bg);
            let _ = FillRect(hdc, client_rect, bg_brush);
            let _ = DeleteObject(bg_brush.into());
        }

        // AaCanvas は WM_PAINT につき 1 枚（行ごとに作ると生成コストが乗る）。
        let canvas = AaCanvas::new(hdc);

        for &sep in &state.separators {
            // グラス上ではアルファを持つ GDI+ で描く（GDI の FillRect はアルファ 0 で消える）。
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

/// ボタン 1 個を描く。
///
/// 無効なボタンは hover / pressed のバックプレートを敷かない（触れないことを見た目で示す）。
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
        // ハイコントラストでは角丸を落とし、hover / pressed を塗りではなく 1px 枠で示す（#905）。
        // アイコンは `apply_theme` の時点で色を焼き込んだ `HICON` なので、面を
        // `COLOR_HIGHLIGHT` で塗ると前景だけ取り残されてコントラストが崩れる。
        let radius = if colors.high_contrast {
            0
        } else {
            COMMAND_BAR_CORNER_RADIUS * dpi as i32 / 96
        };

        if button.enabled {
            if colors.high_contrast {
                // HC は塗りでなく 1px 枠。フェードしない（#682 は面の濃さでしか表せない）ので
                // hover の有無だけを見る。
                if is_pressed || hover_alpha > 0.0 {
                    frame_backplate(hdc, canvas, layout.rect, radius, colors.hover_stroke);
                }
            } else if is_pressed {
                // 押下は手応えなので待たせない（フェードするのは hover だけ）。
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

        // キーボードフォーカスの枠は、hover/pressed の有無や有効・無効に関わらず描く
        // （フォーカスがどこにあるか分からなくなるのを防ぐ）。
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

/// 角丸の塗り。GDI+ が使えないときは角丸なしの矩形で代替する。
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

/// hover のバックプレートを濃さ `alpha`（0..=1）で敷く（#682）。
///
/// Mica 帯（#822）では地を塗らずグラスを透かすので、補間の始点になる「地の色」が存在しない。
/// GDI+ が使えるならアルファ付きで**重ねる**ことでどちらの経路も同じ 1 本で扱える。
/// GDI+ が無いときだけ `ground`（帯の地）との補間へ落とす — このフォールバックは `alpha == 1`
/// で従来の不透明塗りに一致するので、グラス上でも hover 自体が消えることはない。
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

/// 角丸の 1px 枠。GDI+ が使えないときは直角の `FrameRect` へフォールバックする。
///
/// ハイコントラスト（#905）では hover / pressed の表現そのものがこの枠なので、GDI+ 不在でも
/// 描かないわけにいかない（塗りと違って「無くても分かる」装飾ではない）。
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
