//! タブバーの横スクロール（#1257）。
//!
//! タブ幅圧縮（#1255）は `TAB_MIN_WIDTH` で下げ止まるので、**最小幅でも収まらない枚数**では
//! タブ列が帯を超える。そこへ到達する手段がこのモジュールで、送り量は
//! [`TabState::scroll_x`] 1 本に集約する。
//!
//! # 送り量を配置へ焼き込む
//!
//! `scroll_x` は [`layout::recompute`](super::layout::recompute) が配置を作る時点で原点へ
//! 織り込まれ、[`layouts`](super::state::TabState::layouts) は**常にクライアント座標**になる。
//! ヒットテスト・ドラッグ並べ替え（#901）・支援技術への公開（#1222）・+ ボタン（#679）は
//! どれも `layouts` を読むだけなので、送り量を各経路で足し直す必要が無い — 足し忘れは
//! 経路の数だけ再発するため、変換は 1 か所に閉じ込める。
//!
//! ここに置くのは Win32 に触れない幾何の純関数と、`scroll_x` を書き換える唯一の入口
//! （[`set_scroll`]）だけ。

use super::layout::scale;
use super::new_tab_button;
use super::state::{TabLayout, TabState};
use crate::presentation::constants::layout::{
    TAB_CONTROL_HEIGHT, TAB_DRAG_SCROLL_STEP, TAB_SCROLL_BUTTON_GAP, TAB_SCROLL_BUTTON_MARGIN,
    TAB_SCROLL_BUTTON_SIZE, TAB_SCROLL_WHEEL_STEP,
};
use windows::Win32::Foundation::RECT;

/// 帯を送る向き。
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum ScrollDir {
    Left,
    Right,
}

/// タブを見せる範囲と、そこへ収まらないぶんの送り量の上限（#1257）。
///
/// [`layout::recompute`](super::layout::recompute) だけが作り、描画・入力・支援技術は
/// これを読む。溢れていなければ従来どおり帯の左端から + ボタンの手前までがそのまま viewport で、
/// [`max_scroll`](Self::max_scroll) は 0 になる。
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StripGeometry {
    pub(crate) viewport_left: i32,
    pub(crate) viewport_right: i32,
    /// 最小幅まで詰めても収まらない ＝ シェブロンを出してスクロールする状態。
    pub(crate) overflow: bool,
    /// [`TabState::scroll_x`] の上限。0 なら動かせない。
    pub(crate) max_scroll: i32,
}

/// 左シェブロンがタブ列に譲らない幅（帯の左端からタブ列の左端まで）。
pub(crate) fn reserved_left(dpi: u32) -> i32 {
    scale(TAB_SCROLL_BUTTON_MARGIN, dpi) + scale(TAB_SCROLL_BUTTON_SIZE, dpi) + gap(dpi)
}

/// 右シェブロンがタブ列に譲らない幅。右端の余白は + ボタン（#679）の予約幅が持つので、
/// ここは記号ぶんと間隔だけ。
pub(crate) fn reserved_right(dpi: u32) -> i32 {
    gap(dpi) + scale(TAB_SCROLL_BUTTON_SIZE, dpi)
}

fn gap(dpi: u32) -> i32 {
    scale(TAB_SCROLL_BUTTON_GAP, dpi)
}

/// 溢れているときにタブを見せる範囲（クライアント座標）。
///
/// ```text
/// │[◀]  [ タブ列を覗く窓 ]  [▶] [+] │
/// ```
///
/// 帯が狭すぎて両シェブロンと + で埋まる場合は幅 0 の範囲を返す（負にはしない）。
pub(crate) fn viewport(client_width: i32, dpi: u32) -> (i32, i32) {
    let left = reserved_left(dpi);
    let right = client_width - new_tab_button::reserved_width(dpi) - reserved_right(dpi);
    (left, right.max(left))
}

/// シェブロン 1 つの矩形。描画・ヒットテストの共通の導出元。
///
/// [`viewport`] と**同じ値から**組み立てる（別々に足すと DPI スケールの端数でずれ、タブ列と
/// 記号が重なる）。
pub(crate) fn button_rect(dir: ScrollDir, client_width: i32, dpi: u32) -> RECT {
    let (viewport_left, viewport_right) = viewport(client_width, dpi);
    let size = scale(TAB_SCROLL_BUTTON_SIZE, dpi);
    let left = match dir {
        ScrollDir::Left => viewport_left - gap(dpi) - size,
        ScrollDir::Right => viewport_right + gap(dpi),
    };
    let top = (scale(TAB_CONTROL_HEIGHT, dpi) - size) / 2;
    RECT {
        left,
        top,
        right: left + size,
        bottom: top + size,
    }
}

/// `dir` へまだ送れるか。端に着いたシェブロンは押しても何も起きない（無効表示）。
pub(crate) fn can_scroll(geometry: &StripGeometry, scroll_x: i32, dir: ScrollDir) -> bool {
    match dir {
        ScrollDir::Left => scroll_x > 0,
        ScrollDir::Right => scroll_x < geometry.max_scroll,
    }
}

/// シェブロン 1 クリックで送る量（`scroll_x` の差分）。
///
/// 「次の 1 枚がちょうど収まる位置」まで送る。固定幅で送ると、タブの幅がまちまちなときに
/// 端で必ず 1 枚が半端に切れたままになる。
pub(crate) fn step_delta(layouts: &[TabLayout], geometry: &StripGeometry, dir: ScrollDir) -> i32 {
    match dir {
        // 右端から食み出している最初のタブの右端を、窓の右端へ合わせる。
        ScrollDir::Right => layouts
            .iter()
            .map(|l| l.tab_rect.right)
            .find(|&right| right > geometry.viewport_right)
            .map_or(0, |right| right - geometry.viewport_right),
        // 左端から食み出している最後のタブの左端を、窓の左端へ合わせる。
        ScrollDir::Left => layouts
            .iter()
            .map(|l| l.tab_rect.left)
            .rfind(|&left| left < geometry.viewport_left)
            .map_or(0, |left| left - geometry.viewport_left),
    }
}

/// 表示順 `index` のタブを窓の中へ入れるのに要る送り量（`scroll_x` の差分）。
///
/// 左右どちらへも食み出しうるときは**左端を優先**する（キャプションの頭が読めるほうが手掛かりに
/// なる）。既に収まっていれば 0。
pub(crate) fn into_view_delta(
    layouts: &[TabLayout],
    geometry: &StripGeometry,
    index: usize,
) -> i32 {
    let Some(rect) = layouts.get(index).map(|l| l.tab_rect) else {
        return 0;
    };
    if rect.left < geometry.viewport_left {
        rect.left - geometry.viewport_left
    } else if rect.right > geometry.viewport_right {
        rect.right - geometry.viewport_right
    } else {
        0
    }
}

/// ホイールの回転量から送り量（`scroll_x` の差分）と持ち越しを求める。
///
/// 高分解能ホイールは 1 ノッチを刻んで送ってくるので、`WHEEL_DELTA`(120) に満たない回転は
/// `accum` へ溜める。溜めずに切り捨てると、細かく回すだけのホイールでは永久に動かない。
/// 手前へ回す（`delta` が負）と右へ送る — 縦スクロールの「先へ進む」と向きを揃える。
pub(crate) fn wheel_delta(wheel: i32, accum: i32, dpi: u32) -> (i32, i32) {
    let total = accum + wheel;
    let notches = total / 120;
    (
        -notches * scale(TAB_SCROLL_WHEEL_STEP, dpi),
        total - notches * 120,
    )
}

/// ドラッグ並べ替え（#901）中に帯を送る向き。窓の中に居る間は `None`。
///
/// 掴んだタブは窓の内側へ丸められる（[`drag::clamp_offset`](super::drag::clamp_offset)）ので、
/// 窓の外まで運ぼうとした状態＝「もっと先へ落としたい」の合図として送りに変える。
pub(crate) fn drag_scroll_dir(geometry: &StripGeometry, pointer_x: i32) -> Option<ScrollDir> {
    if !geometry.overflow {
        return None;
    }
    if pointer_x > geometry.viewport_right {
        Some(ScrollDir::Right)
    } else if pointer_x < geometry.viewport_left {
        Some(ScrollDir::Left)
    } else {
        None
    }
}

/// ドラッグ中の端送り 1 コマぶんの差分。
pub(crate) fn drag_step_delta(dir: ScrollDir, dpi: u32) -> i32 {
    let step = scale(TAB_DRAG_SCROLL_STEP, dpi).max(1);
    match dir {
        ScrollDir::Left => -step,
        ScrollDir::Right => step,
    }
}

/// 送り量を `new_scroll` にする。**`scroll_x` を書き換える唯一の入口**。動いたら `true`。
///
/// 配置は作り直さず平行移動で済ませる（幅は送っても変わらないので、キャプションを測り直す
/// 必要が無い）。移動は [`drag::offset_layout`](super::drag::offset_layout) を通し、タブの各部が
/// ばらけない形を 1 つに保つ。
pub(crate) fn set_scroll(state: &mut TabState, new_scroll: i32) -> bool {
    let clamped = new_scroll.clamp(0, state.geometry.max_scroll);
    let delta = clamped - state.scroll_x;
    if delta == 0 {
        return false;
    }
    state.scroll_x = clamped;
    for layout in &mut state.layouts {
        *layout = super::drag::offset_layout(layout, -delta);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::constants::layout::TAB_NEW_BUTTON_MARGIN;

    fn geometry(left: i32, right: i32, max_scroll: i32) -> StripGeometry {
        StripGeometry {
            viewport_left: left,
            viewport_right: right,
            overflow: max_scroll > 0,
            max_scroll,
        }
    }

    /// 幅 `width` のタブを `count` 枚、`origin` から左詰めで並べた配置。
    fn strip(count: usize, width: i32, origin: i32) -> Vec<TabLayout> {
        (0..count)
            .map(|i| {
                let left = origin + i as i32 * width;
                let rect = RECT {
                    left,
                    top: 0,
                    right: left + width,
                    bottom: 32,
                };
                TabLayout {
                    tab_rect: rect,
                    icon_rect: rect,
                    text_rect: rect,
                    close_btn_rect: rect,
                }
            })
            .collect()
    }

    /// シェブロンは窓のすぐ外側に並び、タブ列とは重ならない。
    #[test]
    fn the_chevrons_sit_just_outside_the_viewport() {
        for dpi in [96, 120, 144, 192] {
            let client = 800;
            let (left, right) = viewport(client, dpi);
            let back = button_rect(ScrollDir::Left, client, dpi);
            let forward = button_rect(ScrollDir::Right, client, dpi);

            assert_eq!(back.left, scale(TAB_SCROLL_BUTTON_MARGIN, dpi), "dpi={dpi}");
            assert!(back.right <= left, "dpi={dpi}: ◀ が窓へ食い込んだ");
            assert!(forward.left >= right, "dpi={dpi}: ▶ が窓へ食い込んだ");
            // ▶ の右には + ボタン（#679）ぶんだけが残る。
            assert_eq!(
                forward.right,
                client - scale(TAB_NEW_BUTTON_MARGIN, dpi) - scale(24, dpi) - scale(2, dpi),
                "dpi={dpi}: ▶ と + の間隔がずれた"
            );
        }
    }

    /// 予約幅と窓は同じ値から導く（別々に足すと端数でずれる）。
    #[test]
    fn the_viewport_matches_what_the_chevrons_reserve() {
        for dpi in [96, 120, 144, 192] {
            let client = 749;
            let (left, right) = viewport(client, dpi);
            assert_eq!(left, reserved_left(dpi), "dpi={dpi}");
            assert_eq!(
                right,
                client - new_tab_button::reserved_width(dpi) - reserved_right(dpi),
                "dpi={dpi}"
            );
        }
    }

    /// 帯がシェブロンと + で埋まる幅でも窓は反転しない。
    #[test]
    fn a_bar_too_narrow_for_the_chevrons_has_an_empty_viewport() {
        let (left, right) = viewport(10, 96);
        assert_eq!(left, right, "窓が反転した");
    }

    /// 1 クリックで、切れていた次の 1 枚がちょうど収まる。
    #[test]
    fn one_click_brings_the_next_tab_fully_into_view() {
        // 幅 100 のタブ 6 枚を [0,600) に並べ、窓は [0,250)。
        let layouts = strip(6, 100, 0);
        let geo = geometry(0, 250, 350);

        // 右へ: 250 を跨いでいるのは 3 枚目 [200,300) なので 50 送る。
        assert_eq!(step_delta(&layouts, &geo, ScrollDir::Right), 50);
        // 左へ: 窓の左端より左に居るタブは無い。
        assert_eq!(step_delta(&layouts, &geo, ScrollDir::Left), 0);

        // 120 送った状態（配置は左へ 120 ずれる）。
        let scrolled = strip(6, 100, -120);
        assert_eq!(
            step_delta(&scrolled, &geo, ScrollDir::Right),
            30,
            "[280,380)"
        );
        assert_eq!(
            step_delta(&scrolled, &geo, ScrollDir::Left),
            -20,
            "左で切れている [-20,80) の頭を出す"
        );
    }

    /// 収まっているタブは動かさない。左右どちらへ外れていても 1 手で入る。
    #[test]
    fn scrolling_a_tab_into_view_moves_only_as_far_as_needed() {
        let layouts = strip(6, 100, -120);
        let geo = geometry(0, 250, 350);

        assert_eq!(
            into_view_delta(&layouts, &geo, 1),
            -20,
            "[-20,80) の頭が出る"
        );
        assert_eq!(
            into_view_delta(&layouts, &geo, 2),
            0,
            "[80,180) は収まっている"
        );
        assert_eq!(
            into_view_delta(&layouts, &geo, 3),
            30,
            "[180,280) の右が出る"
        );
        assert_eq!(
            into_view_delta(&layouts, &geo, 0),
            -120,
            "[-120,-20) は左端へ"
        );
        assert_eq!(into_view_delta(&layouts, &geo, 99), 0, "範囲外は動かさない");
    }

    /// 窓より広いタブは左端を合わせる（キャプションの頭を残す）。
    #[test]
    fn a_tab_wider_than_the_viewport_aligns_to_its_left_edge() {
        let layouts = strip(1, 400, -50);
        let geo = geometry(0, 250, 150);
        assert_eq!(into_view_delta(&layouts, &geo, 0), -50);
    }

    /// 端では送れない ＝ シェブロンは無効。
    #[test]
    fn the_chevrons_go_dead_at_both_ends() {
        let geo = geometry(0, 250, 350);
        assert!(!can_scroll(&geo, 0, ScrollDir::Left));
        assert!(can_scroll(&geo, 0, ScrollDir::Right));
        assert!(can_scroll(&geo, 350, ScrollDir::Left));
        assert!(!can_scroll(&geo, 350, ScrollDir::Right));
    }

    /// ホイールは手前へ回すと右へ送る。細かい回転は溜めてから効く。
    #[test]
    fn a_high_resolution_wheel_accumulates_until_it_makes_a_notch() {
        let step = scale(TAB_SCROLL_WHEEL_STEP, 96);
        assert_eq!(wheel_delta(-120, 0, 96), (step, 0), "1 ノッチ手前 ＝ 右へ");
        assert_eq!(wheel_delta(120, 0, 96), (-step, 0), "奥へ ＝ 左へ");

        // 40 ずつ 3 回で 1 ノッチ。切り捨てると永久に動かない。
        let (delta, accum) = wheel_delta(-40, 0, 96);
        assert_eq!((delta, accum), (0, -40));
        let (delta, accum) = wheel_delta(-40, accum, 96);
        assert_eq!((delta, accum), (0, -80));
        let (delta, accum) = wheel_delta(-40, accum, 96);
        assert_eq!((delta, accum), (step, 0));
    }

    /// 送り幅は DPI に比例する。
    #[test]
    fn the_wheel_step_scales_with_dpi() {
        assert_eq!(wheel_delta(-120, 0, 192).0, wheel_delta(-120, 0, 96).0 * 2);
        assert_eq!(
            drag_step_delta(ScrollDir::Right, 192),
            drag_step_delta(ScrollDir::Right, 96) * 2
        );
        assert_eq!(
            drag_step_delta(ScrollDir::Left, 96),
            -drag_step_delta(ScrollDir::Right, 96)
        );
    }

    /// ドラッグ中は窓の外へ運ぼうとしたときだけ送る。
    #[test]
    fn dragging_past_the_edge_starts_scrolling() {
        let geo = geometry(30, 250, 350);
        assert_eq!(drag_scroll_dir(&geo, 251), Some(ScrollDir::Right));
        assert_eq!(drag_scroll_dir(&geo, 29), Some(ScrollDir::Left));
        assert_eq!(drag_scroll_dir(&geo, 100), None, "窓の中では送らない");
        assert_eq!(drag_scroll_dir(&geo, 250), None, "端ちょうどはまだ中");

        // 溢れていなければ端まで運んでも送らない。
        let mut roomy = geometry(0, 250, 0);
        roomy.overflow = false;
        assert_eq!(drag_scroll_dir(&roomy, 10_000), None);
    }
}
