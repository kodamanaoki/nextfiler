//! ホームビュー（#681）の描画。
//!
//! オフスクリーン DC へ描いてから `BitBlt` する（ダブルバッファリング）。カードの角丸は
//! GDI の `RoundRect` だと 4px で階段が目立つため [`AaCanvas`] のアンチエイリアス描画を使う
//! （#675 と同じ理由）。GDI+ を取れない環境では角丸を諦めて矩形で塗る（見た目が落ちるだけで
//! 機能は落とさない）。
//!
//! **可視範囲だけ描く。** カードは数百枚にはならないが、スクロールのたびに全カードへ
//! `DrawTextW` と `ImageList_Draw` を走らせる理由も無い。
//!
//! ハイコントラスト（#905）では面の濃淡を使わない。カードは地と同色＋枠線で示し、hover と
//! フォーカスは枠の色だけで区別する。

use super::layout::{CardParts, card_parts};
use super::state::HomeViewState;
use crate::application::home_model::{HomeCard, HomeCardKind};
use crate::presentation::gdiplus::AaCanvas;
use crate::presentation::itemviews::layouter::Rect;
use crate::presentation::motion;
use crate::presentation::theme::HomeColors;
use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush,
    DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, HDC, HFONT, PAINTSTRUCT, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::{ILD_TRANSPARENT, ImageList_Draw};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// 空きがこの割合を下回ったら容量バーを警告色にする（Explorer と同じ「残りわずか」の閾値）。
const LOW_SPACE_RATIO: f64 = 0.10;

/// `WM_PAINT` ハンドラー。
pub(crate) unsafe fn paint(window: HWND, state: &HomeViewState) -> LRESULT {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(window, &mut client);
        let (width, height) = (client.right, client.bottom);

        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(window, &mut ps);

        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, width.max(1), height.max(1));
        let old_bmp = SelectObject(mem_dc, bmp.into());

        paint_into(mem_dc, &client, state);

        // 非アクティブペインの減光（#1429）。一覧と同じく、描き終えたバックバッファへ地色の
        // ベールを 1 枚乗せる。一覧はヘッダー帯を残すが、ホームには列ヘッダーが無いので
        // クライアント全面が対象になる。`alpha == 0`（アクティブ側・設定オフ・ハイコントラスト）
        // なら `fill_translucent` が即座に返る。範囲を更新矩形で絞るのも一覧と同じ理由
        // （hover のフェードは 1 枚のカードだけを再描画する）。
        crate::presentation::paint::fill_translucent(
            mem_dc,
            RECT {
                left: ps.rcPaint.left.max(0),
                top: ps.rcPaint.top.max(0),
                right: ps.rcPaint.right.min(width),
                bottom: ps.rcPaint.bottom.min(height),
            },
            state.colors.get().page_bg,
            state.inactive_dim.get(),
        );

        let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(window, &ps);
        LRESULT(0)
    }
}

/// バッファ DC へページ全体を描く。
unsafe fn paint_into(hdc: HDC, client: &RECT, state: &HomeViewState) {
    unsafe {
        let colors = state.colors.get();
        let bg = CreateSolidBrush(colors.page_bg);
        let _ = FillRect(hdc, client, bg);
        let _ = DeleteObject(bg.into());
        SetBkMode(hdc, TRANSPARENT);

        let content = state.content.borrow();
        let layout = state.layout.borrow();
        let scroll = state.scroll_offset.get();
        let dpi = state.dpi.get();
        let scale = move |v: i32| v * dpi as i32 / 96;

        // カードが 1 枚も無いときは中央に一言だけ出す（#897 のリストプレースホルダーと同じ
        // 考え方で、無反応に見せない）。**収集中と「本当に空」を区別する**——収集は NAS を
        // 含む構成で 5 秒前後かかり、その間「表示できる項目がありません」と言い切ると直後に
        // カードが現れて嘘になる。
        if content.model.sections.is_empty() {
            let message = if content.loaded {
                crate::fl!("home-empty")
            } else {
                crate::fl!("placeholder-loading")
            };
            draw_text(
                hdc,
                state.header_font.get(),
                &message,
                *client,
                colors.subtext_color,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            return;
        }

        let canvas = AaCanvas::new(hdc);
        let radius = if colors.high_contrast {
            0
        } else {
            state.metrics.get().card_radius
        };

        for header in &layout.headers {
            let rect = shift(header.rect, scroll);
            if !intersects(&rect, client) {
                continue;
            }
            let Some(section) = content.model.sections.get(header.section_index) else {
                continue;
            };
            draw_text(
                hdc,
                state.header_font.get(),
                &section.id.title(),
                to_rect(rect),
                colors.text_color,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
        }

        for placed in &layout.cards {
            let rect = shift(placed.rect, scroll);
            if !intersects(&rect, client) {
                continue;
            }
            let Some(card) = content
                .model
                .sections
                .get(placed.section_index)
                .and_then(|s| s.cards.get(placed.index_in_section))
            else {
                continue;
            };
            let icon = content.icons.get(placed.card_index).copied().unwrap_or(-1);
            draw_card(
                hdc,
                canvas.as_ref(),
                state,
                &colors,
                card,
                icon,
                rect,
                radius,
                state.hover_alpha(placed.card_index),
                state.focused.get() && state.focused_card.get() == Some(placed.card_index),
                &scale,
            );
        }
    }
}

/// カード 1 枚。
#[allow(clippy::too_many_arguments)]
unsafe fn draw_card(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    state: &HomeViewState,
    colors: &HomeColors,
    card: &HomeCard,
    icon: i32,
    rect: Rect,
    radius: i32,
    hover_alpha: f32,
    focused: bool,
    scale: &impl Fn(i32) -> i32,
) {
    unsafe {
        let hc = colors.high_contrast;
        // カードの面は不透明なので、地の色との補間で hover を表せる（#682）。
        let fill = if hc {
            colors.card_bg
        } else {
            motion::lerp_color(colors.card_bg, colors.card_hover_bg, hover_alpha)
        };
        let border = if hc && hover_alpha > 0.0 {
            colors.hover_stroke
        } else {
            colors.card_border
        };
        let win_rect = to_rect(rect);
        match canvas {
            Some(c) => {
                c.fill_round_rect(win_rect, radius, fill);
                c.frame_round_rect(win_rect, radius, border, 1.0);
                if focused {
                    c.frame_round_rect(win_rect, radius, colors.focus_stroke, 2.0);
                }
            }
            None => {
                // GDI+ が使えない環境。角丸は諦めるが、面と枠は必ず出す。
                let brush = CreateSolidBrush(fill);
                let _ = FillRect(hdc, &win_rect, brush);
                let _ = DeleteObject(brush.into());
                frame_rect(
                    hdc,
                    win_rect,
                    if focused { colors.focus_stroke } else { border },
                );
            }
        }

        let has_bar = matches!(card.kind, HomeCardKind::Drive { .. });
        let parts = card_parts(rect, has_bar, scale);
        draw_icon(hdc, icon, parts.icon);
        draw_text(
            hdc,
            state.header_font.get(),
            &card.title,
            to_rect(parts.title),
            colors.text_color,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
        );

        match &card.kind {
            HomeCardKind::Drive { capacity } => {
                // 取得できていないドライブはバーも数値も出さない。0 として描くと
                // 「空きゼロ」に見える（メディア無し・切断済みマップドライブ）。
                if let &Some((free, total)) = capacity
                    && total > 0
                {
                    draw_capacity_bar(hdc, canvas, colors, parts, free, total);
                    draw_text(
                        hdc,
                        state.sub_font.get(),
                        &crate::presentation::utils::format_disk_free_total(free, total),
                        to_rect(parts.subtitle),
                        colors.subtext_color,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                    );
                }
            }
            HomeCardKind::File { location } => {
                draw_text(
                    hdc,
                    state.sub_font.get(),
                    location,
                    to_rect(parts.subtitle),
                    colors.subtext_color,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
            }
            HomeCardKind::Folder => {}
        }
    }
}

/// 容量バー。溝を敷いてから使用領域を重ねる。空きが 10% を切ったら警告色。
unsafe fn draw_capacity_bar(
    hdc: HDC,
    canvas: Option<&AaCanvas>,
    colors: &HomeColors,
    parts: CardParts,
    free: u64,
    total: u64,
) {
    unsafe {
        let bar = parts.bar;
        if bar.height <= 0 || bar.width <= 0 {
            return;
        }
        let used = total.saturating_sub(free);
        // 幅は「使用率 × バー幅」。使用量が 0 でないのに 0px にならないよう、
        // 1px 以上あるときは切り上げずとも見えるだけの幅は残す。
        let used_width = ((used as f64 / total as f64) * bar.width as f64).round() as i32;
        let used_width = used_width.clamp(if used > 0 { 1 } else { 0 }, bar.width);
        let low = (free as f64 / total as f64) < LOW_SPACE_RATIO;
        let fill = if low {
            colors.bar_fill_low
        } else {
            colors.bar_fill
        };
        // 溝とバーの角丸はバー高の半分（丸い端）。ハイコントラストでは角丸を落とす。
        let radius = if colors.high_contrast {
            0
        } else {
            (bar.height / 2).max(1)
        };
        let used_rect = Rect {
            width: used_width,
            ..bar
        };
        match canvas {
            Some(c) => {
                c.fill_round_rect(to_rect(bar), radius, colors.bar_track);
                if used_width > 0 {
                    c.fill_round_rect(to_rect(used_rect), radius, fill);
                }
                if colors.high_contrast {
                    // 面の濃淡が使えないので、溝の輪郭を線で示す。
                    c.frame_round_rect(to_rect(bar), radius, colors.card_border, 1.0);
                }
            }
            None => {
                let track = CreateSolidBrush(colors.bar_track);
                let _ = FillRect(hdc, &to_rect(bar), track);
                let _ = DeleteObject(track.into());
                if used_width > 0 {
                    let used_brush = CreateSolidBrush(fill);
                    let _ = FillRect(hdc, &to_rect(used_rect), used_brush);
                    let _ = DeleteObject(used_brush.into());
                }
            }
        }
    }
}

/// システムイメージリストの大アイコンを描く。索引が負（未解決）なら何も描かない。
unsafe fn draw_icon(hdc: HDC, icon_index: i32, rect: Rect) {
    if icon_index < 0 {
        return;
    }
    unsafe {
        let list = crate::presentation::icon_helper::get_system_image_list(false);
        if list.is_invalid() {
            return;
        }
        let _ = ImageList_Draw(list, icon_index, hdc, rect.x, rect.y, ILD_TRANSPARENT);
    }
}

/// 1 行テキスト。フォントが未設定（`HFONT` が無効）のときは既定フォントで描く。
///
/// ここを通る文字列には**ファイル名・フォルダー名が混ざる**（最近のファイルのカード見出しと
/// その所在、ドライブのラベル）ので、双方向制御文字を `<U+202E>` の綴りへ開いてから描く
/// （#1987）。ホーム画面のカードは 1 クリックでシェルの実行経路へ直行する面なのに一覧の
/// 警告色（#1372）が乗らないため、開かないとここだけ対策が無い状態になる。
///
/// **呼び出し側ではなくこの関数で開く**のは、ここがホーム画面で文字を出す唯一の口だから。
/// カードの種類が増えても素の名前が漏れる枝は作れない。ローカライズ済みの見出し
/// （`home-empty` 等）も通るが、そちらは制御文字を含まないので借用のまま素通りする。
///
/// `HomeCard::title` そのものは書き換えない——`ActivatedCard::name` としてファイルの実行経路の
/// 拡張子判定に使われるため（`ItemRoles::name` と同じ罠）。
unsafe fn draw_text(
    hdc: HDC,
    font: HFONT,
    text: &str,
    rect: RECT,
    color: COLORREF,
    format: DRAW_TEXT_FORMAT,
) {
    if text.is_empty() || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    unsafe {
        let old_font = (!font.is_invalid()).then(|| SelectObject(hdc, font.into()));
        SetTextColor(hdc, color);
        let mut wide: Vec<u16> = crate::domain::suspicious_name::display_safe(text)
            .encode_utf16()
            .collect();
        let mut r = rect;
        let _ = DrawTextW(hdc, &mut wide, &mut r, format);
        if let Some(old) = old_font {
            SelectObject(hdc, old);
        }
    }
}

/// GDI+ が使えないときの 1px 枠。
unsafe fn frame_rect(hdc: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        let _ = windows::Win32::Graphics::Gdi::FrameRect(hdc, &rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// コンテンツ座標 → ビューポート座標。
fn shift(rect: Rect, scroll: i32) -> Rect {
    Rect {
        y: rect.y - scroll,
        ..rect
    }
}

fn to_rect(rect: Rect) -> RECT {
    RECT {
        left: rect.x,
        top: rect.y,
        right: rect.x + rect.width,
        bottom: rect.y + rect.height,
    }
}

/// ビューポート（クライアント矩形）と縦方向で交差するか。横は常にクライアント内なので見ない。
fn intersects(rect: &Rect, client: &RECT) -> bool {
    rect.y < client.bottom && rect.y + rect.height > client.top
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 可視判定は上下にはみ出したカードを落とす。1px でも掛かっていれば描く
    /// （落とすとスクロール中に上下端のカードが消える）。
    #[test]
    fn visibility_includes_partially_visible_cards() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let card = |y: i32| Rect {
            x: 0,
            y,
            width: 100,
            height: 50,
        };
        assert!(intersects(&card(0), &client));
        assert!(intersects(&card(-49), &client), "上端に 1px 掛かっている");
        assert!(!intersects(&card(-50), &client), "完全に上へ外れている");
        assert!(intersects(&card(599), &client), "下端に 1px 掛かっている");
        assert!(!intersects(&card(600), &client), "完全に下へ外れている");
    }

    /// スクロールは y だけを動かす（x を動かすとカードが横へずれる）。
    #[test]
    fn scrolling_only_moves_vertically() {
        let r = Rect {
            x: 20,
            y: 100,
            width: 200,
            height: 80,
        };
        let shifted = shift(r, 30);
        assert_eq!(shifted.y, 70);
        assert_eq!((shifted.x, shifted.width, shifted.height), (20, 200, 80));
    }
}
