//! Horizontal scrolling of the tab bar (#1257).
//!
//! Tab width compression (#1255) bottoms out at `TAB_MIN_WIDTH`, so for a **tab count that does
//! not fit even at the minimum width** the tab strip exceeds the tab bar. This module is the means
//! of reaching the part beyond, and the scroll offset is consolidated into the single field
//! [`TabState::scroll_x`].
//!
//! # Baking the scroll offset into the layout
//!
//! `scroll_x` is incorporated into the origin at the point where
//! [`layout::recompute`](super::layout::recompute) builds the layout, and
//! [`layouts`](super::state::TabState::layouts) is **always in client coordinates**. Hit testing,
//! drag reorder (#901), exposure to assistive technology (#1222) and the + button (#679) all just
//! read `layouts`, so the scroll offset does not have to be added again on each path — a forgotten
//! addition would recur once per path, so the conversion is confined to one place.
//!
//! What lives here is the pure geometry functions that do not touch Win32, and the only entry
//! point that rewrites `scroll_x` ([`set_scroll`]).

use super::layout::scale;
use super::new_tab_button;
use super::state::{TabLayout, TabState};
use crate::presentation::constants::layout::{
    TAB_CONTROL_HEIGHT, TAB_DRAG_SCROLL_STEP, TAB_SCROLL_BUTTON_GAP, TAB_SCROLL_BUTTON_MARGIN,
    TAB_SCROLL_BUTTON_SIZE, TAB_SCROLL_WHEEL_STEP,
};
use windows::Win32::Foundation::RECT;

/// The direction in which the tab bar scrolls.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum ScrollDir {
    Left,
    Right,
}

/// The range in which tabs are shown, and the upper limit of the scroll offset for what does not
/// fit in it (#1257).
///
/// Only [`layout::recompute`](super::layout::recompute) builds it; drawing, input and assistive
/// technology read it. When nothing overflows, as before, the span from the left end of the tab
/// bar to just before the + button is the viewport as is, and [`max_scroll`](Self::max_scroll) is
/// 0.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StripGeometry {
    pub(crate) viewport_left: i32,
    pub(crate) viewport_right: i32,
    /// Not fitting even squeezed to the minimum width = the state in which chevrons are shown and
    /// the strip scrolls.
    pub(crate) overflow: bool,
    /// The upper limit of [`TabState::scroll_x`]. If 0, it cannot be moved.
    pub(crate) max_scroll: i32,
}

/// Width the left chevron does not yield to the tab strip (from the left end of the tab bar to the
/// left end of the tab strip).
pub(crate) fn reserved_left(dpi: u32) -> i32 {
    scale(TAB_SCROLL_BUTTON_MARGIN, dpi) + scale(TAB_SCROLL_BUTTON_SIZE, dpi) + gap(dpi)
}

/// Width the right chevron does not yield to the tab strip. The margin at the right end is held by
/// the reserved width of the + button (#679), so this is only the symbol and the gap.
pub(crate) fn reserved_right(dpi: u32) -> i32 {
    gap(dpi) + scale(TAB_SCROLL_BUTTON_SIZE, dpi)
}

fn gap(dpi: u32) -> i32 {
    scale(TAB_SCROLL_BUTTON_GAP, dpi)
}

/// The range in which tabs are shown while overflowing (client coordinates).
///
/// ```text
/// │[◀]  [ peephole onto the tab strip ]  [▶] [+] │
/// ```
///
/// If the tab bar is so narrow that it is filled by both chevrons and the +, a range of width 0 is
/// returned (never negative).
pub(crate) fn viewport(client_width: i32, dpi: u32) -> (i32, i32) {
    let left = reserved_left(dpi);
    let right = client_width - new_tab_button::reserved_width(dpi) - reserved_right(dpi);
    (left, right.max(left))
}

/// The rectangle of one chevron. The common derivation source for drawing and hit testing.
///
/// Build it **from the same values** as [`viewport`] (added separately, the DPI-scale rounding
/// makes them drift, and the tab strip and the symbol overlap).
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

/// Whether it can still scroll toward `dir`. A chevron that has reached the end does nothing when
/// pressed (shown disabled).
pub(crate) fn can_scroll(geometry: &StripGeometry, scroll_x: i32, dir: ScrollDir) -> bool {
    match dir {
        ScrollDir::Left => scroll_x > 0,
        ScrollDir::Right => scroll_x < geometry.max_scroll,
    }
}

/// The amount scrolled by one click of a chevron (a difference in `scroll_x`).
///
/// Scrolls to "the position where the next tab fits exactly". With a fixed width, when tab widths
/// vary one tab would always be left cut off partway at the edge.
pub(crate) fn step_delta(layouts: &[TabLayout], geometry: &StripGeometry, dir: ScrollDir) -> i32 {
    match dir {
        // Align the right end of the first tab sticking out of the right edge with the right edge
        // of the viewport.
        ScrollDir::Right => layouts
            .iter()
            .map(|l| l.tab_rect.right)
            .find(|&right| right > geometry.viewport_right)
            .map_or(0, |right| right - geometry.viewport_right),
        // Align the left end of the last tab sticking out of the left edge with the left edge of
        // the viewport.
        ScrollDir::Left => layouts
            .iter()
            .map(|l| l.tab_rect.left)
            .rfind(|&left| left < geometry.viewport_left)
            .map_or(0, |left| left - geometry.viewport_left),
    }
}

/// The scroll amount needed to bring the tab at display order `index` into the viewport (a
/// difference in `scroll_x`).
///
/// When it could stick out on either side, **the left edge takes priority** (being able to read the
/// start of the caption is a better clue). 0 if it already fits.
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

/// Computes the scroll amount (a difference in `scroll_x`) and the carry-over from the wheel
/// rotation.
///
/// A high-resolution wheel sends one notch in fine increments, so rotation short of
/// `WHEEL_DELTA` (120) is accumulated in `accum`. If it were discarded instead of accumulated, a
/// wheel that is only turned in small increments would never move. Rotating toward the user
/// (`delta` negative) scrolls to the right — matching the direction of "moving forward" in
/// vertical scrolling.
pub(crate) fn wheel_delta(wheel: i32, accum: i32, dpi: u32) -> (i32, i32) {
    let total = accum + wheel;
    let notches = total / 120;
    (
        -notches * scale(TAB_SCROLL_WHEEL_STEP, dpi),
        total - notches * 120,
    )
}

/// The direction in which the tab bar scrolls during a drag reorder (#901). `None` while the
/// pointer is inside the viewport.
///
/// The grabbed tab is clamped to the inside of the viewport
/// ([`drag::clamp_offset`](super::drag::clamp_offset)), so the state of trying to carry it past the
/// viewport = a signal of "I want to drop it further on" is turned into scrolling.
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

/// The difference for one frame of edge scrolling during a drag.
pub(crate) fn drag_step_delta(dir: ScrollDir, dpi: u32) -> i32 {
    let step = scale(TAB_DRAG_SCROLL_STEP, dpi).max(1);
    match dir {
        ScrollDir::Left => -step,
        ScrollDir::Right => step,
    }
}

/// Sets the scroll offset to `new_scroll`. **The only entry point that rewrites `scroll_x`**.
/// Returns `true` if it moved.
///
/// The layout is not rebuilt; a translation suffices (widths do not change with scrolling, so the
/// captions need not be re-measured). The move goes through
/// [`drag::offset_layout`](super::drag::offset_layout), keeping a single form in which the parts
/// of a tab do not come apart.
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

    /// A layout of `count` tabs of width `width`, lined up left-aligned from `origin`.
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

    /// The chevrons sit just outside the viewport and do not overlap the tab strip.
    #[test]
    fn the_chevrons_sit_just_outside_the_viewport() {
        for dpi in [96, 120, 144, 192] {
            let client = 800;
            let (left, right) = viewport(client, dpi);
            let back = button_rect(ScrollDir::Left, client, dpi);
            let forward = button_rect(ScrollDir::Right, client, dpi);

            assert_eq!(back.left, scale(TAB_SCROLL_BUTTON_MARGIN, dpi), "dpi={dpi}");
            assert!(back.right <= left, "dpi={dpi}: ◀ cut into the viewport");
            assert!(forward.left >= right, "dpi={dpi}: ▶ cut into the viewport");
            // To the right of the ▶ only the room for the + button (#679) remains.
            assert_eq!(
                forward.right,
                client - scale(TAB_NEW_BUTTON_MARGIN, dpi) - scale(24, dpi) - scale(2, dpi),
                "dpi={dpi}: the gap between ▶ and + drifted"
            );
        }
    }

    /// The reserved width and the viewport are derived from the same values (added separately,
    /// rounding makes them drift).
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

    /// Even at a width where the tab bar is filled by the chevrons and the +, the viewport does not
    /// invert.
    #[test]
    fn a_bar_too_narrow_for_the_chevrons_has_an_empty_viewport() {
        let (left, right) = viewport(10, 96);
        assert_eq!(left, right, "the viewport inverted");
    }

    /// One click makes the next, previously cut-off tab fit exactly.
    #[test]
    fn one_click_brings_the_next_tab_fully_into_view() {
        // Six tabs of width 100 laid out over [0,600), and the viewport is [0,250).
        let layouts = strip(6, 100, 0);
        let geo = geometry(0, 250, 350);

        // To the right: the one straddling 250 is the 3rd tab [200,300), so scroll by 50.
        assert_eq!(step_delta(&layouts, &geo, ScrollDir::Right), 50);
        // To the left: no tab is to the left of the viewport's left edge.
        assert_eq!(step_delta(&layouts, &geo, ScrollDir::Left), 0);

        // The state after scrolling by 120 (the layout shifts 120 to the left).
        let scrolled = strip(6, 100, -120);
        assert_eq!(
            step_delta(&scrolled, &geo, ScrollDir::Right),
            30,
            "[280,380)"
        );
        assert_eq!(
            step_delta(&scrolled, &geo, ScrollDir::Left),
            -20,
            "reveal the head of [-20,80), which is cut off on the left"
        );
    }

    /// A tab that fits is not moved. Whichever side it is off, it comes in with one move.
    #[test]
    fn scrolling_a_tab_into_view_moves_only_as_far_as_needed() {
        let layouts = strip(6, 100, -120);
        let geo = geometry(0, 250, 350);

        assert_eq!(
            into_view_delta(&layouts, &geo, 1),
            -20,
            "the head of [-20,80) comes out"
        );
        assert_eq!(into_view_delta(&layouts, &geo, 2), 0, "[80,180) fits");
        assert_eq!(
            into_view_delta(&layouts, &geo, 3),
            30,
            "the right of [180,280) comes out"
        );
        assert_eq!(
            into_view_delta(&layouts, &geo, 0),
            -120,
            "[-120,-20) goes to the left edge"
        );
        assert_eq!(
            into_view_delta(&layouts, &geo, 99),
            0,
            "out of range is not moved"
        );
    }

    /// A tab wider than the viewport aligns its left edge (keeping the head of the caption).
    #[test]
    fn a_tab_wider_than_the_viewport_aligns_to_its_left_edge() {
        let layouts = strip(1, 400, -50);
        let geo = geometry(0, 250, 150);
        assert_eq!(into_view_delta(&layouts, &geo, 0), -50);
    }

    /// Cannot scroll at an end = the chevron is disabled.
    #[test]
    fn the_chevrons_go_dead_at_both_ends() {
        let geo = geometry(0, 250, 350);
        assert!(!can_scroll(&geo, 0, ScrollDir::Left));
        assert!(can_scroll(&geo, 0, ScrollDir::Right));
        assert!(can_scroll(&geo, 350, ScrollDir::Left));
        assert!(!can_scroll(&geo, 350, ScrollDir::Right));
    }

    /// Rotating the wheel toward the user scrolls right. Fine rotation takes effect after being
    /// accumulated.
    #[test]
    fn a_high_resolution_wheel_accumulates_until_it_makes_a_notch() {
        let step = scale(TAB_SCROLL_WHEEL_STEP, 96);
        assert_eq!(
            wheel_delta(-120, 0, 96),
            (step, 0),
            "one notch toward the user = right"
        );
        assert_eq!(
            wheel_delta(120, 0, 96),
            (-step, 0),
            "away from the user = left"
        );

        // Three times by 40 make one notch. If discarded, it would never move.
        let (delta, accum) = wheel_delta(-40, 0, 96);
        assert_eq!((delta, accum), (0, -40));
        let (delta, accum) = wheel_delta(-40, accum, 96);
        assert_eq!((delta, accum), (0, -80));
        let (delta, accum) = wheel_delta(-40, accum, 96);
        assert_eq!((delta, accum), (step, 0));
    }

    /// The scroll step is proportional to DPI.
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

    /// During a drag, it scrolls only when trying to carry past the viewport.
    #[test]
    fn dragging_past_the_edge_starts_scrolling() {
        let geo = geometry(30, 250, 350);
        assert_eq!(drag_scroll_dir(&geo, 251), Some(ScrollDir::Right));
        assert_eq!(drag_scroll_dir(&geo, 29), Some(ScrollDir::Left));
        assert_eq!(
            drag_scroll_dir(&geo, 100),
            None,
            "no scrolling inside the viewport"
        );
        assert_eq!(
            drag_scroll_dir(&geo, 250),
            None,
            "exactly at the edge is still inside"
        );

        // Without overflow, carrying to the edge does not scroll.
        let mut roomy = geometry(0, 250, 0);
        roomy.overflow = false;
        assert_eq!(drag_scroll_dir(&roomy, 10_000), None);
    }
}
