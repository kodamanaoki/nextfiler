//! タブのドラッグ並べ替え（#901）の幾何と index 追随。
//!
//! Win32 の描画・入力から切り離した純関数だけを置く。ドラッグ中も
//! [`layouts`](super::state::TabState::layouts) は動かさず、掴んだタブだけを描画時に平行移動
//! する方式のため、ここでの計算はすべて「並べ替え前の配置」を入力に取る。

use super::state::TabLayout;
use windows::Win32::Foundation::RECT;

/// 掴んだタブが帯からはみ出さないよう移動量 `dx` を丸める。
///
/// 上限/下限はクライアント幅ではなく**タブ列の実寸**（先頭タブの左端〜末尾タブの右端）で
/// 決める。タブバーは横スクロールを持たず、幅を超えたタブは配置だけあって見えない（#1222）
/// ため、クライアント幅で丸めると画面外のタブの位置へはドロップできなくなる。
pub(crate) fn clamp_offset(layouts: &[TabLayout], dragged: usize, dx: i32) -> i32 {
    let (Some(first), Some(last), Some(target)) =
        (layouts.first(), layouts.last(), layouts.get(dragged))
    else {
        return 0;
    };
    let min = first.tab_rect.left - target.tab_rect.left;
    let max = last.tab_rect.right - target.tab_rect.right;
    // 掴んだタブが唯一のタブなら min > max になりうる。clamp は panic するので先に畳む。
    if min >= max { 0 } else { dx.clamp(min, max) }
}

/// 掴んだタブを `dx` 動かしたときの挿入先。
///
/// 返す値は**掴んだタブを取り除いたあとの列**に対する挿入位置なので、
/// `Vec::remove(from)` → `Vec::insert(to, _)` にそのまま渡せる。動かしていなければ
/// `dragged` と同じ値を返す。
pub(crate) fn drop_index(layouts: &[TabLayout], dragged: usize, dx: i32) -> usize {
    if dragged >= layouts.len() {
        return dragged;
    }
    let dx = clamp_offset(layouts, dragged, dx);
    let center = center_x(offset_rect(layouts[dragged].tab_rect, dx));

    // 掴んだタブの中心が相手の中心を追い越したら、その相手より後ろへ入る。タブは左詰めで
    // 重なりなく並ぶので、中心の順序はそのまま表示順と一致する。
    //
    // 中心がちょうど重なったときの扱いは**動かした向きで分ける**。端まで引っ張ると掴んだタブは
    // 端のタブとぴったり重なる（移動量が [`clamp_offset`] で丸められるため）ので、どちらか一方の
    // 不等号に固定すると右端か左端のどちらかへ届かなくなる。
    let moving_right = dx > 0;
    layouts
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != dragged)
        .filter(|(_, l)| {
            let other = center_x(l.tab_rect);
            if moving_right {
                other <= center
            } else {
                other < center
            }
        })
        .count()
}

/// ドロップ先インジケーターを引く x 座標。並べ替えが起きないなら `None`。
///
/// 他のタブは動かさないので、境界は**並べ替え前の配置**から求める。`target` は
/// [`drop_index`] の戻り値（掴んだタブを除いた列に対する挿入位置）。
pub(crate) fn indicator_x(layouts: &[TabLayout], dragged: usize, target: usize) -> Option<i32> {
    if target == dragged || dragged >= layouts.len() {
        return None;
    }
    if target < dragged {
        // 元の `target` 番目のタブの手前へ入る。
        layouts.get(target).map(|l| l.tab_rect.left)
    } else {
        // 除去済みの列で `target` 番目 ＝ 元の列の `target + 1` 番目。その手前 ＝
        // 元の `target` 番目の直後。
        layouts.get(target).map(|l| l.tab_rect.right)
    }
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
            assert_eq!(drop_index(&layouts, dragged, 0), dragged);
            assert_eq!(indicator_x(&layouts, dragged, dragged), None);
        }
    }

    #[test]
    fn a_tab_moves_only_after_passing_the_neighbour_center() {
        let layouts = strip(4, 100);
        // タブ 0（中心 50）を右へ。相手タブ 1 の中心は 150 なので、+100 でようやく並ぶ。
        assert_eq!(drop_index(&layouts, 0, 99), 0, "まだ追い越していない");
        assert_eq!(drop_index(&layouts, 0, 101), 1, "追い越したら入れ替わる");

        // 左向きも対称。タブ 3（中心 350）が相手タブ 2 の中心 250 を越えるまでは動かない。
        assert_eq!(drop_index(&layouts, 3, -99), 3);
        assert_eq!(drop_index(&layouts, 3, -101), 2);
    }

    #[test]
    fn dragging_to_either_end_lands_at_the_end() {
        let layouts = strip(4, 100);
        // 末尾へ: 移動量は clamp されるので過大な値でも末尾で止まる。
        assert_eq!(drop_index(&layouts, 0, 10_000), 3);
        // 先頭へ。
        assert_eq!(drop_index(&layouts, 3, -10_000), 0);
    }

    #[test]
    fn the_offset_is_clamped_to_the_tab_strip() {
        let layouts = strip(3, 100);
        // 先頭タブは左へは動かせない。
        assert_eq!(clamp_offset(&layouts, 0, -50), 0);
        // 末尾タブは右へは動かせない。
        assert_eq!(clamp_offset(&layouts, 2, 50), 0);
        // 中間タブは両端まで。
        assert_eq!(clamp_offset(&layouts, 1, -500), -100);
        assert_eq!(clamp_offset(&layouts, 1, 500), 100);
    }

    #[test]
    fn a_lone_tab_cannot_be_dragged_anywhere() {
        let layouts = strip(1, 100);
        assert_eq!(clamp_offset(&layouts, 0, 500), 0);
        assert_eq!(drop_index(&layouts, 0, 500), 0);
        assert_eq!(indicator_x(&layouts, 0, 0), None);
    }

    #[test]
    fn the_indicator_marks_the_boundary_the_tab_will_land_on() {
        let layouts = strip(4, 100);
        // タブ 0 を 2 番目へ ＝ 元のタブ 2 の直後（x = 300）。
        assert_eq!(indicator_x(&layouts, 0, 2), Some(300));
        // タブ 3 を先頭へ ＝ 元のタブ 0 の手前（x = 0）。
        assert_eq!(indicator_x(&layouts, 3, 0), Some(0));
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
