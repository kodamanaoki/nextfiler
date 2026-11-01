//! Computation of the tab layout (width compression is #1255, horizontal scrolling is #1257).
//!
//! These are free functions rather than methods of `TabControl`. All that `wnd_proc` can fetch
//! from `GWLP_USERDATA` is the [`TabState`], and the layout also has to be rebuilt from `WM_SIZE`,
//! where the tab bar width changes (the width affects the amount of compression).
//!
//! How widths are decided ([`shrink_cap`] / [`place`]) is split out into pure functions that do not
//! touch Win32.
//!
//! The horizontal scroll offset ([`scroll_x`](TabState::scroll_x)) is incorporated into the origin
//! of [`place`], so **[`layouts`](TabState::layouts) is always in client coordinates**. This is why
//! whoever reads the rectangles (hit testing, dragging, assistive technology, the + button) does
//! not have to be aware of the scroll offset (see [`scroll`]).

use super::state::{TabLayout, TabState};
use super::{new_tab_button, scroll};
use crate::presentation::constants::layout::{
    TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_GAP, TAB_CONTROL_HEIGHT, TAB_ICON_GAP, TAB_ICON_SIZE,
    TAB_LEFT_PADDING, TAB_MIN_WIDTH, TAB_RIGHT_PADDING,
};
use windows::Win32::Foundation::{HWND, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{GetDC, GetTextExtentPoint32W, HFONT, ReleaseDC, SelectObject};

/// Converts logical pixels at 96dpi to real pixels. The whole tab bar uses this one function.
pub(crate) fn scale(px: i32, dpi: u32) -> i32 {
    px * dpi as i32 / 96
}

/// Width one tab occupies apart from the caption (left and right padding, icon, the × and its
/// gap).
///
/// [`TAB_MIN_WIDTH`] must exceed this. If it is below, the text rectangle of a compressed tab
/// inverts, and the icon and the × overlap as well.
fn chrome_width(dpi: u32) -> i32 {
    scale(TAB_LEFT_PADDING, dpi)
        + scale(TAB_ICON_SIZE, dpi)
        + scale(TAB_ICON_GAP, dpi)
        + scale(TAB_CLOSE_GAP, dpi)
        + scale(TAB_CLOSE_BUTTON_SIZE, dpi)
        + scale(TAB_RIGHT_PADDING, dpi)
}

/// Rebuilds the rectangles of all tabs. **Always call this when the tab count, a caption, the DPI
/// or the tab bar width changes.**
///
/// The scroll offset (#1257) is only re-clamped to its upper limit; it does not follow the
/// selected tab. If it followed here, the manually scrolled position would be rolled back every
/// time a background listing rewrites a caption. Following is done by the paths where the
/// selection changes (`set_current_sel` / `select_tab`) through
/// [`scroll_into_view`](super::TabControl::scroll_into_view).
pub(crate) fn recompute(state: &mut TabState, hwnd: HWND) {
    let (dpi, font) = (state.dpi, state.font);
    let min_w = scale(TAB_MIN_WIDTH, dpi);
    let chrome = chrome_width(dpi);

    let natural: Vec<i32> = state
        .items
        .iter()
        .map(|item| (chrome + measure_text_width(hwnd, font, dpi, &item.caption)).max(min_w))
        .collect();

    // What the tabs can use is what remains after excluding the place of the + button (#679). If
    // they fit in here, the right-end clamp of the button does not occur and it does not overlap
    // the last tab.
    let available = (state.client_width - new_tab_button::reserved_width(dpi)).max(0);
    let cap = shrink_cap(&natural, available, min_w);
    let strip_width = capped_total(&natural, cap).min(i32::MAX as i64) as i32;

    // Not fitting even when squeezed to the minimum width = switch to horizontal scrolling
    // (#1257). The window narrows by the two chevrons, but `cap` stays pinned at its lower limit
    // here too, so no re-measuring is needed.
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
    // Drop from the scroll offset what a smaller tab count or a wider tab bar no longer needs (it
    // returns to 0 once the overflow is resolved).
    state.scroll_x = state.scroll_x.clamp(0, state.geometry.max_scroll);
    state.layouts = place(
        &natural,
        cap,
        dpi,
        state.geometry.viewport_left - state.scroll_x,
    );
}

/// The upper limit of the tab width needed to fit the sequence of natural widths `natural` into
/// `available` (#1255).
///
/// Returns the largest `cap` that satisfies `Σ min(natural_i, cap) <= available`. **Short tabs
/// keep their natural width; only long tabs are squeezed down to `cap`**. With a uniform
/// proportional shrink, even short tabs that already fit would shrink needlessly and their
/// captions would vanish.
///
/// The lower limit is `min_w` (squeezing further would crush the icon and the ×). For a tab count
/// that does not fit even with everything at `min_w`, it returns `min_w` and the tab strip exceeds
/// the window — what lies beyond is reached by horizontal scrolling (#1257).
fn shrink_cap(natural: &[i32], available: i32, min_w: i32) -> i32 {
    let widest = natural.iter().copied().max().unwrap_or(min_w);
    if capped_total(natural, widest) <= available as i64 {
        return widest; // no compression needed
    }
    // `capped_total` is monotonically non-decreasing in `cap`, so binary search works. `min_w` is
    // always taken as the lower limit even if it does not fit (`lo` is always a candidate answer).
    let (mut lo, mut hi) = (min_w, widest);
    while lo < hi {
        // Round up (to keep `lo` a candidate answer, `mid` must always be greater than `lo`).
        let mid = lo + (hi - lo + 1) / 2;
        if capped_total(natural, mid) <= available as i64 {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// Total width of the tab strip when the tab width is capped at `cap`.
fn capped_total(natural: &[i32], cap: i32) -> i64 {
    natural.iter().map(|&w| w.min(cap) as i64).sum()
}

/// Lines up the tabs with decided widths from `origin_x`, left-aligned, and builds the rectangle
/// of each part.
///
/// ```text
/// [left_pad][icon(16px)][icon_gap][  text  ][close_gap][×(16px)][right_pad]
/// ```
///
/// `origin_x` is "left edge of the window − scroll offset" (#1257). By applying it just once here,
/// every later path can treat the rectangles as plain client coordinates.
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

        // Icon rectangle (vertically centered)
        let icon_top = (tab_h - icon_size) / 2;
        let icon_rect = RECT {
            left: tab_rect.left + left_pad,
            top: icon_top,
            right: tab_rect.left + left_pad + icon_size,
            bottom: icon_top + icon_size,
        };

        // × button rectangle (vertically centered)
        let btn_top = (tab_h - close_size) / 2;
        let close_btn_rect = RECT {
            left: tab_rect.right - right_pad - close_size,
            top: btn_top,
            right: tab_rect.right - right_pad,
            bottom: btn_top + close_size,
        };

        // Text rectangle (right edge of the icon + icon_gap to left edge of the × button -
        // close_gap). It does not collapse under compression because `TAB_MIN_WIDTH` exceeds
        // `chrome_width`.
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

/// Measures the pixel width of the caption string.
/// When no font is set, returns an approximation: the character count × 8px (at 96dpi), scaled
/// by DPI.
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

    /// If the tab bar has room, no tab shrinks.
    #[test]
    fn tabs_keep_their_natural_width_when_the_bar_has_room() {
        let natural = [100, 200, 60];
        assert_eq!(shrink_cap(&natural, 1_000, 60), 200);
        let widths = widths_of(&place(&natural, shrink_cap(&natural, 1_000, 60), 96, 0));
        assert_eq!(widths, natural);
    }

    /// On overflow, squeeze until it fits in the tab bar.
    #[test]
    fn tabs_shrink_until_the_strip_fits() {
        let natural = [200, 200, 200];
        let available = 300;
        let cap = shrink_cap(&natural, available, 60);
        assert_eq!(cap, 100);
        assert_eq!(capped_total(&natural, cap), available as i64);
    }

    /// Only tabs above the limit get squeezed. Short tabs that already fit keep their natural width
    /// (with a uniform proportional shrink, even the captions of short tabs would vanish).
    #[test]
    fn only_the_wide_tabs_give_up_width() {
        // Two short ones at 70 and two wide ones at 300. available=540 → 70*2 + cap*2 = 540 →
        // cap=200.
        let natural = [70, 300, 70, 300];
        let cap = shrink_cap(&natural, 540, 60);
        assert_eq!(cap, 200);
        assert_eq!(
            widths_of(&place(&natural, cap, 96, 0)),
            vec![70, 200, 70, 200]
        );
    }

    /// The cap is "the largest that fits". It stops at the boundary where 1px more would overflow.
    #[test]
    fn the_cap_is_the_widest_one_that_still_fits() {
        let natural = [200, 200, 200];
        for available in [299, 300, 301] {
            let cap = shrink_cap(&natural, available, 60);
            assert!(
                capped_total(&natural, cap) <= available as i64,
                "overflowed at available={available}"
            );
            assert!(
                capped_total(&natural, cap + 1) > available as i64,
                "can still be widened at available={available}"
            );
        }
    }

    /// Never squeezed below the minimum width (the icon and the × would be crushed). For a tab
    /// count that does not fit, the tab strip stays beyond the window, and what lies beyond is
    /// reached by horizontal scrolling (#1257).
    #[test]
    fn the_cap_never_goes_below_the_minimum_width() {
        let natural = [100; 10];
        let cap = shrink_cap(&natural, 200, 60);
        assert_eq!(cap, 60);
        let layouts = place(&natural, cap, 96, 0);
        assert_eq!(
            layouts.last().unwrap().tab_rect.right,
            600,
            "stays beyond the window"
        );
    }

    /// The scroll offset is incorporated into the origin, and every part of a tab moves together
    /// (#1257).
    ///
    /// It is applied just once here, so whoever reads the rectangles can treat them as plain
    /// client coordinates.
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
            // The vertical direction does not move.
            assert_eq!(s.tab_rect.top, b.tab_rect.top);
            assert_eq!(s.icon_rect.bottom, b.icon_rect.bottom);
        }
        // The first tab goes out to the left of the window (i.e. what was scrolled to is visible).
        assert!(scrolled[0].tab_rect.right < 0);
    }

    /// Even with a tab bar width of 0 (before the first `WM_SIZE`), tabs line up at the minimum
    /// width.
    #[test]
    fn a_zero_width_bar_still_lays_tabs_out_at_the_minimum() {
        let natural = [100, 100];
        assert_eq!(shrink_cap(&natural, 0, 60), 60);
        assert_eq!(widths_of(&place(&natural, 60, 96, 0)), vec![60, 60]);
    }

    /// With no tabs at all, nothing is laid out (the path where `max()` is `None`).
    #[test]
    fn an_empty_strip_is_laid_out_without_panicking() {
        assert_eq!(shrink_cap(&[], 0, 60), 60);
        assert!(place(&[], 60, 96, 0).is_empty());
    }

    /// Even after compression the tabs line up left-aligned with no gaps.
    #[test]
    fn shrunken_tabs_stay_adjacent() {
        let natural = [200, 300, 90];
        let layouts = place(&natural, shrink_cap(&natural, 400, 60), 96, 0);
        assert_eq!(layouts[0].tab_rect.left, 0);
        for pair in layouts.windows(2) {
            assert_eq!(pair[1].tab_rect.left, pair[0].tab_rect.right);
        }
    }

    /// Even squeezed to the minimum width, the icon, the × and the text do not collapse
    /// (acceptance condition, #1255).
    ///
    /// It also verifies that `TAB_MIN_WIDTH` exceeds `chrome_width`. The rounding of fractions
    /// differs per DPI, so check with the scales actually used.
    #[test]
    fn the_minimum_width_keeps_room_for_the_icon_and_the_close_button() {
        for dpi in [96, 120, 144, 168, 192, 240, 288] {
            let min_w = scale(TAB_MIN_WIDTH, dpi);
            let l = &place(&[min_w], min_w, dpi, 0)[0];
            assert_eq!(
                l.icon_rect.right - l.icon_rect.left,
                scale(TAB_ICON_SIZE, dpi),
                "dpi={dpi}: the icon got thinner"
            );
            assert_eq!(
                l.close_btn_rect.right - l.close_btn_rect.left,
                scale(TAB_CLOSE_BUTTON_SIZE, dpi),
                "dpi={dpi}: the × got thinner"
            );
            assert!(
                l.text_rect.left < l.text_rect.right,
                "dpi={dpi}: the text rectangle inverted"
            );
            assert!(
                l.icon_rect.right <= l.text_rect.left && l.text_rect.right <= l.close_btn_rect.left,
                "dpi={dpi}: the icon, text and × overlapped"
            );
        }
    }

    /// If compression has taken effect, the + button (#679) appears right after the last tab = the
    /// right-end clamp does not occur.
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
        assert!(
            tabs_right <= available,
            "the tab strip exceeded the usable width"
        );
        let plus = new_tab_button::button_rect(tabs_right, client_width, dpi);
        assert!(plus.left >= tabs_right, "the + overlapped the last tab");
        assert!(plus.right <= client_width, "the + went outside the tab bar");
    }

    /// How widths are decided is similar under DPI (input at the same scale gives output at the
    /// same scale).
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
