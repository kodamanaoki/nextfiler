//! Geometry and index following for drag reorder of tabs (#901).
//!
//! Only pure functions separated from Win32 drawing and input live here. Even during a drag,
//! [`layouts`](super::state::TabState::layouts) is not moved and only the grabbed tab is
//! translated at drawing time, so every computation here takes the "layout before the reorder" as
//! its input.

use super::scroll::StripGeometry;
use super::state::TabLayout;
use windows::Win32::Foundation::RECT;

/// Clamps the movement `dx` so that the grabbed tab does not leave the visible range.
///
/// The upper/lower limits are decided by **the intersection of the actual extent of the tab strip
/// (left edge of the first tab to right edge of the last tab) and the viewport**.
///
/// Clamping to the viewport began when horizontal scrolling (#1257) arrived. Before that, a tab
/// had to be droppable even at the position of tabs off screen (there was no other way to reach
/// them), but now carrying it to the edge scrolls the tab bar, so the rule can be aligned to
/// **the drop target is always visible**. If a tab could be dropped at an invisible position, it
/// would be unclear what happened.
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
    // If the grabbed tab is the only tab, min > max is possible. The same for a tab wider than the
    // viewport. `clamp` panics, so settle that case first.
    if min >= max { 0 } else { dx.clamp(min, max) }
}

/// The insertion target when the grabbed tab is moved by `dx`.
///
/// The returned value is an insertion position for the **sequence with the grabbed tab removed**,
/// so it can be passed as is to `Vec::remove(from)` → `Vec::insert(to, _)`. If it has not been
/// moved, it returns the same value as `dragged`.
///
/// Slots outside the viewport cannot be reached directly ([`clamp_offset`]). To drop there, scroll
/// the tab bar — carrying it to the edge starts the scrolling, and the slot comes into the
/// viewport (#1257).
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

    // Compute the center of each slot (the position the grabbed tab would occupy if dropped there)
    // in turn, and pick the one closest to the center of the grabbed tab.
    //
    // The straightforward rule "swap once it passes the other's center" **cannot reach the end when
    // widths differ**. If the grabbed tab is wider than the last tab, even pushed as far right as
    // possible (the movement is clamped by [`clamp_offset`]) its center cannot pass the center of
    // the last tab, so it cannot be dropped at the end — hit on a real machine.
    let mut best = dragged;
    let mut best_distance = i32::MAX;
    let mut left = layouts[0].tab_rect.left;
    for slot in 0..layouts.len() {
        let distance = (left + width / 2 - center).abs();
        if distance < best_distance {
            best_distance = distance;
            best = slot;
        }
        // The next slot is to the right by one "not grabbed tab" that would come at this position.
        let other = if slot < dragged { slot } else { slot + 1 };
        if let Some(l) = layouts.get(other) {
            left += l.tab_rect.right - l.tab_rect.left;
        }
    }
    best
}

/// The insertion position when a tab carried from the opposite pane is dropped at x coordinate
/// `x` (client coordinates) (#1417). Returns `0..=layouts.len()`, which can be passed as is to
/// `Vec::insert`.
///
/// The rule is "in front of the tab whose center is to the right of `x`". Unlike [`drop_index`]
/// for reordering, the grabbed tab is not in this tab bar, so the center of each tab is the
/// boundary as is — even with different widths it is decided by which half (left or right) of a
/// tab the pointer is in, so both ends are reachable.
pub(crate) fn cross_drop_slot(layouts: &[TabLayout], x: i32) -> usize {
    layouts
        .iter()
        .position(|l| x < center_x(l.tab_rect))
        .unwrap_or(layouts.len())
}

/// The positions (movement from the original layout) at which tabs that are **not grabbed** are
/// drawn during a drag.
///
/// It returns positions repacked in the order after the drop, so a **gap opens** where the grabbed
/// tab is now. This is the signal of the drop target (drawing a separate indicator would not be
/// visible, because the tab floating along with the pointer overlaps exactly over it). The value
/// at index `dragged` is not used — the grabbed tab is drawn with the movement that follows the
/// pointer.
///
/// `target` is the return value of [`drop_index`] (the insertion position for the sequence without
/// the grabbed tab).
pub(crate) fn slide_offsets(layouts: &[TabLayout], dragged: usize, target: usize) -> Vec<i32> {
    let mut offsets = vec![0; layouts.len()];
    if dragged >= layouts.len() || target >= layouts.len() {
        return offsets;
    }
    let mut order: Vec<usize> = (0..layouts.len()).filter(|&i| i != dragged).collect();
    order.insert(target, dragged);

    // Widths differ per tab (depending on the caption), so repack in the **order after the drop**,
    // not the original order.
    let mut cursor = layouts[0].tab_rect.left;
    for &i in &order {
        let rect = layouts[i].tab_rect;
        offsets[i] = cursor - rect.left;
        cursor += rect.right - rect.left;
    }
    offsets
}

/// The layout translated by `dx`, for drawing the grabbed tab.
pub(crate) fn offset_layout(layout: &TabLayout, dx: i32) -> TabLayout {
    TabLayout {
        tab_rect: offset_rect(layout.tab_rect, dx),
        icon_rect: offset_rect(layout.icon_rect, dx),
        text_rect: offset_rect(layout.text_rect, dx),
        close_btn_rect: offset_rect(layout.close_btn_rect, dx),
    }
}

/// The new index that a reference originally pointing to `index` should point to after the
/// reorder `from` → `to`.
///
/// Both the tab bar (selected tab) and the pane ([`active_tab_index`]) need to follow by the same
/// rule, so the derivation lives in this one place only.
///
/// [`active_tab_index`]: crate::presentation::components::pane::Pane::active_tab_index
pub(crate) fn follow_index(index: usize, from: usize, to: usize) -> usize {
    if index == from {
        to
    } else if from < to && index > from && index <= to {
        // As the grabbed tab moved out to the right, the tabs in between close up by one to the
        // left.
        index - 1
    } else if to < from && index >= to && index < from {
        // As the grabbed tab cut in from the left, the tabs in between shift by one to the right.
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

    /// A viewport that fits the whole tab strip (the state where no horizontal scrolling is needed,
    /// #1257). In this viewport the clamping is decided by the actual extent of the tab strip,
    /// matching the behavior at the time of #901.
    fn roomy(layouts: &[TabLayout]) -> StripGeometry {
        StripGeometry {
            viewport_left: layouts.first().map_or(0, |l| l.tab_rect.left),
            viewport_right: layouts.last().map_or(0, |l| l.tab_rect.right),
            overflow: false,
            max_scroll: 0,
        }
    }

    /// A layout of `count` tabs of width `width`, lined up left-aligned.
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
            // If the drop target is the original position, the other tabs do not move either.
            assert_eq!(slide_offsets(&layouts, dragged, dragged), vec![0, 0, 0, 0]);
        }
    }

    /// It swaps once it gets closer to the center of the neighboring slot = moving by half the
    /// width is enough to move over.
    #[test]
    fn a_tab_swaps_once_it_is_closer_to_the_next_slot() {
        let layouts = strip(4, 100);
        assert_eq!(
            drop_index(&layouts, 0, 49, &roomy(&layouts)),
            0,
            "the original slot is still closer"
        );
        assert_eq!(
            drop_index(&layouts, 0, 51, &roomy(&layouts)),
            1,
            "the neighboring slot became closer"
        );

        // The leftward direction is symmetric.
        assert_eq!(drop_index(&layouts, 3, -49, &roomy(&layouts)), 3);
        assert_eq!(drop_index(&layouts, 3, -51, &roomy(&layouts)), 2);
    }

    /// A tab can be dropped at both ends even when widths vary (a regression hit on a real machine,
    /// #901).
    ///
    /// With "swap once it passes the other's center", when the grabbed tab was wider than the tab
    /// at the end, even pushed as far as possible its center could not pass, and the slot at the
    /// end could not be reached.
    #[test]
    fn a_wide_tab_still_reaches_both_ends() {
        // Widths 164 / 128 / 110 (ratios close to tab widths on a real machine).
        let mut layouts = strip(3, 0);
        for (i, (left, right)) in [(0, 164), (164, 292), (292, 402)].iter().enumerate() {
            layouts[i].tab_rect.left = *left;
            layouts[i].tab_rect.right = *right;
        }

        // The widest first tab to the right end.
        assert_eq!(drop_index(&layouts, 0, 10_000, &roomy(&layouts)), 2);
        // The narrowest last tab to the left end.
        assert_eq!(drop_index(&layouts, 2, -10_000, &roomy(&layouts)), 0);
        // If not moved, every tab stays where it is.
        for dragged in 0..3 {
            assert_eq!(drop_index(&layouts, dragged, 0, &roomy(&layouts)), dragged);
        }
    }

    #[test]
    fn dragging_to_either_end_lands_at_the_end() {
        let layouts = strip(4, 100);
        // To the end: the movement is clamped, so even an excessive value stops at the end.
        assert_eq!(drop_index(&layouts, 0, 10_000, &roomy(&layouts)), 3);
        // To the start.
        assert_eq!(drop_index(&layouts, 3, -10_000, &roomy(&layouts)), 0);
    }

    #[test]
    fn the_offset_is_clamped_to_the_tab_strip() {
        let layouts = strip(3, 100);
        // The first tab cannot move to the left.
        assert_eq!(clamp_offset(&layouts, 0, -50, &roomy(&layouts)), 0);
        // The last tab cannot move to the right.
        assert_eq!(clamp_offset(&layouts, 2, 50, &roomy(&layouts)), 0);
        // A middle tab can go as far as both ends.
        assert_eq!(clamp_offset(&layouts, 1, -500, &roomy(&layouts)), -100);
        assert_eq!(clamp_offset(&layouts, 1, 500, &roomy(&layouts)), 100);
    }

    /// While scrolling horizontally (#1257), the grabbed tab can only go **inside the viewport**.
    ///
    /// Slots outside the viewport are reached by the scrolling that starts at the edge (the
    /// scrolled layout is fed in here again), so no path that drops at an invisible position is
    /// needed.
    #[test]
    fn a_dragged_tab_stays_inside_the_viewport_while_the_strip_scrolls() {
        // The state of peeking at six tabs of width 100 over [0,600) through the viewport [0,250).
        let layouts = strip(6, 100);
        let geo = StripGeometry {
            viewport_left: 0,
            viewport_right: 250,
            overflow: true,
            max_scroll: 350,
        };

        // The first tab stops at the right edge of the viewport (150). When clamping used the
        // actual extent of the tab strip, it could move up to 500.
        assert_eq!(clamp_offset(&layouts, 0, 10_000, &geo), 150);
        assert_eq!(
            drop_index(&layouts, 0, 10_000, &geo),
            1,
            "two and a half tabs are visible"
        );
        // To the left, as far as the left edge of the viewport.
        assert_eq!(clamp_offset(&layouts, 2, -10_000, &geo), -200);
        assert_eq!(drop_index(&layouts, 2, -10_000, &geo), 0);

        // In the state scrolled to the end (the layout shifts 350 to the left), the slot at the end
        // comes into the viewport.
        let scrolled: Vec<TabLayout> = layouts.iter().map(|l| offset_layout(l, -350)).collect();
        assert_eq!(drop_index(&scrolled, 3, 10_000, &geo), 5, "reaches the end");
    }

    /// A tab wider than the viewport cannot move (it is also the panic condition of `clamp`).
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

    /// Tabs that are not grabbed are repacked, and a gap opens at the drop target.
    #[test]
    fn the_other_tabs_slide_aside_to_open_the_landing_slot() {
        let layouts = strip(4, 100);

        // Tab 0 to the end → the remaining 3 close up by one tab to the left, and [300,400) opens.
        let offsets = slide_offsets(&layouts, 0, 3);
        assert_eq!(offsets[1], -100);
        assert_eq!(offsets[2], -100);
        assert_eq!(offsets[3], -100);
        assert_eq!(
            offsets[0], 300,
            "the gap position of the grabbed tab (not used for drawing)"
        );

        // Tab 3 to the start → the remaining 3 shift by one tab to the right, and [0,100) opens.
        let offsets = slide_offsets(&layouts, 3, 0);
        assert_eq!(offsets[0], 100);
        assert_eq!(offsets[1], 100);
        assert_eq!(offsets[2], 100);
        assert_eq!(offsets[3], -300);
    }

    /// Tab widths vary with the caption, so the size of the gap is **the width of the grabbed tab
    /// itself**.
    #[test]
    fn the_landing_slot_is_as_wide_as_the_dragged_tab() {
        // Three tabs of width 50 / 200 / 80 (left edges 0 / 50 / 250).
        let mut layouts = strip(3, 0);
        for (i, (left, right)) in [(0, 50), (50, 250), (250, 330)].iter().enumerate() {
            layouts[i].tab_rect.left = *left;
            layouts[i].tab_rect.right = *right;
        }

        // The middle one (width 200) to the end → the 3rd moves 200 to the left, and the gap is
        // [130,330).
        let offsets = slide_offsets(&layouts, 1, 2);
        assert_eq!(offsets[0], 0, "the first does not move");
        assert_eq!(
            offsets[2], -200,
            "the 3rd closes up by the width of the grabbed tab"
        );
        assert_eq!(offsets[1], 130 - 50, "the gap starts at 50+80=130");
    }

    #[test]
    fn moving_a_tab_right_pulls_the_ones_it_passed_left() {
        // Moving A to index 2 in [A,B,C,D] → [B,C,D,A]
        assert_eq!(follow_index(0, 0, 2), 2, "the grabbed tab itself");
        assert_eq!(follow_index(1, 0, 2), 0, "B");
        assert_eq!(follow_index(2, 0, 2), 1, "C");
        assert_eq!(follow_index(3, 0, 2), 3, "D does not move");
    }

    #[test]
    fn moving_a_tab_left_pushes_the_ones_it_passed_right() {
        // Moving D to index 1 in [A,B,C,D] → [A,D,B,C]
        assert_eq!(follow_index(3, 3, 1), 1, "the grabbed tab itself");
        assert_eq!(follow_index(0, 3, 1), 0, "A does not move");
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
        // The vertical direction does not move.
        assert_eq!(moved.tab_rect.top, layouts[0].tab_rect.top);
        assert_eq!(moved.tab_rect.bottom, layouts[0].tab_rect.bottom);
    }
}
