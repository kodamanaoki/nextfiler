//! タブのドラッグ並べ替え（#901）の幾何と index 追随。
//!
//! Win32 の描画・入力から切り離した純関数だけを置く。ドラッグ中も
//! [`layouts`](super::state::TabState::layouts) は動かさず、掴んだタブだけを描画時に平行移動
//! する方式のため、ここでの計算はすべて「並べ替え前の配置」を入力に取る。

use super::scroll::StripGeometry;
use super::state::TabLayout;
use windows::Win32::Foundation::RECT;

/// 掴んだタブが見えている範囲から出ないよう移動量 `dx` を丸める。
///
/// 上限/下限は**タブ列の実寸（先頭タブの左端〜末尾タブの右端）と窓の交わり**で決める。
///
/// 窓で丸めるのは横スクロール（#1257）が入ってから。それ以前は画面外のタブの位置へも落とせる
/// 必要があった（届く手段が他に無かった）が、いまは端まで運べば帯が送られるので、**落とし先は
/// 常に見えている**という規則に揃えられる。見えない位置へ落とせると、何が起きたのか分からない。
pub(crate) fn clamp_offset(
    layouts: &[TabLayout],
    dragged: usize,
    dx: i32,
    geometry: &StripGeometry,
) -> i32 {
    let (Some(first), Some(last), Some(target)) =
        (layouts.first(), layouts.last(), layouts.get(dragged))
    else {
        return 0;
    };
    let min = first.tab_rect.left.max(geometry.viewport_left) - target.tab_rect.left;
    let max = last.tab_rect.right.min(geometry.viewport_right) - target.tab_rect.right;
    // 掴んだタブが唯一のタブなら min > max になりうる。窓より広いタブでも同じ。
    // clamp は panic するので先に畳む。
    if min >= max { 0 } else { dx.clamp(min, max) }
}

/// 掴んだタブを `dx` 動かしたときの挿入先。
///
/// 返す値は**掴んだタブを取り除いたあとの列**に対する挿入位置なので、
/// `Vec::remove(from)` → `Vec::insert(to, _)` にそのまま渡せる。動かしていなければ
/// `dragged` と同じ値を返す。
///
/// 窓の外のスロットへは直接届かない（[`clamp_offset`]）。そこへ落とすには帯を送る — 端まで
/// 運べば送りが始まり、スロットのほうが窓へ入ってくる（#1257）。
pub(crate) fn drop_index(
    layouts: &[TabLayout],
    dragged: usize,
    dx: i32,
    geometry: &StripGeometry,
) -> usize {
    if dragged >= layouts.len() {
        return dragged;
    }
    let dx = clamp_offset(layouts, dragged, dx, geometry);
    let center = center_x(offset_rect(layouts[dragged].tab_rect, dx));
    let width = layouts[dragged].tab_rect.right - layouts[dragged].tab_rect.left;

    // 各スロット（掴んだタブをそこへ落としたときに占める位置）の中心を順に出し、掴んだタブの
    // 中心にいちばん近いものを選ぶ。
    //
    // 「相手の中心を追い越したら入れ替え」という素直な規則は**幅が違うと端に届かない**。
    // 掴んだタブが末尾タブより広いと、目一杯右へ寄せても（移動量は [`clamp_offset`] で
    // 丸められる）中心が末尾タブの中心を追い越せず、末尾へ落とせなくなる — 実機で踏んだ。
    let mut best = dragged;
    let mut best_distance = i32::MAX;
    let mut left = layouts[0].tab_rect.left;
    for slot in 0..layouts.len() {
        let distance = (left + width / 2 - center).abs();
        if distance < best_distance {
            best_distance = distance;
            best = slot;
        }
        // 次のスロットは、この位置に来る「掴んでいないタブ」1 枚ぶん右。
        let other = if slot < dragged { slot } else { slot + 1 };
        if let Some(l) = layouts.get(other) {
            left += l.tab_rect.right - l.tab_rect.left;
        }
    }
    best
}

/// 反対ペインから運ばれてきたタブを x 座標 `x`（クライアント座標）で落としたときの挿入位置
/// （#1417）。`0..=layouts.len()` を返し、`Vec::insert` にそのまま渡せる。
///
/// 規則は「`x` より右に中心があるタブの手前」。並べ替えの [`drop_index`] と違って掴んだタブは
/// この帯に居ないので、各タブの中心がそのまま境目になる——幅が違っても、どのタブの左右
/// どちらの半分に居るかで決まるので両端へ届く。
pub(crate) fn cross_drop_slot(layouts: &[TabLayout], x: i32) -> usize {
    layouts
        .iter()
        .position(|l| x < center_x(l.tab_rect))
        .unwrap_or(layouts.len())
}

/// ドラッグ中に**掴んでいない**タブを描く位置（元の配置からの移動量）。
///
/// 落とした後の並びで詰め直した位置を返すので、掴んだタブが今いる位置に**空きができる**。
/// これがドロップ先の合図になる（別途インジケーターを引くと、ポインタに追従して浮いている
/// タブがちょうどその上に重なるため見えない）。`dragged` 番目の値は使われない — 掴んだタブは
/// ポインタ追従の移動量で描くため。
///
/// `target` は [`drop_index`] の戻り値（掴んだタブを除いた列に対する挿入位置）。
pub(crate) fn slide_offsets(layouts: &[TabLayout], dragged: usize, target: usize) -> Vec<i32> {
    let mut offsets = vec![0; layouts.len()];
    if dragged >= layouts.len() || target >= layouts.len() {
        return offsets;
    }
    let mut order: Vec<usize> = (0..layouts.len()).filter(|&i| i != dragged).collect();
    order.insert(target, dragged);

    // 幅はタブごとに違う（キャプション依存）ので、元の順ではなく**落とした後の順**で詰め直す。
    let mut cursor = layouts[0].tab_rect.left;
    for &i in &order {
        let rect = layouts[i].tab_rect;
        offsets[i] = cursor - rect.left;
        cursor += rect.right - rect.left;
    }
    offsets
}

/// 掴んだタブを描くための、`dx` だけ平行移動した配置。
pub(crate) fn offset_layout(layout: &TabLayout, dx: i32) -> TabLayout {
    TabLayout {
        tab_rect: offset_rect(layout.tab_rect, dx),
        icon_rect: offset_rect(layout.icon_rect, dx),
        text_rect: offset_rect(layout.text_rect, dx),
        close_btn_rect: offset_rect(layout.close_btn_rect, dx),
    }
}

/// `from` → `to` の並べ替え後に、元は `index` を指していた参照が指すべき新しい index。
///
/// タブバー（選択中タブ）とペイン（[`active_tab_index`] ）の両方が同じ規則で追随する必要が
/// あるため、導出はこの 1 か所だけに置く。
///
/// [`active_tab_index`]: crate::presentation::components::pane::Pane::active_tab_index
pub(crate) fn follow_index(index: usize, from: usize, to: usize) -> usize {
    if index == from {
        to
    } else if from < to && index > from && index <= to {
        // 掴んだタブが右へ抜けた分、間のタブが 1 つ左へ詰まる。
        index - 1
    } else if to < from && index >= to && index < from {
        // 掴んだタブが左から割り込んだ分、間のタブが 1 つ右へずれる。
        index + 1
    } else {
        index
    }
}

fn offset_rect(rect: RECT, dx: i32) -> RECT {
    RECT {
        left: rect.left + dx,
        right: rect.right + dx,
        ..rect
    }
}

fn center_x(rect: RECT) -> i32 {
    (rect.left + rect.right) / 2
}

#[cfg(test)]
mod tests {
    use super::*;

    /// タブ列がまるごと収まる窓（横スクロールが要らない状態, #1257）。
    /// この窓では丸めはタブ列の実寸で決まり、#901 当時の振る舞いと一致する。
    fn roomy(layouts: &[TabLayout]) -> StripGeometry {
        StripGeometry {
            viewport_left: layouts.first().map_or(0, |l| l.tab_rect.left),
            viewport_right: layouts.last().map_or(0, |l| l.tab_rect.right),
            overflow: false,
            max_scroll: 0,
        }
    }

    /// 幅 `width` のタブを `count` 枚、左詰めで並べた配置。
    fn strip(count: usize, width: i32) -> Vec<TabLayout> {
        (0..count)
            .map(|i| {
                let left = i as i32 * width;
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

    #[test]
    fn not_moving_keeps_the_tab_where_it_is() {
        let layouts = strip(4, 100);
        for dragged in 0..4 {
            assert_eq!(drop_index(&layouts, dragged, 0, &roomy(&layouts)), dragged);
            // 落とし先が元の位置なら、他のタブも動かない。
            assert_eq!(slide_offsets(&layouts, dragged, dragged), vec![0, 0, 0, 0]);
        }
    }

    /// 隣のスロットの中心へ近づいたところで入れ替わる ＝ 幅の半分だけ動かせば移る。
    #[test]
    fn a_tab_swaps_once_it_is_closer_to_the_next_slot() {
        let layouts = strip(4, 100);
        assert_eq!(
            drop_index(&layouts, 0, 49, &roomy(&layouts)),
            0,
            "まだ元のスロットのほうが近い"
        );
        assert_eq!(
            drop_index(&layouts, 0, 51, &roomy(&layouts)),
            1,
            "隣のスロットのほうが近くなった"
        );

        // 左向きも対称。
        assert_eq!(drop_index(&layouts, 3, -49, &roomy(&layouts)), 3);
        assert_eq!(drop_index(&layouts, 3, -51, &roomy(&layouts)), 2);
    }

    /// 幅がまちまちでも両端へ落とせる（実機で踏んだ退行, #901）。
    ///
    /// 「相手の中心を追い越したら入れ替え」だと、掴んだタブが端のタブより広いときに
    /// 目一杯寄せても中心を追い越せず、端のスロットへ到達できなかった。
    #[test]
    fn a_wide_tab_still_reaches_both_ends() {
        // 幅 164 / 128 / 110（実機のタブ幅に近い比率）。
        let mut layouts = strip(3, 0);
        for (i, (left, right)) in [(0, 164), (164, 292), (292, 402)].iter().enumerate() {
            layouts[i].tab_rect.left = *left;
            layouts[i].tab_rect.right = *right;
        }

        // いちばん広い先頭タブを右端へ。
        assert_eq!(drop_index(&layouts, 0, 10_000, &roomy(&layouts)), 2);
        // いちばん狭い末尾タブを左端へ。
        assert_eq!(drop_index(&layouts, 2, -10_000, &roomy(&layouts)), 0);
        // 動かさなければどれも据え置き。
        for dragged in 0..3 {
            assert_eq!(drop_index(&layouts, dragged, 0, &roomy(&layouts)), dragged);
        }
    }

    #[test]
    fn dragging_to_either_end_lands_at_the_end() {
        let layouts = strip(4, 100);
        // 末尾へ: 移動量は clamp されるので過大な値でも末尾で止まる。
        assert_eq!(drop_index(&layouts, 0, 10_000, &roomy(&layouts)), 3);
        // 先頭へ。
        assert_eq!(drop_index(&layouts, 3, -10_000, &roomy(&layouts)), 0);
    }

    #[test]
    fn the_offset_is_clamped_to_the_tab_strip() {
        let layouts = strip(3, 100);
        // 先頭タブは左へは動かせない。
        assert_eq!(clamp_offset(&layouts, 0, -50, &roomy(&layouts)), 0);
        // 末尾タブは右へは動かせない。
        assert_eq!(clamp_offset(&layouts, 2, 50, &roomy(&layouts)), 0);
        // 中間タブは両端まで。
        assert_eq!(clamp_offset(&layouts, 1, -500, &roomy(&layouts)), -100);
        assert_eq!(clamp_offset(&layouts, 1, 500, &roomy(&layouts)), 100);
    }

    /// 横スクロール中（#1257）は、掴んだタブは**窓の中**にしか行けない。
    ///
    /// 窓の外のスロットへは端で始まる送りで届く（送られた配置がここへ入力され直す）ので、
    /// 見えない位置へ落とす経路は要らない。
    #[test]
    fn a_dragged_tab_stays_inside_the_viewport_while_the_strip_scrolls() {
        // 幅 100 のタブ 6 枚 [0,600) を、窓 [0,250) で覗いている状態。
        let layouts = strip(6, 100);
        let geo = StripGeometry {
            viewport_left: 0,
            viewport_right: 250,
            overflow: true,
            max_scroll: 350,
        };

        // 先頭タブは窓の右端まで（150）で止まる。タブ列の実寸で丸めていた頃は 500 まで動けた。
        assert_eq!(clamp_offset(&layouts, 0, 10_000, &geo), 150);
        assert_eq!(
            drop_index(&layouts, 0, 10_000, &geo),
            1,
            "見えているのは 2 枚半"
        );
        // 左へは窓の左端まで。
        assert_eq!(clamp_offset(&layouts, 2, -10_000, &geo), -200);
        assert_eq!(drop_index(&layouts, 2, -10_000, &geo), 0);

        // 末尾まで送った状態（配置が左へ 350 ずれる）では、末尾のスロットが窓へ入ってくる。
        let scrolled: Vec<TabLayout> = layouts.iter().map(|l| offset_layout(l, -350)).collect();
        assert_eq!(drop_index(&scrolled, 3, 10_000, &geo), 5, "末尾まで届く");
    }

    /// 窓より広いタブは動かせない（`clamp` の panic 条件でもある）。
    #[test]
    fn a_tab_wider_than_the_viewport_does_not_move() {
        let layouts = strip(3, 300);
        let geo = StripGeometry {
            viewport_left: 0,
            viewport_right: 200,
            overflow: true,
            max_scroll: 700,
        };
        assert_eq!(clamp_offset(&layouts, 0, 500, &geo), 0);
    }

    #[test]
    fn a_lone_tab_cannot_be_dragged_anywhere() {
        let layouts = strip(1, 100);
        assert_eq!(clamp_offset(&layouts, 0, 500, &roomy(&layouts)), 0);
        assert_eq!(drop_index(&layouts, 0, 500, &roomy(&layouts)), 0);
        assert_eq!(slide_offsets(&layouts, 0, 0), vec![0]);
    }

    /// 掴んでいないタブは詰め直され、落とし先に空きができる。
    #[test]
    fn the_other_tabs_slide_aside_to_open_the_landing_slot() {
        let layouts = strip(4, 100);

        // タブ 0 を末尾へ → 残り 3 枚が 1 枚ぶん左へ詰まり、[300,400) が空く。
        let offsets = slide_offsets(&layouts, 0, 3);
        assert_eq!(offsets[1], -100);
        assert_eq!(offsets[2], -100);
        assert_eq!(offsets[3], -100);
        assert_eq!(offsets[0], 300, "掴んだタブの空き位置（描画には使わない）");

        // タブ 3 を先頭へ → 残り 3 枚が 1 枚ぶん右へずれ、[0,100) が空く。
        let offsets = slide_offsets(&layouts, 3, 0);
        assert_eq!(offsets[0], 100);
        assert_eq!(offsets[1], 100);
        assert_eq!(offsets[2], 100);
        assert_eq!(offsets[3], -300);
    }

    /// タブ幅はキャプションで変わるので、空きの大きさは**掴んだタブ自身の幅**になる。
    #[test]
    fn the_landing_slot_is_as_wide_as_the_dragged_tab() {
        // 幅 50 / 200 / 80 の 3 枚（左端 0 / 50 / 250）。
        let mut layouts = strip(3, 0);
        for (i, (left, right)) in [(0, 50), (50, 250), (250, 330)].iter().enumerate() {
            layouts[i].tab_rect.left = *left;
            layouts[i].tab_rect.right = *right;
        }

        // 真ん中（幅 200）を末尾へ → 3 枚目が 200 ぶん左へ、空きは [130,330)。
        let offsets = slide_offsets(&layouts, 1, 2);
        assert_eq!(offsets[0], 0, "先頭は動かない");
        assert_eq!(offsets[2], -200, "3 枚目が掴んだタブの幅ぶん詰まる");
        assert_eq!(offsets[1], 130 - 50, "空きは 50+80=130 から");
    }

    #[test]
    fn moving_a_tab_right_pulls_the_ones_it_passed_left() {
        // [A,B,C,D] で A を index 2 へ → [B,C,D,A]
        assert_eq!(follow_index(0, 0, 2), 2, "掴んだタブ自身");
        assert_eq!(follow_index(1, 0, 2), 0, "B");
        assert_eq!(follow_index(2, 0, 2), 1, "C");
        assert_eq!(follow_index(3, 0, 2), 3, "D は動かない");
    }

    #[test]
    fn moving_a_tab_left_pushes_the_ones_it_passed_right() {
        // [A,B,C,D] で D を index 1 へ → [A,D,B,C]
        assert_eq!(follow_index(3, 3, 1), 1, "掴んだタブ自身");
        assert_eq!(follow_index(0, 3, 1), 0, "A は動かない");
        assert_eq!(follow_index(1, 3, 1), 2, "B");
        assert_eq!(follow_index(2, 3, 1), 3, "C");
    }

    #[test]
    fn the_offset_layout_shifts_every_part_together() {
        let layouts = strip(2, 100);
        let moved = offset_layout(&layouts[0], 30);
        assert_eq!(moved.tab_rect.left, 30);
        assert_eq!(moved.tab_rect.right, 130);
        assert_eq!(moved.icon_rect.left, 30);
        assert_eq!(moved.close_btn_rect.right, 130);
        // 縦方向は動かさない。
        assert_eq!(moved.tab_rect.top, layouts[0].tab_rect.top);
        assert_eq!(moved.tab_rect.bottom, layouts[0].tab_rect.bottom);
    }
}
