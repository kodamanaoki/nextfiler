use super::drag;
use super::state::{TabItem, TabLayout, TabState};
use crate::presentation::constants::layout::{TAB_CORNER_RADIUS, TAB_DROP_INDICATOR_WIDTH};
use crate::presentation::theme::TabColors;
use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{
    BS_SOLID, BeginPaint, BeginPath, BitBlt, CombineRgn, CreateCompatibleBitmap,
    CreateCompatibleDC, CreatePen, CreateRectRgn, CreateRoundRectRgn, CreateSolidBrush,
    DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, EndPaint,
    EndPath, ExtCreatePen, FillRect, FillRgn, HDC, HFONT, HRGN, LOGBRUSH, LineTo, MoveToEx,
    PAINTSTRUCT, PS_ENDCAP_SQUARE, PS_GEOMETRIC, PS_JOIN_MITER, PS_SOLID, RGN_OR, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, StrokePath, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx, GetClientRect};

/// WM_PAINT ハンドラ。ダブルバッファリングで全タブを描画する。
pub(crate) unsafe fn paint(window: HWND, state: &TabState) -> LRESULT {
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

        // 全体背景塗りつぶし
        let bg_brush = CreateSolidBrush(state.colors.tab_normal_bg);
        let _ = FillRect(mem_dc, &client_rect, bg_brush);
        let _ = DeleteObject(bg_brush.into());

        // ドラッグ並べ替え中（#901）は掴んだタブを最後へ回し、他タブの上に重ねて描く。
        let dragging = state.drag.as_ref().map(|d| {
            (
                d.index,
                drag::clamp_offset(&state.layouts, d.index, d.dx),
                drag::drop_index(&state.layouts, d.index, d.dx),
            )
        });

        // 各タブ描画
        for (i, layout) in state.layouts.iter().enumerate() {
            if dragging.is_some_and(|(dragged, _, _)| dragged == i) {
                continue;
            }
            if let Some(item) = state.items.get(i) {
                let is_selected = state.selected_index == Some(i);
                let is_hovered = state.hovered_tab_index == Some(i);
                let is_close_hovered = state.hovered_close_index == Some(i);
                draw_tab(
                    mem_dc,
                    layout,
                    item,
                    is_selected,
                    is_hovered,
                    is_close_hovered,
                    &state.colors,
                    state.font,
                    state.dpi,
                );
            }
        }

        if let Some((dragged, dx, target)) = dragging {
            if let Some(x) = drag::indicator_x(&state.layouts, dragged, target) {
                draw_drop_indicator(mem_dc, x, height, state.colors.tab_drag_indicator, state.dpi);
            }
            if let (Some(layout), Some(item)) =
                (state.layouts.get(dragged), state.items.get(dragged))
            {
                // 掴んでいる間は hover 扱いで描き、地から浮いて見えるようにする（選択中タブは
                // `draw_tab` が選択色を優先するのでそのまま）。×ボタンの hover は出さない。
                draw_tab(
                    mem_dc,
                    &drag::offset_layout(layout, dx),
                    item,
                    state.selected_index == Some(dragged),
                    true,
                    false,
                    &state.colors,
                    state.font,
                    state.dpi,
                );
            }
        }

        // mem_dc → hdc にコピー
        let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(window, &ps);
        LRESULT(0)
    }
}

/// タブ一枚を GDI で描画する。
///
/// - `is_selected`: 選択中タブ（下辺区切り線を描画しない）
/// - `is_hovered`: ホバー中タブ（背景色を変える）
/// - `is_close_hovered`: ×ボタン上にカーソルあり（ホバー色で描画）
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn draw_tab(
    hdc: HDC,
    layout: &TabLayout,
    item: &TabItem,
    is_selected: bool,
    is_hovered: bool,
    is_close_hovered: bool,
    colors: &TabColors,
    font: HFONT,
    dpi: u32,
) {
    unsafe {
        // タブ背景
        let bg_color = if is_selected {
            colors.tab_selected_bg
        } else if is_hovered {
            colors.tab_hover_bg
        } else {
            colors.tab_normal_bg
        };
        let bg_brush = CreateSolidBrush(bg_color);

        // ハイコントラスト（#905）では上辺の角丸を落とし、hover は面ではなく 1px 枠で示す。
        // 選択タブだけは面（`COLOR_HIGHLIGHT`）で塗る — 地とレイヤーが同色なので、面を作らないと
        // どのタブが選択中か分からなくなる。文字と×は `tab_selected_text_color` へ切り替える。
        if colors.high_contrast {
            let _ = FillRect(hdc, &layout.tab_rect, bg_brush);
            if is_hovered && !is_selected {
                let hover_brush = CreateSolidBrush(colors.hover_stroke);
                let _ =
                    windows::Win32::Graphics::Gdi::FrameRect(hdc, &layout.tab_rect, hover_brush);
                let _ = DeleteObject(hover_brush.into());
            }
        } else if is_selected || is_hovered {
            // 上辺のみ角丸: 角丸リージョン + 下部矩形を OR 合成
            let radius = TAB_CORNER_RADIUS * dpi as i32 / 96;
            let diameter = radius * 2;
            let r = &layout.tab_rect;
            let round_rgn: HRGN =
                CreateRoundRectRgn(r.left, r.top, r.right, r.bottom, diameter, diameter);
            let bottom_rgn: HRGN = CreateRectRgn(r.left, r.bottom - radius, r.right, r.bottom);
            let combined_rgn: HRGN = CreateRectRgn(0, 0, 0, 0);
            let _ = CombineRgn(
                Some(combined_rgn),
                Some(round_rgn),
                Some(bottom_rgn),
                RGN_OR,
            );
            let _ = FillRgn(hdc, combined_rgn, bg_brush);
            let _ = DeleteObject(round_rgn.into());
            let _ = DeleteObject(bottom_rgn.into());
            let _ = DeleteObject(combined_rgn.into());
        } else {
            let _ = FillRect(hdc, &layout.tab_rect, bg_brush);
        }
        let _ = DeleteObject(bg_brush.into());

        // 下辺区切り線（選択中タブには描画しない）
        if !is_selected {
            let sep_pen = CreatePen(PS_SOLID, 1, colors.tab_separator_color);
            let old_pen = SelectObject(hdc, sep_pen.into());
            let _ = MoveToEx(hdc, layout.tab_rect.left, layout.tab_rect.bottom - 1, None);
            let _ = LineTo(hdc, layout.tab_rect.right, layout.tab_rect.bottom - 1);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(sep_pen.into());
        }

        // アイコン描画（#75 で設定されたアイコンがあれば）
        if let Some(icon) = item.icon
            && !icon.is_invalid()
        {
            let icon_w = layout.icon_rect.right - layout.icon_rect.left;
            let icon_h = layout.icon_rect.bottom - layout.icon_rect.top;
            let _ = DrawIconEx(
                hdc,
                layout.icon_rect.left,
                layout.icon_rect.top,
                icon,
                icon_w,
                icon_h,
                0,
                None,
                DI_NORMAL,
            );
        }

        // テキスト描画
        if !font.is_invalid() {
            SelectObject(hdc, font.into());
        }
        let _ = SetBkMode(hdc, TRANSPARENT);
        // 選択タブは自分の地に合う文字色で描く。ライト/ダークでは通常タブと同値（#905）。
        let text_color = if is_selected {
            colors.tab_selected_text_color
        } else {
            colors.tab_text_color
        };
        let _ = SetTextColor(hdc, text_color);
        let mut text_rect = layout.text_rect;
        let _ = crate::presentation::text_draw::draw_text(
            hdc,
            &item.caption,
            &mut text_rect,
            DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        // ×ボタン描画。選択タブの上では文字と同じ色に揃える（ハイコントラストで選択面へ沈むのを
        // 防ぐ。ライト/ダークでは補助色のままにして従来の見た目を保つ, #905）。
        let close_color = if is_close_hovered {
            colors.tab_close_hover_color
        } else if is_selected && colors.high_contrast {
            colors.tab_selected_text_color
        } else {
            colors.tab_close_normal_color
        };
        draw_close_button(hdc, &layout.close_btn_rect, close_color, dpi);
    }
}

/// ドロップ先を示す縦線を描く（#901）。`x` はタブ同士の境界で、線はその上に跨がせる。
pub(crate) unsafe fn draw_drop_indicator(
    hdc: HDC,
    x: i32,
    height: i32,
    color: COLORREF,
    dpi: u32,
) {
    unsafe {
        let width = (TAB_DROP_INDICATOR_WIDTH * dpi as i32 / 96).max(TAB_DROP_INDICATOR_WIDTH);
        let rect = RECT {
            left: x - width / 2,
            top: 0,
            right: x - width / 2 + width,
            bottom: height,
        };
        let brush = CreateSolidBrush(color);
        let _ = FillRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// ×ボタンを 2 本の斜め線で描画する。
pub(crate) unsafe fn draw_close_button(hdc: HDC, rect: &RECT, color: COLORREF, dpi: u32) {
    unsafe {
        // ペン幅: 96dpi で 2px、DPI に比例してスケール
        let pen_width = (dpi as i32 * 2 / 96).max(2);
        let lb = LOGBRUSH {
            lbStyle: BS_SOLID,
            lbColor: color,
            lbHatch: 0,
        };
        let pen = ExtCreatePen(
            PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_SQUARE | PS_JOIN_MITER,
            pen_width as u32,
            &lb,
            None,
        );
        let old_pen = SelectObject(hdc, pen.into());

        let m = (rect.right - rect.left) / 4;
        // BeginPath + StrokePath でパスを定義してから一括描画する。
        // StrokePath は両端を対称に扱うため LineTo exclusive の非対称問題が生じない。
        let _ = BeginPath(hdc);
        let _ = MoveToEx(hdc, rect.left + m, rect.top + m, None);
        let _ = LineTo(hdc, rect.right - m, rect.bottom - m);
        let _ = MoveToEx(hdc, rect.left + m, rect.bottom - m, None);
        let _ = LineTo(hdc, rect.right - m, rect.top + m);
        let _ = EndPath(hdc);
        let _ = StrokePath(hdc);

        SelectObject(hdc, old_pen);
        let _ = DeleteObject(pen.into());
    }
}
