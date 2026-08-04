//! 新規タブ(+)ボタン（#679）の配置。
//!
//! Win32 の描画・入力から切り離した純関数だけを置く。ボタンはタブ列の右端（末尾タブの直後）に
//! 置くが、**タブ列が帯を超えたときは帯の右端へ留める**。タブバーは横スクロールも幅圧縮も
//! 持たず、帯を超えたタブは配置だけあって見えない（#1222）ため、末尾タブに素直に続けると
//! ボタンごと画面外へ出て押せなくなる。

use super::state::TabLayout;
use crate::presentation::constants::layout::{
    TAB_CONTROL_HEIGHT, TAB_NEW_BUTTON_GAP, TAB_NEW_BUTTON_MARGIN, TAB_NEW_BUTTON_SIZE,
};
use windows::Win32::Foundation::RECT;

fn scale(px: i32, dpi: u32) -> i32 {
    px * dpi as i32 / 96
}

/// 現在のタブ配置に対する + ボタンの矩形。描画・ヒットテストの共通の導出元。
pub(crate) fn rect_for(layouts: &[TabLayout], client_width: i32, dpi: u32) -> RECT {
    let tabs_right = layouts.last().map_or(0, |l| l.tab_rect.right);
    button_rect(tabs_right, client_width, dpi)
}

/// 「+」ボタンの矩形。`tabs_right` は末尾タブの右端（タブが 0 枚なら 0）、`client_width` は帯の幅。
///
/// クランプが効いた場合、ボタンは末尾タブへ重なる。描画・ヒットテストとも**タブより +
/// ボタンを優先**することで、重なっても押せる位置に保たれる。
pub(crate) fn button_rect(tabs_right: i32, client_width: i32, dpi: u32) -> RECT {
    let size = scale(TAB_NEW_BUTTON_SIZE, dpi);
    let bar_height = scale(TAB_CONTROL_HEIGHT, dpi);

    let desired_left = tabs_right + scale(TAB_NEW_BUTTON_GAP, dpi);
    // 帯からはみ出す位置には置かない。負にならないよう最後に 0 で止める（帯が
    // ボタン 1 個ぶんの幅も無い間は左端に寄せる）。
    let rightmost_left = client_width - scale(TAB_NEW_BUTTON_MARGIN, dpi) - size;
    let left = desired_left.min(rightmost_left).max(0);

    let top = (bar_height - size) / 2;
    RECT {
        left,
        top,
        right: left + size,
        bottom: top + size,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 帯に余裕があれば末尾タブの直後。
    #[test]
    fn the_button_follows_the_last_tab() {
        let r = button_rect(300, 800, 96);
        assert_eq!(r.left, 300 + TAB_NEW_BUTTON_GAP);
        assert_eq!(r.right - r.left, TAB_NEW_BUTTON_SIZE);
    }

    /// タブ列が帯を超えたら帯の右端へ留まる（超えたぶんは見えないので、素直に続けると
    /// ボタンごと画面外に出て押せなくなる）。
    #[test]
    fn the_button_stays_reachable_when_the_tabs_overflow() {
        let client = 400;
        let r = button_rect(2_000, client, 96);
        assert_eq!(r.right, client - TAB_NEW_BUTTON_MARGIN);
        assert!(r.left < client, "帯の内側に居る");
    }

    /// 帯がボタン 1 個ぶんも無いときでも矩形は負の位置へ行かない。
    #[test]
    fn a_bar_narrower_than_the_button_pins_it_to_the_left() {
        let r = button_rect(0, 4, 96);
        assert_eq!(r.left, 0);
        assert_eq!(r.right - r.left, TAB_NEW_BUTTON_SIZE);
    }

    /// タブが 1 枚も無い（幅 0）なら帯の左端側に出る。
    #[test]
    fn an_empty_bar_puts_the_button_at_the_left() {
        let r = button_rect(0, 800, 96);
        assert_eq!(r.left, TAB_NEW_BUTTON_GAP);
    }

    #[test]
    fn every_dimension_scales_with_dpi() {
        let base = button_rect(300, 800, 96);
        let doubled = button_rect(600, 1600, 192);
        assert_eq!(doubled.left, base.left * 2);
        assert_eq!(doubled.top, base.top * 2);
        assert_eq!(doubled.right - doubled.left, (base.right - base.left) * 2);
    }

    /// 縦は帯の中央。
    #[test]
    fn the_button_is_vertically_centered() {
        let r = button_rect(0, 800, 96);
        assert_eq!(r.top, (TAB_CONTROL_HEIGHT - TAB_NEW_BUTTON_SIZE) / 2);
        assert_eq!(
            TAB_CONTROL_HEIGHT - r.bottom,
            r.top,
            "上下の余りが等しい（偶数差のため割り切れる）"
        );
    }
}
