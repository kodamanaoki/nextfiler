//! 自前ポップアップメニューの描画（#853）。
//!
//! 1 枚の `WM_PAINT` で、地 → 選択バックプレート → アイコン → 文言 → 区切り線 → スクロール矢印
//! の順に [`GlassBuffer`] へ描いて転送する。
//!
//! # アルファの扱い
//!
//! Acrylic（[`window::apply_acrylic`](super::window)）が効いているときはクライアント全面が
//! 延長フレームで、**アルファ 0 の箇所に素材が透ける**。
//!
//! ここで欲しいアルファは**塗りが書く値と一致しない**ので、塗ったあとに
//! [`GlassBuffer::set_alpha_round_rect`] で狙った値を置く（色は前乗算しておく）。GDI の
//! `FillRect` はアルファを書かず、GDI+ の塗りは 255（不透明）で書くが、地に要るのは素材を
//! 透かすティントの不透明度（`TINT_ALPHA`）であり、外周 1px の枠・選択バックプレート・
//! スクロール矢印の帯に要るのは 255 だからである。文言とアイコンだけは
//! `DrawThemeTextEx(DTT_COMPOSITED)`（[`TextTheme`]）がアルファ込みで描くので触らない。
//!
//! Acrylic が効いていないとき（非対応 OS・ハイコントラスト・属性が拒否された環境）は
//! 地を不透明で塗る。DWM はアルファを見ないが、`DTT_COMPOSITED` は**前乗算済みの面**を前提に
//! 混ぜるので、テキストを描く前に地のアルファを 255 にしておく必要がある（ここを飛ばすと
//! アンチエイリアスの縁が黒ずむ）。

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, EndPaint, FillRect, HDC, IntersectClipRect, PAINTSTRUCT,
    SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, GetClientRect};

use super::window::{PopupWindowState, RenderItem, state_of};
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::glass_buffer::{GlassBuffer, TextTheme};
use crate::presentation::glyph_icon;

/// `WM_PAINT` の本体。
///
/// # Safety
///
/// ポップアップの WndProc から `WM_PAINT` に対して呼ぶこと。
pub(crate) unsafe fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        if let Some(state) = state_of(hwnd) {
            draw(hdc, state, client);
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

/// `client` 全面を描く。
unsafe fn draw(target: HDC, state: &PopupWindowState, client: RECT) {
    let width = client.right - client.left;
    let height = client.bottom - client.top;
    let Some(buffer) = (unsafe { GlassBuffer::begin(target, width, height) }) else {
        return;
    };
    let hdc = buffer.hdc();
    let m = state.metrics;
    let corner = if state.rounded { m.corner_radius } else { 0 };

    unsafe {
        draw_background(&buffer, hdc, state, client, corner);
        draw_items(&buffer, hdc, state, client);
        draw_scroll_arrows(&buffer, hdc, state, client);
        buffer.commit(target);
    }
}

/// 地と外周の枠。
unsafe fn draw_background(
    buffer: &GlassBuffer,
    hdc: HDC,
    state: &PopupWindowState,
    client: RECT,
    corner: i32,
) {
    let colors = state.colors;
    let canvas = AaCanvas::new(hdc);
    unsafe {
        if state.acrylic {
            // 地の色を**素材の上へ薄く重ねる**（真っさらに透かさない）。
            //
            // DWM の Acrylic が返す面は `solid_background_base` から大きく離れる（実測: ダークで
            // `#545454`、トークンの地は `#202020` 台）。そこへ地の色から導いた配色を載せると
            // 破綻し、とくに hover バックプレートが**周囲より暗く**なって Fluent と逆になる。
            // ここで地の色をほぼ不透明に重ねると、面はトークンの地の近くへ戻り、素材の揺らぎだけが
            // 残る（それが Acrylic の見え方）。
            // 前乗算済みの面にするので、色をあらかじめ不透明度ぶん暗くしてから塗る。
            let tinted = premultiply(colors.background, TINT_ALPHA);
            match &canvas {
                Some(c) => {
                    c.fill_round_rect(client, corner, tinted);
                    c.frame_round_rect(client, corner, colors.border, 1.0);
                }
                // GDI+ が使えない環境では角丸をあきらめて素の矩形で塗る。ここを塗らずに
                // アルファだけ立てると、地が黒（DIB の初期値）のまま素材へ重なって真っ暗になる。
                None => fill_solid(hdc, client, tinted),
            }
            // 外周 1px の輪だけ不透明にし、内側は地のティントの不透明度にする。
            buffer.set_alpha_round_rect(client, corner, 0xFF);
            buffer.set_alpha_round_rect(inset(client, 1), (corner - 1).max(0), TINT_ALPHA);
        } else {
            match &canvas {
                Some(c) => {
                    c.fill_round_rect(client, corner, colors.background);
                    c.frame_round_rect(client, corner, colors.border, 1.0);
                }
                // GDI+ が使えない環境では角丸をあきらめて素の矩形で塗る。
                None => fill_solid(hdc, client, colors.background),
            }
            // 前乗算済みの不透明面にしてからテキストを載せる（モジュールコメント参照）。
            buffer.set_alpha_round_rect(client, corner, 0xFF);
        }
    }
}

/// 項目の帯。スクロールするときは矢印に挟まれた範囲へクリップする。
unsafe fn draw_items(buffer: &GlassBuffer, hdc: HDC, state: &PopupWindowState, client: RECT) {
    let m = state.metrics;
    let l = &state.layout;
    let viewport_top = l.viewport_top(m);
    let viewport_bottom = viewport_top + l.viewport_height(m);
    let scroll = state.scroll.get();
    let selected = state.selected.get();

    unsafe {
        // AaCanvas はクリップを生成時点で取り込むため、クリップを立ててから作る。
        let _ = IntersectClipRect(
            hdc,
            client.left,
            viewport_top,
            client.right,
            viewport_bottom,
        );
        let canvas = AaCanvas::new(hdc);
        let theme = TextTheme::open();
        let old_font = SelectObject(hdc, state.font.into());

        for (index, item) in state.items.iter().enumerate() {
            let top = viewport_top - scroll + l.tops[index];
            let bottom = top + l.heights[index];
            if bottom <= viewport_top || top >= viewport_bottom {
                continue; // 帯の外
            }
            let rect = RECT {
                left: client.left + m.pad_x,
                top,
                right: client.right - m.pad_x,
                bottom,
            };
            if item.separator {
                draw_separator(hdc, state, rect);
                continue;
            }
            let is_selected = selected == Some(index);
            if is_selected {
                match &canvas {
                    Some(c) => c.fill_round_rect(rect, m.item_radius, state.colors.hover_fill),
                    None => fill_solid(hdc, rect, state.colors.hover_fill),
                }
                if state.acrylic {
                    // 選択バックプレートは素材の上の不透明な島にする。
                    buffer.set_alpha_round_rect(rect, m.item_radius, 0xFF);
                }
            }
            draw_item_content(hdc, &theme, state, item, rect, is_selected);
        }

        SelectObject(hdc, old_font);
        drop(theme);
        drop(canvas);
        // クリップを外す（このあとスクロール矢印を帯の外へ描く）。
        let _ = windows::Win32::Graphics::Gdi::SelectClipRgn(hdc, None);
    }
}

/// アイコン・文言・サブメニュー矢印。
unsafe fn draw_item_content(
    hdc: HDC,
    theme: &TextTheme,
    state: &PopupWindowState,
    item: &RenderItem,
    rect: RECT,
    selected: bool,
) {
    let m = state.metrics;
    let color = state.colors.foreground(item.enabled, selected);

    unsafe {
        // アイコン列。チェック済みならグリフより優先してチェックマークを置く
        //（標準メニューの `MF_CHECKED` と同じ位置・同じ意味）。
        let icon = if item.checked {
            Some(glyph_icon::glyph::CHECK)
        } else {
            item.glyph
        };
        if let Some(code) = icon {
            let box_rect = RECT {
                left: rect.left + m.icon_left,
                top: rect.top,
                right: rect.left + m.icon_left + m.icon_size,
                bottom: rect.bottom,
            };
            draw_glyph(hdc, theme, code, m.icon_size, box_rect, color);
        }

        // 文言。
        let arrow = if item.has_submenu { m.submenu_arrow } else { 0 };
        let text_rect = RECT {
            left: rect.left + m.text_left,
            top: rect.top,
            right: rect.right - m.text_right_pad - arrow,
            bottom: rect.bottom,
        };
        let old = SelectObject(hdc, state.font.into());
        // ショートカット表記（`\t` 以降）は右端へ揃え、文言はその手前で省略する（#2372）。
        let (name, keys) = super::layout::split_shortcut(&item.label);
        let mut name_rect = text_rect;
        if let Some(keys) = keys {
            let keys_width = super::window::text_width(hdc, keys);
            theme.draw(
                hdc,
                keys,
                text_rect,
                color,
                super::LABEL_TEXT_FLAGS | DT_RIGHT.0,
            );
            name_rect.right = (text_rect.right - keys_width - m.shortcut_gap).max(text_rect.left);
        }
        theme.draw(
            hdc,
            name,
            name_rect,
            color,
            super::LABEL_TEXT_FLAGS | DT_END_ELLIPSIS.0,
        );
        SelectObject(hdc, old);

        // サブメニュー矢印。
        if item.has_submenu {
            let box_rect = RECT {
                left: rect.right - m.text_right_pad - m.submenu_arrow,
                top: rect.top,
                right: rect.right - m.text_right_pad,
                bottom: rect.bottom,
            };
            draw_glyph(
                hdc,
                theme,
                glyph_icon::glyph::CHEVRON_RIGHT,
                m.icon_size,
                box_rect,
                color,
            );
        }
    }
}

/// 区切り線。左右はアイコン列を含めた全幅から少しだけ内側へ寄せる。
unsafe fn draw_separator(hdc: HDC, state: &PopupWindowState, rect: RECT) {
    let y = (rect.top + rect.bottom) / 2;
    let thickness = (state.dpi as i32 / 96).max(1);
    let line = RECT {
        left: rect.left + state.metrics.icon_left,
        top: y,
        right: rect.right - state.metrics.icon_left,
        bottom: y + thickness,
    };
    unsafe { fill_solid(hdc, line, state.colors.separator) }
}

/// スクロールが要るときに上下へ出す矢印帯。端に達している側は淡色で「これ以上動かない」を示す。
unsafe fn draw_scroll_arrows(
    buffer: &GlassBuffer,
    hdc: HDC,
    state: &PopupWindowState,
    client: RECT,
) {
    if !state.layout.scrollable {
        return;
    }
    let m = state.metrics;
    let scroll = state.scroll.get();
    let theme = unsafe { TextTheme::open() };

    for (code, rect, dimmed) in [
        (
            glyph_icon::glyph::CHEVRON_UP,
            RECT {
                left: client.left,
                top: client.top,
                right: client.right,
                bottom: client.top + m.scroll_arrow_height,
            },
            scroll <= 0,
        ),
        (
            glyph_icon::glyph::CHEVRON_DOWN,
            RECT {
                left: client.left,
                top: client.bottom - m.scroll_arrow_height,
                right: client.right,
                bottom: client.bottom,
            },
            scroll >= state.layout.max_scroll,
        ),
    ] {
        let color = if dimmed {
            state.colors.text_disabled
        } else {
            state.colors.text
        };
        unsafe {
            if state.acrylic {
                // 矢印の帯は素材の上に載る島。ここを透過のままにすると、下の項目が
                // 透けて矢印と重なって見える。
                buffer.set_alpha_round_rect(rect, 0, 0xFF);
                if let Some(c) = AaCanvas::new(hdc) {
                    c.fill_round_rect(rect, 0, state.colors.background);
                }
                buffer.set_alpha_round_rect(rect, 0, 0xFF);
            }
            draw_glyph(hdc, &theme, code, m.icon_size, rect, color);
        }
    }
}

/// `code` のグリフを `rect` の中央へ `color` で描く。
unsafe fn draw_glyph(
    hdc: HDC,
    theme: &TextTheme,
    code: u16,
    size_px: i32,
    rect: RECT,
    color: COLORREF,
) {
    // 独自アイコン（#2607）はフォントに無いので、アイコンとして焼いて置く（`DrawTextW` では
    // 空白になる）。`HICON` はアルファを持つので Acrylic の上でもそのまま載る（コマンドバーと同じ）。
    if glyph_icon::is_custom(code) {
        if let Some(icon) = glyph_icon::render_hicon(code, size_px, color) {
            let x = rect.left + (rect.right - rect.left - size_px) / 2;
            let y = rect.top + (rect.bottom - rect.top - size_px) / 2;
            unsafe {
                let _ = DrawIconEx(hdc, x, y, icon, size_px, size_px, 0, None, DI_NORMAL);
                let _ = DestroyIcon(icon);
            }
        }
        return;
    }
    // アイコンフォントは推奨サイズ（16/20/24/32）でしか鮮明に出ない。
    let font = glyph_icon::icon_font(glyph_icon::round_size(size_px));
    let text = String::from_utf16_lossy(&[code]);
    unsafe {
        let old = SelectObject(hdc, font.into());
        theme.draw(
            hdc,
            &text,
            rect,
            color,
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX).0,
        );
        SelectObject(hdc, old);
    }
}

/// Acrylic の上へ重ねる地の不透明度（85%）。
///
/// 高いほどトークンの地に近づき、低いほど素材が強く出る。85% で「配色は破綻しないが、
/// 背後の明暗はうっすら透ける」という Windows 11 のメニューに近い見え方になる。
const TINT_ALPHA: u8 = 0xD9;

/// `color` を不透明度 `alpha` で**前乗算**した色。
///
/// 延長フレーム上の 32bpp DIB は前乗算アルファで合成されるので、半透明に見せたい塗りは
/// 先に色のほうを暗くしておく必要がある（アルファだけ下げると色が明るいまま残って濁る）。
fn premultiply(color: COLORREF, alpha: u8) -> COLORREF {
    let scale = |shift: u32| {
        let channel = (color.0 >> shift) & 0xFF;
        (channel * alpha as u32 / 255) << shift
    };
    COLORREF(scale(0) | scale(8) | scale(16))
}

/// `rect` を全辺 `amount` だけ内側へ寄せる。
fn inset(rect: RECT, amount: i32) -> RECT {
    RECT {
        left: rect.left + amount,
        top: rect.top + amount,
        right: rect.right - amount,
        bottom: rect.bottom - amount,
    }
}

/// GDI の単色塗り（GDI+ が使えないときと、細い線のフォールバック）。
unsafe fn fill_solid(hdc: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, HGDIOBJ,
    };

    /// 独自アイコン（#2607）の名札を渡すと、アイコン列に絵が載ること。
    ///
    /// フォントで描く経路へ流すと、名札のコードポイントはフォントに無いので空白になる
    /// （メニューにアイコンが黙って出なくなる）。
    #[test]
    fn draw_glyph_paints_custom_icon() {
        const SIZE: i32 = 32;
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: SIZE,
                    biHeight: -SIZE,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let dib =
                CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).expect("DIB");
            let old = SelectObject(dc, HGDIOBJ(dib.0));
            let theme = TextTheme::open();
            let rect = RECT {
                left: 0,
                top: 0,
                right: SIZE,
                bottom: SIZE,
            };
            draw_glyph(
                dc,
                &theme,
                glyph_icon::glyph::SPLIT,
                16,
                rect,
                COLORREF(0x00FF_FFFF),
            );
            let px = std::slice::from_raw_parts(bits as *const u8, (SIZE * SIZE * 4) as usize);
            let painted = px.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).count();
            drop(theme);
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(dib.0));
            let _ = DeleteDC(dc);
            assert!(painted > 0, "独自アイコンがアイコン列に描かれていない");
        }
    }
}
