//! 新規タブ(+)ボタン（#679）の配置。
//!
//! Win32 の描画・入力から切り離した純関数だけを置く。ボタンはタブ列の右端（末尾タブの直後）に
//! 置くが、**タブ列が窓を超えたときは帯の右端へ留める**。横スクロール（#1257）へ切り替わる
//! 枚数では、タブ列は窓の外まで続いていて末尾タブの位置は送り量で動くため、素直に続けると
//! ボタンが画面外へ出たり右シェブロンへ重なったりする。

use super::layout::scale;
use super::scroll::StripGeometry;
use super::state::TabLayout;
use crate::presentation::constants::layout::{
    TAB_CONTROL_HEIGHT, TAB_NEW_BUTTON_GAP, TAB_NEW_BUTTON_MARGIN, TAB_NEW_BUTTON_SIZE,
};
use windows::Win32::Foundation::RECT;

/// タブ列に譲らない、帯の右端側の幅（#1255）。
///
/// タブ幅圧縮はここを差し引いた残りへタブを収める。[`button_rect`] のクランプが効き始める
/// 境界そのものなので、**同じ定数から同じ順序で**導く（別々に組み立てると DPI スケールの
/// 端数でずれ、圧縮したのにクランプが起きる）。
pub(crate) fn reserved_width(dpi: u32) -> i32 {
    scale(TAB_NEW_BUTTON_GAP, dpi)
        + scale(TAB_NEW_BUTTON_SIZE, dpi)
        + scale(TAB_NEW_BUTTON_MARGIN, dpi)
}

/// 現在のタブ配置に対する + ボタンの矩形。描画・ヒットテストの共通の導出元。
///
/// 横スクロール中（#1257）は末尾タブを見ない。送り量で末尾タブの右端が動くため、追従させると
/// 末尾まで送ったときにボタンが右シェブロンの上へ戻ってしまう。窓の外側は最初からボタンの
/// 場所として予約してあるので、右端固定でよい。
pub(crate) fn rect_for(
    layouts: &[TabLayout],
    geometry: &StripGeometry,
    client_width: i32,
    dpi: u32,
) -> RECT {
    let tabs_right = if geometry.overflow {
        client_width // 必ずクランプさせる ＝ 帯の右端へ留める
    } else {
        layouts.last().map_or(0, |l| l.tab_rect.right)
    };
    button_rect(tabs_right, client_width, dpi)
}

/// 「+」ボタンの矩形。`tabs_right` は末尾タブの右端（タブが 0 枚なら 0）、`client_width` は帯の幅。
///
/// クランプは横スクロール（#1257）のときの右端固定と、帯がボタン 1 個ぶんも無いときの保険を
/// 兼ねる。描画・ヒットテストとも**タブより + ボタンを優先**するので、万一重なっても押せる。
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

    /// 横スクロール中（#1257）は末尾タブの位置に関わらず右端固定。
    ///
    /// 末尾まで送ると末尾タブの右端は窓の右端に来るので、追従させると + が右シェブロンの
    /// 上へ戻ってしまう。
    #[test]
    fn the_button_is_pinned_to_the_right_while_the_strip_scrolls() {
        let client = 400;
        let overflow = StripGeometry {
            viewport_left: 30,
            viewport_right: 340,
            overflow: true,
            max_scroll: 500,
        };
        let pinned = button_rect(client, client, 96);
        for tabs_right in [340, 500, 840] {
            let layouts = [tab_at(tabs_right - 60, tabs_right)];
            assert_eq!(
                rect_for(&layouts, &overflow, client, 96).left,
                pinned.left,
                "tabs_right={tabs_right} で + が動いた"
            );
        }

        // 溢れていなければ従来どおり末尾タブへ続く。
        let roomy = StripGeometry {
            viewport_left: 0,
            viewport_right: 370,
            overflow: false,
            max_scroll: 0,
        };
        let layouts = [tab_at(100, 200)];
        assert_eq!(
            rect_for(&layouts, &roomy, client, 96).left,
            200 + TAB_NEW_BUTTON_GAP
        );
    }

    fn tab_at(left: i32, right: i32) -> TabLayout {
        let rect = RECT {
            left,
            top: 0,
            right,
            bottom: 32,
        };
        TabLayout {
            tab_rect: rect,
            icon_rect: rect,
            text_rect: rect,
            close_btn_rect: rect,
        }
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

    /// [`reserved_width`] を空けておけばクランプは起きず、1px でも超えれば起きる（#1255）。
    ///
    /// タブ幅圧縮はこの境界を拠り所に「圧縮が効けば + は末尾タブへ重ならない」を保証する。
    /// 予約幅が過小ならクランプが残り、過大なら詰める必要のないタブまで縮む。
    #[test]
    fn reserving_the_button_width_is_exactly_what_avoids_the_clamp() {
        for dpi in [96, 120, 144, 192] {
            let gap = scale(TAB_NEW_BUTTON_GAP, dpi);
            for client in [200, 401, 800, 1237] {
                let fits = client - reserved_width(dpi);
                assert_eq!(
                    button_rect(fits, client, dpi).left,
                    fits + gap,
                    "dpi={dpi} client={client}: 予約ぶんを空けたのにクランプした"
                );
                assert!(
                    button_rect(fits + 1, client, dpi).left < fits + 1 + gap,
                    "dpi={dpi} client={client}: 1px 超えてもクランプしない ＝ 予約が過大"
                );
            }
        }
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
