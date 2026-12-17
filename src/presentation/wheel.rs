//! Turning the rotation of the mouse wheel into a scroll distance.

use windows::Win32::UI::WindowsAndMessaging::WHEEL_DELTA;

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
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_MOUSEWHEEL};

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
