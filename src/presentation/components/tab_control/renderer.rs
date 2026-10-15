use super::scroll::{self, ScrollDir};
use super::state::{TabDropTarget, TabHoverTarget, TabItem, TabLayout, TabState};
use super::{drag, new_tab_button, spinner};
use crate::presentation::constants::layout::{
    TAB_CORNER_RADIUS, TAB_NEW_BUTTON_GLYPH_SIZE, TAB_SCROLL_GLYPH_SIZE,
};
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::glyph_icon;
use crate::presentation::motion;
use crate::presentation::theme::TabColors;
use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{
    BS_SOLID, BeginPaint, BeginPath, BitBlt, CombineRgn, CreateCompatibleBitmap,
    CreateCompatibleDC, CreatePen, CreateRectRgn, CreateRoundRectRgn, CreateSolidBrush, DT_CENTER,
    DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, EndPaint,
    EndPath, ExtCreatePen, FillRect, FillRgn, FrameRect, HDC, HFONT, HRGN, IntersectClipRect,
    LOGBRUSH, LineTo, MoveToEx, PAINTSTRUCT, PS_ENDCAP_ROUND, PS_ENDCAP_SQUARE, PS_GEOMETRIC,
    PS_JOIN_MITER, PS_SOLID, RGN_OR, RestoreDC, SRCCOPY, SaveDC, SelectObject, SetBkMode,
    SetTextColor, StrokePath, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx, GetClientRect};

/// タブ 1 枚を描くのに要る、タブ自身に紐づかない材料。
///
/// 配色・フォント・DPI に加えて、GDI+ の描画面（角丸とスピナー）とスピナーのコマ番号を運ぶ。
/// `WM_PAINT` につき 1 度だけ組み立てて全タブで使い回す（[`AaCanvas`] を行ごとに作ると
/// 生成コストが乗る）。
pub(crate) struct DrawContext<'a> {
    pub(crate) colors: &'a TabColors,
    pub(crate) font: HFONT,
    pub(crate) dpi: u32,
    /// GDI+ が使えないときは `None`。呼び出し側は GDI 描画へフォールバックする。
    pub(crate) canvas: Option<&'a AaCanvas>,
    /// 読み込み中スピナーのコマ番号（#679）。
    pub(crate) spinner_phase: u32,
}

/// タブ 1 枚に載せる hover の濃さ（0..=1）。
///
/// 通常は hover のフェード（#682）だが、**右クリックメニューが対象にしているタブだけは
/// ポインタが離れていても最大**にする（#1734）。ポップアップがキャプチャを取ると帯には
/// `WM_MOUSELEAVE` が届いて hover が消えるので、これが無いと「他 / 左 / 右を閉じる」を選ぶ
/// 瞬間に、どのタブを基準にしているかを示すものが画面上に 1 つも無くなる。
///
/// 選択中のタブに載せても [`draw_tab`] が選択色を優先するので見た目は変わらない——そちらは
/// 選択の強調そのものが目印になっている。
pub(crate) fn tab_hover_alpha(state: &TabState, index: usize) -> f32 {
    if state.menu_target == Some(index) {
        return 1.0;
    }
    state.hover.alpha(TabHoverTarget::Tab(index))
}

/// WM_PAINT ハンドラー。ダブルバッファリングで全タブを描画する。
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

        // 中身は `mem_dc` を消す前に描き切る。GDI+ の描画面（`AaCanvas`）は HDC に紐づいて
        // おり、`DeleteDC` の後まで生かすと解放時に無効な DC を触るため、ここで閉じ込める。
        paint_into(mem_dc, state, client_rect);

        // mem_dc → hdc にコピー
        let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(window, &ps);
        LRESULT(0)
    }
}

/// バッファ DC（`hdc`）へ帯の中身（全タブと帯の付属物）を描く。
///
/// タブは**窓の中だけ**に描く。横スクロール（#1257）では窓の外までタブ列が続くので、切らずに
/// 描くとシェブロンや + ボタンの上へ被さる。付属物はクリップを外してから描く。
unsafe fn paint_into(hdc: HDC, state: &TabState, client: RECT) {
    unsafe {
        // GDI+ の描画面はクリップを**張ってから**作る（`Graphics` は生成時の HDC のクリップを
        // 引き継ぐので、後から張ってもスピナーの円弧には効かない）。
        let saved = SaveDC(hdc);
        let _ = IntersectClipRect(
            hdc,
            state.geometry.viewport_left,
            client.top,
            state.geometry.viewport_right,
            client.bottom,
        );
        paint_tabs(hdc, state);
        paint_cross_drop_slot(hdc, state, client);
        let _ = RestoreDC(hdc, saved);

        // 帯の付属物（シェブロン #1257 / + ボタン #679）はクリップの外側。
        let canvas = AaCanvas::new(hdc);
        let ctx = draw_context(state, canvas.as_ref());
        if state.geometry.overflow {
            for dir in [ScrollDir::Left, ScrollDir::Right] {
                draw_scroll_button(
                    hdc,
                    &scroll::button_rect(dir, state.client_width, state.dpi),
                    dir,
                    state.hover.alpha(TabHoverTarget::Scroll(dir)),
                    scroll::can_scroll(&state.geometry, state.scroll_x, dir),
                    &ctx,
                );
            }
        }
        draw_new_tab_button(
            hdc,
            &new_tab_button::rect_for(
                &state.layouts,
                &state.geometry,
                state.client_width,
                state.dpi,
            ),
            // 反対ペインのタブを + へ運んでいる間（#1417 の複製）は hover と同じ見た目で示す。
            if state.cross_drop_hint == Some(TabDropTarget::NewTab) {
                1.0
            } else {
                state.hover.alpha(TabHoverTarget::NewTab)
            },
            &ctx,
        );
    }
}

/// 反対ペインから運ばれてきたタブの挿入位置に縦線を引く（#1417）。
///
/// 並べ替え（#901）でインジケーターを引かないのは掴んだタブが線の上に重なるからで、
/// ペイン間では掴んだタブはこの帯に居ないので線がそのまま見える。
unsafe fn paint_cross_drop_slot(hdc: HDC, state: &TabState, client: RECT) {
    let Some(TabDropTarget::Slot(slot)) = state.cross_drop_hint else {
        return;
    };
    let Some(x) = cross_drop_line_x(state, slot) else {
        return;
    };
    let width = super::layout::scale(2, state.dpi).max(1);
    let rect = RECT {
        left: x - width / 2,
        top: client.top,
        right: x - width / 2 + width,
        bottom: client.bottom,
    };
    unsafe {
        let brush = CreateSolidBrush(state.colors.tab_selected_text_color);
        let _ = FillRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// スロット `slot` の縦線の x（クライアント座標）。末尾なら最後のタブの右端、タブが無ければ
/// 見えている範囲の左端。
pub(crate) fn cross_drop_line_x(state: &TabState, slot: usize) -> Option<i32> {
    match state.layouts.get(slot) {
        Some(layout) => Some(layout.tab_rect.left),
        None => Some(
            state
                .layouts
                .last()
                .map_or(state.geometry.viewport_left, |l| l.tab_rect.right),
        ),
    }
}

/// 窓の中のタブを描く（クリップは呼び出し側で張ってある）。
unsafe fn paint_tabs(hdc: HDC, state: &TabState) {
    unsafe {
        // 角丸バックプレートとスピナーのアンチエイリアス描画面。1 枚だけ作って使い回す。
        let canvas = AaCanvas::new(hdc);
        let ctx = draw_context(state, canvas.as_ref());

        // ドラッグ並べ替え中（#901）は、掴んでいないタブを「落とした後の並び」で詰め直し、
        // 掴んだタブだけをポインタに追従させて最後に（他タブの上へ）描く。
        // 反対ペインの帯・一覧の右端の上へ運んでいる間（#1417 / #1497）は並べ替えではないので、掴んだタブは元の
        // 位置へ戻して描く（自分の帯に落とし先があるように見せない）。
        let dragging = state
            .drag
            .as_ref()
            .filter(|d| !d.is_carried_out())
            .map(|d| {
                let target = drag::drop_index(&state.layouts, d.index, d.dx, &state.geometry);
                (
                    d.index,
                    drag::clamp_offset(&state.layouts, d.index, d.dx, &state.geometry),
                    drag::slide_offsets(&state.layouts, d.index, target),
                )
            });

        // 各タブ描画
        for (i, layout) in state.layouts.iter().enumerate() {
            if let Some((dragged, _, _)) = &dragging
                && *dragged == i
            {
                continue;
            }
            if let Some(item) = state.items.get(i) {
                let is_selected = state.selected_index == Some(i);
                let hover_alpha = tab_hover_alpha(state, i);
                let close_alpha = state.close_hover.alpha(i);
                let offset = dragging.as_ref().map_or(0, |(_, _, offsets)| offsets[i]);
                let slid = drag::offset_layout(layout, offset);
                draw_tab(
                    hdc,
                    &slid,
                    item,
                    is_selected,
                    hover_alpha,
                    close_alpha,
                    &ctx,
                );
            }
        }

        if let Some((dragged, dx, _)) = dragging
            && let (Some(layout), Some(item)) =
                (state.layouts.get(dragged), state.items.get(dragged))
        {
            // 掴んでいる間は hover 扱いで描き、地から浮いて見えるようにする（選択中タブは
            // `draw_tab` が選択色を優先するのでそのまま）。×ボタンの hover は出さない。
            draw_tab(
                hdc,
                &drag::offset_layout(layout, dx),
                item,
                state.selected_index == Some(dragged),
                1.0,
                0.0,
                &ctx,
            );
        }
    }
}

fn draw_context<'a>(state: &'a TabState, canvas: Option<&'a AaCanvas>) -> DrawContext<'a> {
    DrawContext {
        colors: &state.colors,
        font: state.font,
        dpi: state.dpi,
        canvas,
        spinner_phase: state.spinner_phase,
    }
}

/// タブ一枚を GDI で描画する。
///
/// - `is_selected`: 選択中タブ（下辺区切り線を描画しない）
/// - `hover_alpha`: タブ本体に載っている hover の濃さ（0..=1, #682）
/// - `close_alpha`: ×ボタンに載っている hover の濃さ（0..=1, #682）
pub(crate) unsafe fn draw_tab(
    hdc: HDC,
    layout: &TabLayout,
    item: &TabItem,
    is_selected: bool,
    hover_alpha: f32,
    close_alpha: f32,
    ctx: &DrawContext,
) {
    let (colors, font, dpi) = (ctx.colors, ctx.font, ctx.dpi);
    let is_hovered = hover_alpha > 0.0;
    unsafe {
        // タブ背景。hover は帯の地から hover 色へ寄せる（#682）。選択タブは hover しても
        // 選択面のまま（#679 以来の扱い）。
        let bg_color = if is_selected {
            colors.tab_selected_bg
        } else {
            motion::lerp_color(colors.tab_normal_bg, colors.tab_hover_bg, hover_alpha)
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

        // タブの色分け（#1437）。下辺区切り線の**後**に描き、線を覆う。選択中タブにも描く
        // （選択が色を隠さないように）。ハイコントラストでは `TabColors::accent_for` が
        // 常に `None` なので描かれない。
        if let Some(color) = item.color
            && let Some(accent) = colors.accent_for(color)
        {
            let height = ((3 * dpi as i32) / 96).max(1);
            let accent_rect = RECT {
                left: layout.tab_rect.left,
                top: layout.tab_rect.bottom - height,
                right: layout.tab_rect.right,
                bottom: layout.tab_rect.bottom,
            };
            let accent_brush = CreateSolidBrush(accent);
            let _ = FillRect(hdc, &accent_rect, accent_brush);
            let _ = DeleteObject(accent_brush.into());
        }

        // 列挙中（#679）はアイコンの代わりにスピナーを描く。フォルダーのアイコンは残したまま
        // なので、完了して `loading` が下りればそのまま元の絵に戻る。
        if item.loading {
            draw_spinner(hdc, &layout.icon_rect, ctx);
        } else if let Some(icon) = item.icon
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
        let close_base = if is_selected && colors.high_contrast {
            colors.tab_selected_text_color
        } else {
            colors.tab_close_normal_color
        };
        if item.locked {
            // ロック中（#1395）は閉じられないので × の代わりに錠を描く。押しても閉じない
            // ため、hover による面（バックプレート）も警告色への寄せも出さない——通常時の
            // × と同じ色で、常に静止して見える。
            let size =
                glyph_icon::round_size(layout.close_btn_rect.right - layout.close_btn_rect.left);
            let font = glyph_icon::icon_font(size);
            let old = SelectObject(hdc, font.into());
            let _ = SetTextColor(hdc, close_base);
            let glyph = String::from_utf16_lossy(&[glyph_icon::glyph::LOCK]);
            let mut rect = layout.close_btn_rect;
            let _ = crate::presentation::text_draw::draw_text(
                hdc,
                &glyph,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(hdc, old);
        } else {
            // hover の濃さで警告色へ寄せる（#682）。ハイコントラストではフェードが止まっていて
            // `close_alpha` は 0 か 1 しか取らないので、補間しても従来の 2 色のままになる。
            let close_color =
                motion::lerp_color(close_base, colors.tab_close_hover_color, close_alpha);
            draw_close_button(hdc, &layout.close_btn_rect, close_color, dpi);
        }
    }
}

/// 新規タブ(+)ボタンを描画する（#679）。
///
/// コマンドバーの `AppBarButton`（#677）に倣い、通常時は枠も塗りも描かず帯と一体にする。
/// hover のときだけ角丸バックプレートを敷き、その上へ Fluent の `Add` グリフを載せる。
/// ハイコントラスト（#905）では塗りではなく 1px 枠で示す — タブの hover と同じ扱い。
pub(crate) unsafe fn draw_new_tab_button(
    hdc: HDC,
    rect: &RECT,
    hover_alpha: f32,
    ctx: &DrawContext,
) {
    unsafe {
        draw_bar_button(
            hdc,
            rect,
            glyph_icon::glyph::ADD,
            TAB_NEW_BUTTON_GLYPH_SIZE,
            ctx.colors.tab_text_color,
            hover_alpha,
            ctx,
        );
    }
}

/// 横スクロールのシェブロン（#1257）を描画する。
///
/// 見た目は + ボタンと同じ作り。これ以上送れない側は淡い色にして、押しても何も起きないことを
/// 示す（hover のバックプレートも出さない — 呼び出し側が濃さを 0 へ落とす）。
pub(crate) unsafe fn draw_scroll_button(
    hdc: HDC,
    rect: &RECT,
    dir: ScrollDir,
    hover_alpha: f32,
    is_enabled: bool,
    ctx: &DrawContext,
) {
    let glyph = match dir {
        ScrollDir::Left => glyph_icon::glyph::CHEVRON_LEFT,
        ScrollDir::Right => glyph_icon::glyph::CHEVRON_RIGHT,
    };
    let color = if is_enabled {
        ctx.colors.tab_text_color
    } else {
        ctx.colors.tab_disabled_text_color
    };
    unsafe {
        draw_bar_button(
            hdc,
            rect,
            glyph,
            TAB_SCROLL_GLYPH_SIZE,
            color,
            if is_enabled { hover_alpha } else { 0.0 },
            ctx,
        );
    }
}

/// 帯の付属ボタン（+ / シェブロン）の共通描画。
///
/// 通常時は枠も塗りも描かず帯と一体にし、hover のときだけ角丸バックプレートを敷いてグリフを
/// 載せる。ハイコントラスト（#905）では塗りではなく 1px 枠 — タブの hover と同じ扱い。
unsafe fn draw_bar_button(
    hdc: HDC,
    rect: &RECT,
    glyph: u16,
    glyph_size: i32,
    color: COLORREF,
    hover_alpha: f32,
    ctx: &DrawContext,
) {
    unsafe {
        let colors = ctx.colors;
        if hover_alpha > 0.0 {
            if colors.high_contrast {
                let brush = CreateSolidBrush(colors.hover_stroke);
                let _ = FrameRect(hdc, rect, brush);
                let _ = DeleteObject(brush.into());
            } else {
                // 帯の地から hover 色へ寄せる（#682）。帯は `tab_normal_bg` で塗り潰されて
                // いるので、地の色が分かっており補間で足りる（グラスではない）。
                let fill =
                    motion::lerp_color(colors.tab_normal_bg, colors.tab_hover_bg, hover_alpha);
                let radius = TAB_CORNER_RADIUS * ctx.dpi as i32 / 96;
                match ctx.canvas {
                    Some(canvas) => canvas.fill_round_rect(*rect, radius, fill),
                    None => {
                        let brush = CreateSolidBrush(fill);
                        let _ = FillRect(hdc, rect, brush);
                        let _ = DeleteObject(brush.into());
                    }
                }
            }
        }

        // HICON は作らず、アイコンフォントのまま描く（パンくずのシェブロン #676 と同じ）。
        let glyph_px = glyph_icon::round_size(glyph_size * ctx.dpi as i32 / 96);
        let old_font = SelectObject(hdc, glyph_icon::icon_font(glyph_px).into());
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, color);
        let mut glyph_rect = *rect;
        let _ = crate::presentation::text_draw::draw_text(
            hdc,
            &String::from_utf16_lossy(&[glyph]),
            &mut glyph_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        SelectObject(hdc, old_font);
    }
}

/// 読み込み中スピナー（#679）を `icon_rect` の中へ描画する。
///
/// GDI+ が使えるときはアンチエイリアス付きの円弧、使えないときは GDI の `AngleArc` で代替する
/// （角度の向きは GDI+ と揃わないことがあるが、回っていることは伝わる）。
unsafe fn draw_spinner(hdc: HDC, icon_rect: &RECT, ctx: &DrawContext) {
    let ring = spinner::ring_rect(icon_rect, ctx.dpi);
    let thickness = spinner::thickness(ctx.dpi);
    let start = spinner::arc_start_degrees(ctx.spinner_phase);
    let color = ctx.colors.tab_spinner_color;

    if let Some(canvas) = ctx.canvas {
        canvas.draw_arc(ring, color, thickness, start, spinner::SWEEP_DEGREES);
        return;
    }

    unsafe {
        let radius = ((ring.right - ring.left).min(ring.bottom - ring.top) / 2) - 1;
        if radius <= 0 {
            return;
        }
        let (cx, cy) = ((ring.left + ring.right) / 2, (ring.top + ring.bottom) / 2);
        let lb = LOGBRUSH {
            lbStyle: BS_SOLID,
            lbColor: color,
            lbHatch: 0,
        };
        let pen = ExtCreatePen(
            PS_GEOMETRIC | PS_SOLID | PS_ENDCAP_ROUND | PS_JOIN_MITER,
            thickness as u32,
            &lb,
            None,
        );
        let old_pen = SelectObject(hdc, pen.into());
        // `AngleArc` は現在位置から円弧の始点まで線を引くので、始点へ移動してから呼ぶ。
        let radians = start.to_radians();
        let _ = MoveToEx(
            hdc,
            cx + (radius as f32 * radians.cos()) as i32,
            cy - (radius as f32 * radians.sin()) as i32,
            None,
        );
        let _ = windows::Win32::Graphics::Gdi::AngleArc(
            hdc,
            cx,
            cy,
            radius as u32,
            start,
            spinner::SWEEP_DEGREES,
        );
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(pen.into());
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
