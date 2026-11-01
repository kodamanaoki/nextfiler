//! Placement of the new-tab (+) button (#679).
//!
//! Only pure functions separated from Win32 drawing and input live here. The button is placed at
//! the right end of the tab strip (right after the last tab), but **when the tab strip exceeds the
//! window it is pinned to the right end of the tab bar**. At a tab count where it switches to
//! horizontal scrolling (#1257), the strip continues beyond the window and the position of the
//! last tab moves with the scroll offset, so following it naively would push the button off
//! screen or make it overlap the right chevron.

use super::layout::scale;
use super::scroll::StripGeometry;
use super::state::TabLayout;
use crate::presentation::constants::layout::{
    TAB_CONTROL_HEIGHT, TAB_NEW_BUTTON_GAP, TAB_NEW_BUTTON_MARGIN, TAB_NEW_BUTTON_SIZE,
};
use windows::Win32::Foundation::RECT;

/// Width at the right end of the tab bar that is not yielded to the tab strip (#1255).
///
/// Tab width compression fits the tabs into what remains after subtracting this. It is exactly
/// the boundary where the clamp in [`button_rect`] starts to take effect, so derive it **from the
/// same constants in the same order** (built separately, the DPI-scale rounding would make them
/// drift, and the clamp would occur even though the tabs were compressed).
pub(crate) fn reserved_width(dpi: u32) -> i32 {
    scale(TAB_NEW_BUTTON_GAP, dpi)
        + scale(TAB_NEW_BUTTON_SIZE, dpi)
        + scale(TAB_NEW_BUTTON_MARGIN, dpi)
}

/// The rectangle of the + button for the current tab layout. The common derivation source for
/// drawing and hit testing.
///
/// While scrolling horizontally (#1257) the last tab is ignored. The right end of the last tab
/// moves with the scroll offset, so following it would bring the button back on top of the right
/// chevron once scrolled to the end. The outside of the window is reserved for the button from the
/// start, so pinning it to the right end is enough.
pub(crate) fn rect_for(
    layouts: &[TabLayout],
    geometry: &StripGeometry,
    client_width: i32,
    dpi: u32,
) -> RECT {
    let tabs_right = if geometry.overflow {
        client_width // always force the clamp = pin to the right end of the tab bar
    } else {
        layouts.last().map_or(0, |l| l.tab_rect.right)
    };
    button_rect(tabs_right, client_width, dpi)
}

/// The rectangle of the "+" button. `tabs_right` is the right end of the last tab (0 when there
/// are no tabs), and `client_width` is the width of the tab bar.
///
/// The clamp doubles as the right-end pinning during horizontal scrolling (#1257) and as a safety
/// net for when the tab bar is not even wide enough for one button. Both drawing and hit testing
/// **prefer the + button over the tabs**, so it stays clickable even if they happen to overlap.
pub(crate) fn button_rect(tabs_right: i32, client_width: i32, dpi: u32) -> RECT {
    let size = scale(TAB_NEW_BUTTON_SIZE, dpi);
    let bar_height = scale(TAB_CONTROL_HEIGHT, dpi);

    let desired_left = tabs_right + scale(TAB_NEW_BUTTON_GAP, dpi);
    // Never place it where it sticks out of the tab bar. Stop at 0 last so it cannot go negative
    // (while the tab bar is not even one button wide, it is pushed to the left end).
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

    /// If the tab bar has room, right after the last tab.
    #[test]
    fn the_button_follows_the_last_tab() {
        let r = button_rect(300, 800, 96);
        assert_eq!(r.left, 300 + TAB_NEW_BUTTON_GAP);
        assert_eq!(r.right - r.left, TAB_NEW_BUTTON_SIZE);
    }

    /// When the tab strip exceeds the tab bar, the button stays at the right end of the tab bar
    /// (the excess is invisible, so following it naively would push the button off screen and
    /// make it unclickable).
    #[test]
    fn the_button_stays_reachable_when_the_tabs_overflow() {
        let client = 400;
        let r = button_rect(2_000, client, 96);
        assert_eq!(r.right, client - TAB_NEW_BUTTON_MARGIN);
        assert!(r.left < client, "it is inside the tab bar");
    }

    /// While scrolling horizontally (#1257) the button is pinned to the right end regardless of
    /// the position of the last tab.
    ///
    /// Scrolled to the end, the right end of the last tab comes to the right end of the window,
    /// so following it would bring the + back on top of the right chevron.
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
                "+ moved at tabs_right={tabs_right}"
            );
        }

        // When nothing overflows, it follows the last tab as before.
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

    /// Even when the tab bar is not one button wide, the rectangle does not go to a negative
    /// position.
    #[test]
    fn a_bar_narrower_than_the_button_pins_it_to_the_left() {
        let r = button_rect(0, 4, 96);
        assert_eq!(r.left, 0);
        assert_eq!(r.right - r.left, TAB_NEW_BUTTON_SIZE);
    }

    /// With no tabs at all (width 0), it appears at the left end of the tab bar.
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

    /// If [`reserved_width`] is left free the clamp does not occur, and if it is exceeded by even
    /// 1px it does (#1255).
    ///
    /// Tab width compression relies on this boundary to guarantee that "if compression works,
    /// the + does not overlap the last tab". If the reserved width is too small the clamp remains;
    /// if it is too large, even tabs that need no squeezing shrink.
    #[test]
    fn reserving_the_button_width_is_exactly_what_avoids_the_clamp() {
        for dpi in [96, 120, 144, 192] {
            let gap = scale(TAB_NEW_BUTTON_GAP, dpi);
            for client in [200, 401, 800, 1237] {
                let fits = client - reserved_width(dpi);
                assert_eq!(
                    button_rect(fits, client, dpi).left,
                    fits + gap,
                    "dpi={dpi} client={client}: clamped although the reserved width was left free"
                );
                assert!(
                    button_rect(fits + 1, client, dpi).left < fits + 1 + gap,
                    "dpi={dpi} client={client}: no clamp at 1px over = the reservation is too large"
                );
            }
        }
    }

    /// Vertically it is centered in the tab bar.
    #[test]
    fn the_button_is_vertically_centered() {
        let r = button_rect(0, 800, 96);
        assert_eq!(r.top, (TAB_CONTROL_HEIGHT - TAB_NEW_BUTTON_SIZE) / 2);
        assert_eq!(
            TAB_CONTROL_HEIGHT - r.bottom,
            r.top,
            "the top and bottom remainders are equal (the difference is even, so it divides)"
        );
    }
}
