//! Turning the rotation of the mouse wheel into a scroll distance.

use windows::Win32::UI::WindowsAndMessaging::WHEEL_DELTA;

/// The value of `SPI_GETWHEELSCROLLLINES` that means "a page per notch" (`WHEEL_PAGESCROLL`, which
/// the `windows` crate does not define).
pub(crate) const WHEEL_PAGESCROLL: u32 = u32::MAX;

/// The distance, in lines, that Ctrl+wheel keeps where it is plain scrolling: Ctrl+wheel is outside
/// the Windows setting (#3417), so it neither follows it nor stops at 0. It equals the Windows
/// default.
pub(crate) const FIXED_NOTCH_LINES: i32 = 3;

/// The number of lines per notch of the wheel set in Windows ([`WHEEL_PAGESCROLL`] means a page).
/// A failed read gives the Windows default, 3.
///
/// In test builds the value is the one set with `test_support::set_wheel_lines` (default 3), so
/// the tests do not depend on the machine's setting.
pub(crate) fn wheel_lines() -> u32 {
    #[cfg(test)]
    {
        test_support::wheel_lines_override()
    }
    #[cfg(not(test))]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        };

        let mut lines: u32 = 3;
        // SAFETY: the parameter points to the u32 this action writes.
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETWHEELSCROLLLINES,
                0,
                Some(&mut lines as *mut u32 as *mut core::ffi::c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
        lines
    }
}

/// How far one notch of the wheel scrolls for the setting `lines` ([`wheel_lines`]): `lines` times
/// `line`, but never more than `page`, so a notch does not skip past a page however many lines are
/// set. [`WHEEL_PAGESCROLL`] is `page`. 0 lines (the wheel turned off) is 0, and the result is never
/// negative.
pub(crate) fn notch_distance(lines: u32, line: i32, page: i32) -> i32 {
    let distance = if lines == WHEEL_PAGESCROLL {
        page
    } else {
        (lines.min(1000) as i32 * line).min(page)
    };
    distance.max(0)
}

/// [`notch_distance`] for a line given in logical px at 96 DPI, scaled to `dpi` once for the whole
/// notch rather than per line, so that the default of 3 lines is exactly the scaled distance the
/// views always moved (`60 * dpi / 96`, not `3 * (20 * dpi / 96)`, which differs at 110%). `page`
/// is in physical px.
pub(crate) fn scaled_notch_distance(lines: u32, logical_line: i32, dpi: u32, page: i32) -> i32 {
    notch_distance(lines, logical_line * dpi as i32, page.saturating_mul(96)) / 96
}

/// The pixels for a rotation of `delta` at `notch` pixels per notch, and the rest to pass in next
/// time. A high-resolution wheel sends a notch in small parts, and without the rest parts of less
/// than a pixel would never move anything.
///
/// The division rounds down, not toward zero, so the rest is always `0..WHEEL_DELTA` — less than a
/// pixel — and the pixels moved so far are the whole rotation so far, rounded down. So a whole
/// notch moves a whole notch whatever the rest, and turns that add up to nothing move nothing, also
/// when the wheel goes back and forth (rounding toward zero took a pixel off a notch after a small
/// turn the other way, and dropping the rest there let back-and-forth turns creep, PR#3416).
///
/// As the rest is less than a pixel, it may stay when the view scrolls another way or when `notch`
/// changes.
pub(crate) fn wheel_pixels(delta: i32, notch: i32, rest: i32) -> (i32, i32) {
    let total = rest + delta * notch;
    let unit = WHEEL_DELTA as i32;
    (total.div_euclid(unit), total.rem_euclid(unit))
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::WHEEL_DELTA;
    use std::cell::Cell;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_MOUSEWHEEL};

    thread_local! {
        static WHEEL_LINES: Cell<u32> = const { Cell::new(3) };
    }

    /// The lines per notch the tests see on this thread (see [`super::wheel_lines`]).
    pub(super) fn wheel_lines_override() -> u32 {
        WHEEL_LINES.with(Cell::get)
    }

    /// Sets the lines per notch for this thread, where the tests and the windows under test live.
    pub(crate) fn set_wheel_lines(lines: u32) {
        WHEEL_LINES.with(|cell| cell.set(lines));
    }

    /// Checks that a notch moves the view by `notch` pixels, both as one message and in small
    /// parts, down and up. `position` returns the distance scrolled down; the view must have room
    /// for two notches below it.
    pub(crate) fn assert_small_rotations_add_up(
        window: HWND,
        notch: i32,
        position: impl Fn() -> i32,
    ) {
        assert_parts_add_up(notch, position, |delta| unsafe {
            SendMessageW(
                window,
                WM_MOUSEWHEEL,
                Some(WPARAM((delta as i16 as u16 as usize) << 16)),
                Some(LPARAM(0)),
            );
        });
    }

    /// The same for a view that is not reached with a message.
    pub(crate) fn assert_parts_add_up(
        notch: i32,
        position: impl Fn() -> i32,
        mut send: impl FnMut(i32),
    ) {
        assert!(notch > 0);
        // A notch down first, so that a notch up is not stopped by the top end.
        send(-(WHEEL_DELTA as i32));
        let start = position();
        for part in [WHEEL_DELTA as i32, 40, 7, 1] {
            for (sign, expected) in [(-1, start + notch), (1, start)] {
                let mut left = WHEEL_DELTA as i32;
                while left > 0 {
                    let delta = left.min(part);
                    send(sign * delta);
                    left -= delta;
                }
                assert_eq!(position(), expected, "parts of {part}, direction {sign}");
            }
        }
        // A whole notch right after a small turn the other way still goes the whole distance.
        for first in [1, -1] {
            send(first);
            let before = position();
            send(-first * WHEEL_DELTA as i32);
            assert_eq!(
                position(),
                before + first * notch,
                "a notch after a turn of {first}"
            );
            send(first * WHEEL_DELTA as i32);
            send(-first);
        }
        // Turns that add up to nothing leave the view where it was, however often they reverse.
        let before = position();
        for _ in 0..3 {
            for delta in [1, 1, -1, 1, 1, -1, -1, -1] {
                send(delta);
            }
        }
        assert_eq!(position(), before, "back and forth by nothing in total");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A notch follows the setting up to a page, and 3 lines are what the views always moved.
    #[test]
    fn notch_distance_follows_the_setting_up_to_a_page() {
        let line = 20;
        assert_eq!(notch_distance(0, line, 500), 0);
        assert_eq!(notch_distance(1, line, 500), line);
        assert_eq!(notch_distance(3, line, 500), 3 * line);
        assert_eq!(notch_distance(10, line, 500), 10 * line);
        assert_eq!(notch_distance(10, line, 150), 150);
        assert_eq!(notch_distance(1000, line, 500), 500);
        assert_eq!(notch_distance(u32::MAX - 1, line, 500), 500);
        assert_eq!(notch_distance(WHEEL_PAGESCROLL, line, 500), 500);
        assert_eq!(notch_distance(3, line, -5), 0);
        assert_eq!(notch_distance(WHEEL_PAGESCROLL, line, -5), 0);
    }

    /// The scaled distance rounds once per notch, so 3 lines of 20 px are what 60 px always was at
    /// every DPI (at 110%, rounding per line gave 63 px instead of 65 px; self-review of #3417).
    #[test]
    fn a_scaled_notch_rounds_once() {
        for dpi in [96, 105, 120, 144, 168, 192] {
            assert_eq!(
                scaled_notch_distance(3, 20, dpi, 10_000),
                60 * dpi as i32 / 96
            );
            assert_eq!(
                scaled_notch_distance(3, 16, dpi, 10_000),
                48 * dpi as i32 / 96
            );
            assert_eq!(scaled_notch_distance(10, 20, dpi, 150), 150);
            assert_eq!(scaled_notch_distance(WHEEL_PAGESCROLL, 20, dpi, 150), 150);
            assert_eq!(scaled_notch_distance(0, 20, dpi, 150), 0);
        }
    }

    /// After a small turn the other way, a whole notch is not a pixel short (review of PR#3416).
    #[test]
    fn a_whole_notch_after_a_reversal_keeps_its_distance() {
        for sign in [1, -1] {
            let (_, rest) = wheel_pixels(sign, 60, 0);
            assert_eq!(wheel_pixels(-sign * 120, 60, rest), (-sign * 60, rest));
        }
    }

    /// Turns that add up to nothing move nothing, however often they reverse (review of PR#3416).
    #[test]
    fn back_and_forth_turns_do_not_creep() {
        let (mut moved, mut rest) = (0, 0);
        for _ in 0..10 {
            for delta in [1, 1, -1, 1, 1, -1, -1, -1] {
                let (pixels, next) = wheel_pixels(delta, 60, rest);
                moved += pixels;
                rest = next;
            }
        }
        assert_eq!((moved, rest), (0, 0));
    }

    /// The rest never reaches a pixel, so it can be kept when the distance of a notch changes.
    #[test]
    fn the_rest_is_less_than_a_pixel() {
        for delta in [-250, -120, -7, -1, 0, 1, 7, 120, 250] {
            for rest in [-119, 0, 119] {
                let (pixels, next) = wheel_pixels(delta, 57, rest);
                assert_eq!(pixels * WHEEL_DELTA as i32 + next, delta * 57 + rest);
                assert!((0..WHEEL_DELTA as i32).contains(&next));
            }
        }
    }
}
