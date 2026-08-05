//! タブ配置の計算（幅圧縮は #1255、横スクロールは #1257）。
//!
//! `TabControl` のメソッドではなく自由関数として置く。`wnd_proc` が `GWLP_USERDATA` から
//! 引けるのは [`TabState`] だけで、帯の幅が変わる `WM_SIZE` からも配置を作り直す必要が
//! あるため（幅は圧縮量に効く）。
//!
//! 幅の決め方（[`shrink_cap`] / [`place`]）は Win32 に触れない純関数に分けてある。
//!
//! 横スクロールの送り量（[`scroll_x`](TabState::scroll_x)）は [`place`] の原点へ織り込むので、
//! **[`layouts`](TabState::layouts) は常にクライアント座標**になる。矩形を読む側（ヒットテスト・
//! ドラッグ・支援技術・+ ボタン）が送り量を意識しないで済むのはこのため（[`scroll`] 参照）。

use super::state::{TabLayout, TabState};
use super::{new_tab_button, scroll};
use crate::presentation::constants::layout::{
    TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_GAP, TAB_CONTROL_HEIGHT, TAB_ICON_GAP, TAB_ICON_SIZE,
    TAB_LEFT_PADDING, TAB_MIN_WIDTH, TAB_RIGHT_PADDING,
};
use windows::Win32::Foundation::{HWND, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{GetDC, GetTextExtentPoint32W, HFONT, ReleaseDC, SelectObject};

/// 96dpi 基準の論理ピクセルを実ピクセルへ。タブバー全体でこの 1 本を使う。
pub(crate) fn scale(px: i32, dpi: u32) -> i32 {
    px * dpi as i32 / 96
}

/// キャプション以外がタブ 1 枚で占める幅（左右の余白・アイコン・×とその間隔）。
///
/// [`TAB_MIN_WIDTH`] はこれを上回っている必要がある。下回ると圧縮したタブで
/// テキスト矩形が反転し、アイコンと×も重なる。
fn chrome_width(dpi: u32) -> i32 {
    scale(TAB_LEFT_PADDING, dpi)
        + scale(TAB_ICON_SIZE, dpi)
        + scale(TAB_ICON_GAP, dpi)
        + scale(TAB_CLOSE_GAP, dpi)
        + scale(TAB_CLOSE_BUTTON_SIZE, dpi)
        + scale(TAB_RIGHT_PADDING, dpi)
}

/// 全タブの矩形を作り直す。**枚数・キャプション・DPI・帯の幅が変わったら必ず呼ぶ。**
///
/// 送り量（#1257）は上限へ丸め直すだけで、選択タブを追いかけはしない。ここで追いかけると、
/// 背景の列挙がキャプションを書き換えるたびに手動でスクロールした位置が巻き戻る。追随は
/// 選択が変わる経路（`set_current_sel` / `select_tab`）が
/// [`scroll_into_view`](super::TabControl::scroll_into_view) で行う。
pub(crate) fn recompute(state: &mut TabState, hwnd: HWND) {
    let (dpi, font) = (state.dpi, state.font);
    let min_w = scale(TAB_MIN_WIDTH, dpi);
    let chrome = chrome_width(dpi);

    let natural: Vec<i32> = state
        .items
        .iter()
        .map(|item| (chrome + measure_text_width(hwnd, font, dpi, &item.caption)).max(min_w))
        .collect();

    // タブに使えるのは、+ ボタン（#679）の場所を除いた残り。ここへ収めておけば
    // ボタンの右端クランプは発生せず、末尾タブへ重ならない。
    let available = (state.client_width - new_tab_button::reserved_width(dpi)).max(0);
    let cap = shrink_cap(&natural, available, min_w);
    let strip_width = capped_total(&natural, cap).min(i32::MAX as i64) as i32;

    // 最小幅まで詰めても収まらない ＝ 横スクロール（#1257）へ切り替える。シェブロン 2 つの
    // ぶんだけ窓が狭まるが、`cap` はここでも下限に張り付いたままなので測り直しは要らない。
    state.geometry = if strip_width > available {
        let (viewport_left, viewport_right) = scroll::viewport(state.client_width, dpi);
        scroll::StripGeometry {
            viewport_left,
            viewport_right,
            overflow: true,
            max_scroll: (strip_width - (viewport_right - viewport_left)).max(0),
        }
    } else {
        scroll::StripGeometry {
            viewport_left: 0,
            viewport_right: available,
            overflow: false,
            max_scroll: 0,
        }
    };
    // 枚数が減った・帯が広がったぶんは送り量から落とす（溢れが解消したら 0 に戻る）。
    state.scroll_x = state.scroll_x.clamp(0, state.geometry.max_scroll);
    state.layouts = place(
        &natural,
        cap,
        dpi,
        state.geometry.viewport_left - state.scroll_x,
    );
}

/// 自然幅の列 `natural` を `available` に収めるためのタブ幅の上限（#1255）。
///
/// `Σ min(natural_i, cap) <= available` を満たす最大の `cap` を返す。**短いタブは自然幅の
/// まま、長いタブだけが `cap` まで詰まる**。一律の比例縮小にすると、収まっている短いタブまで
/// 無駄に縮んでキャプションが消える。
///
/// 下限は `min_w`（それ以上詰めるとアイコンと×が潰れる）。全部を `min_w` にしても収まらない
/// 枚数では `min_w` を返し、タブ列は窓を超える — そこから先へは横スクロール（#1257）で届く。
fn shrink_cap(natural: &[i32], available: i32, min_w: i32) -> i32 {
    let widest = natural.iter().copied().max().unwrap_or(min_w);
    if capped_total(natural, widest) <= available as i64 {
        return widest; // 圧縮不要
    }
    // `capped_total` は `cap` について単調非減少なので二分探索できる。`min_w` は収まらなくても
    // 下限として必ず採る（`lo` は常に答えの候補）。
    let (mut lo, mut hi) = (min_w, widest);
    while lo < hi {
        // 上側へ丸める（`lo` を答えの候補に保つため、`mid` は必ず `lo` より大きくする）。
        let mid = lo + (hi - lo + 1) / 2;
        if capped_total(natural, mid) <= available as i64 {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// タブ幅を `cap` で頭打ちにしたときのタブ列の総幅。
fn capped_total(natural: &[i32], cap: i32) -> i64 {
    natural.iter().map(|&w| w.min(cap) as i64).sum()
}

/// 幅の決まったタブを `origin_x` から左詰めで並べ、各部の矩形を作る。
///
/// ```text
/// [left_pad][icon(16px)][icon_gap][  text  ][close_gap][×(16px)][right_pad]
/// ```
///
/// `origin_x` は「窓の左端 − 送り量」（#1257）。ここで一度だけ効かせることで、以降どの経路も
/// 素のクライアント座標として矩形を扱える。
fn place(natural: &[i32], cap: i32, dpi: u32, origin_x: i32) -> Vec<TabLayout> {
    let tab_h = scale(TAB_CONTROL_HEIGHT, dpi);
    let left_pad = scale(TAB_LEFT_PADDING, dpi);
    let right_pad = scale(TAB_RIGHT_PADDING, dpi);
    let icon_size = scale(TAB_ICON_SIZE, dpi);
    let icon_gap = scale(TAB_ICON_GAP, dpi);
    let close_gap = scale(TAB_CLOSE_GAP, dpi);
    let close_size = scale(TAB_CLOSE_BUTTON_SIZE, dpi);

    let mut cursor_x = origin_x;
    let mut layouts = Vec::with_capacity(natural.len());

    for &want in natural {
        let tab_w = want.min(cap);
        let tab_rect = RECT {
            left: cursor_x,
            top: 0,
            right: cursor_x + tab_w,
            bottom: tab_h,
        };

        // アイコン矩形（縦中央揃え）
        let icon_top = (tab_h - icon_size) / 2;
        let icon_rect = RECT {
            left: tab_rect.left + left_pad,
            top: icon_top,
            right: tab_rect.left + left_pad + icon_size,
            bottom: icon_top + icon_size,
        };

        // ×ボタン矩形（縦中央揃え）
        let btn_top = (tab_h - close_size) / 2;
        let close_btn_rect = RECT {
            left: tab_rect.right - right_pad - close_size,
            top: btn_top,
            right: tab_rect.right - right_pad,
            bottom: btn_top + close_size,
        };

        // テキスト矩形（アイコン右端 + icon_gap 〜 ×ボタン左端 - close_gap）。
        // 圧縮しても潰れないのは `TAB_MIN_WIDTH` が `chrome_width` を上回っているため。
        let text_rect = RECT {
            left: icon_rect.right + icon_gap,
            top: 0,
            right: close_btn_rect.left - close_gap,
            bottom: tab_h,
        };

        layouts.push(TabLayout {
            tab_rect,
            icon_rect,
            text_rect,
            close_btn_rect,
        });
        cursor_x += tab_w;
    }
    layouts
}

/// キャプション文字列のピクセル幅を計測する。
/// フォントが未設定の場合は文字数 × 8px (96dpi 基準) を DPI スケールした近似値を返す。
fn measure_text_width(hwnd: HWND, font: HFONT, dpi: u32, text: &str) -> i32 {
    let fallback = scale(text.chars().count() as i32 * 8, dpi);
    if font.is_invalid() || text.is_empty() {
        return fallback;
    }
    unsafe {
        let dc = GetDC(Some(hwnd));
        if dc.is_invalid() {
            return fallback;
        }
        let old_obj = SelectObject(dc, font.into());
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
        SelectObject(dc, old_obj);
        let _ = ReleaseDC(Some(hwnd), dc);
        size.cx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 帯に余裕があれば誰も縮まない。
    #[test]
    fn tabs_keep_their_natural_width_when_the_bar_has_room() {
        let natural = [100, 200, 60];
        assert_eq!(shrink_cap(&natural, 1_000, 60), 200);
        let widths = widths_of(&place(&natural, shrink_cap(&natural, 1_000, 60), 96, 0));
        assert_eq!(widths, natural);
    }

    /// 溢れたら帯に収まるところまで詰める。
    #[test]
    fn tabs_shrink_until_the_strip_fits() {
        let natural = [200, 200, 200];
        let available = 300;
        let cap = shrink_cap(&natural, available, 60);
        assert_eq!(cap, 100);
        assert_eq!(capped_total(&natural, cap), available as i64);
    }

    /// 詰まるのは上限を超えたタブだけ。収まっている短いタブは自然幅のまま
    /// （一律の比例縮小だと短いタブのキャプションまで消える）。
    #[test]
    fn only_the_wide_tabs_give_up_width() {
        // 短い 70 が 2 枚と、広い 300 が 2 枚。available=540 → 70*2 + cap*2 = 540 → cap=200。
        let natural = [70, 300, 70, 300];
        let cap = shrink_cap(&natural, 540, 60);
        assert_eq!(cap, 200);
        assert_eq!(
            widths_of(&place(&natural, cap, 96, 0)),
            vec![70, 200, 70, 200]
        );
    }

    /// 上限は「収まる最大」。1px 広げると溢れる境界で止まる。
    #[test]
    fn the_cap_is_the_widest_one_that_still_fits() {
        let natural = [200, 200, 200];
        for available in [299, 300, 301] {
            let cap = shrink_cap(&natural, available, 60);
            assert!(
                capped_total(&natural, cap) <= available as i64,
                "available={available} で溢れた"
            );
            assert!(
                capped_total(&natural, cap + 1) > available as i64,
                "available={available} でまだ広げられる"
            );
        }
    }

    /// 最小幅より下へは詰めない（アイコンと×が潰れる）。収まらない枚数ではタブ列が窓を
    /// 超えたままになり、その先へは横スクロール（#1257）で届く。
    #[test]
    fn the_cap_never_goes_below_the_minimum_width() {
        let natural = [100; 10];
        let cap = shrink_cap(&natural, 200, 60);
        assert_eq!(cap, 60);
        let layouts = place(&natural, cap, 96, 0);
        assert_eq!(
            layouts.last().unwrap().tab_rect.right,
            600,
            "窓を超えたまま"
        );
    }

    /// 送り量は原点へ織り込まれ、タブの各部が揃って動く（#1257）。
    ///
    /// ここで一度だけ効かせるので、矩形を読む側は素のクライアント座標として扱える。
    #[test]
    fn the_scroll_offset_is_baked_into_every_rect() {
        let natural = [100, 100, 100];
        let base = place(&natural, 100, 96, 0);
        let scrolled = place(&natural, 100, 96, -150);

        for (b, s) in base.iter().zip(scrolled.iter()) {
            assert_eq!(s.tab_rect.left, b.tab_rect.left - 150);
            assert_eq!(s.tab_rect.right, b.tab_rect.right - 150);
            assert_eq!(s.icon_rect.left, b.icon_rect.left - 150);
            assert_eq!(s.text_rect.right, b.text_rect.right - 150);
            assert_eq!(s.close_btn_rect.left, b.close_btn_rect.left - 150);
            // 縦は動かさない。
            assert_eq!(s.tab_rect.top, b.tab_rect.top);
            assert_eq!(s.icon_rect.bottom, b.icon_rect.bottom);
        }
        // 先頭タブは窓の左外へ出る（＝ 送った先が見える）。
        assert!(scrolled[0].tab_rect.right < 0);
    }

    /// 帯の幅が 0（初回 `WM_SIZE` の前）でも最小幅で並ぶ。
    #[test]
    fn a_zero_width_bar_still_lays_tabs_out_at_the_minimum() {
        let natural = [100, 100];
        assert_eq!(shrink_cap(&natural, 0, 60), 60);
        assert_eq!(widths_of(&place(&natural, 60, 96, 0)), vec![60, 60]);
    }

    /// タブが 1 枚も無いときは何も並べない（`max()` が `None` になる経路）。
    #[test]
    fn an_empty_strip_is_laid_out_without_panicking() {
        assert_eq!(shrink_cap(&[], 0, 60), 60);
        assert!(place(&[], 60, 96, 0).is_empty());
    }

    /// 圧縮後もタブは隙間なく左詰めで並ぶ。
    #[test]
    fn shrunken_tabs_stay_adjacent() {
        let natural = [200, 300, 90];
        let layouts = place(&natural, shrink_cap(&natural, 400, 60), 96, 0);
        assert_eq!(layouts[0].tab_rect.left, 0);
        for pair in layouts.windows(2) {
            assert_eq!(pair[1].tab_rect.left, pair[0].tab_rect.right);
        }
    }

    /// 最小幅まで詰めてもアイコン・×・テキストが潰れない（受け入れ条件, #1255）。
    ///
    /// `TAB_MIN_WIDTH` が `chrome_width` を上回っていることの検証でもある。DPI ごとに
    /// 端数の落ち方が違うため、実際に使う倍率で確かめる。
    #[test]
    fn the_minimum_width_keeps_room_for_the_icon_and_the_close_button() {
        for dpi in [96, 120, 144, 168, 192, 240, 288] {
            let min_w = scale(TAB_MIN_WIDTH, dpi);
            let l = &place(&[min_w], min_w, dpi, 0)[0];
            assert_eq!(
                l.icon_rect.right - l.icon_rect.left,
                scale(TAB_ICON_SIZE, dpi),
                "dpi={dpi}: アイコンが痩せた"
            );
            assert_eq!(
                l.close_btn_rect.right - l.close_btn_rect.left,
                scale(TAB_CLOSE_BUTTON_SIZE, dpi),
                "dpi={dpi}: ×が痩せた"
            );
            assert!(
                l.text_rect.left < l.text_rect.right,
                "dpi={dpi}: テキスト矩形が反転した"
            );
            assert!(
                l.icon_rect.right <= l.text_rect.left && l.text_rect.right <= l.close_btn_rect.left,
                "dpi={dpi}: アイコン・テキスト・×が重なった"
            );
        }
    }

    /// 圧縮が効いていれば + ボタン（#679）は末尾タブの直後に出る ＝ 右端クランプは起きない。
    #[test]
    fn a_shrunken_strip_leaves_room_for_the_new_tab_button() {
        let client_width = 400;
        let natural = [300, 300, 300];
        let dpi = 96;
        let available = client_width - new_tab_button::reserved_width(dpi);
        let layouts = place(
            &natural,
            shrink_cap(&natural, available, scale(TAB_MIN_WIDTH, dpi)),
            dpi,
            0,
        );

        let tabs_right = layouts.last().unwrap().tab_rect.right;
        assert!(tabs_right <= available, "タブ列が使える幅を超えた");
        let plus = new_tab_button::button_rect(tabs_right, client_width, dpi);
        assert!(plus.left >= tabs_right, "+ が末尾タブへ重なった");
        assert!(plus.right <= client_width, "+ が帯の外へ出た");
    }

    /// 幅の決め方は DPI に相似（同じ倍率の入力なら出力も同じ倍率）。
    #[test]
    fn the_layout_scales_with_dpi() {
        let base = place(&[100, 300], shrink_cap(&[100, 300], 320, 60), 96, 0);
        let doubled = place(&[200, 600], shrink_cap(&[200, 600], 640, 120), 192, 0);
        for (b, d) in base.iter().zip(doubled.iter()) {
            assert_eq!(d.tab_rect.right, b.tab_rect.right * 2);
            assert_eq!(d.icon_rect.left, b.icon_rect.left * 2);
            assert_eq!(d.close_btn_rect.right, b.close_btn_rect.right * 2);
        }
    }

    fn widths_of(layouts: &[TabLayout]) -> Vec<i32> {
        layouts
            .iter()
            .map(|l| l.tab_rect.right - l.tab_rect.left)
            .collect()
    }
}
