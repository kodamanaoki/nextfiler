//! Turning the rotation of the mouse wheel into a scroll distance.

use windows::Win32::UI::WindowsAndMessaging::WHEEL_DELTA;

/// The pixels for a rotation of `delta` at `notch` pixels per notch, and the rest to pass in next
/// time. A high-resolution wheel sends a notch in small parts, and without the rest parts of less
/// than a pixel would never move anything.
///
/// The rest is always less than a pixel, so it may stay when the view scrolls another way or when
/// `notch` changes. It is dropped when the wheel turns the other way: the division rounds toward
/// zero, so a rest of the other sign would take a pixel off a whole notch (60 px became 59).
pub(crate) fn wheel_pixels(delta: i32, notch: i32, rest: i32) -> (i32, i32) {
    let rest = if rest.signum() * delta.signum() < 0 {
        0
    } else {
        rest
    };
    let total = rest + delta * notch;
    let pixels = total / WHEEL_DELTA as i32;
    (pixels, total - pixels * WHEEL_DELTA as i32)
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::WHEEL_DELTA;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_MOUSEWHEEL};

    /// Checks that a notch moves the view by `notch` pixels, both as one message and in small
    /// parts, down and up. `position` returns the distance scrolled down; the view must have room
    /// for a notch below it.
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
        for (first, expected) in [(1, start + notch), (-1, start)] {
            send(first);
            send(-first * WHEEL_DELTA as i32);
            assert_eq!(position(), expected, "a notch after a turn of {first}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// After a small turn the other way, a whole notch is not a pixel short (review of PR#3416).
    #[test]
    fn a_whole_notch_after_a_reversal_keeps_its_distance() {
        for sign in [1, -1] {
            let (pixels, rest) = wheel_pixels(sign, 60, 0);
            assert_eq!((pixels, rest), (0, sign * 60));
            assert_eq!(wheel_pixels(-sign * 120, 60, rest), (-sign * 60, 0));
        }
    }

    /// The rest never reaches a pixel, so it can be kept when the distance of a notch changes.
    #[test]
    fn the_rest_is_less_than_a_pixel() {
        for delta in [-250, -120, -7, -1, 0, 1, 7, 120, 250] {
            for rest in [-119, 0, 119] {
                let (pixels, next) = wheel_pixels(delta, 57, rest);
                let kept = if rest * delta < 0 { 0 } else { rest };
                assert_eq!(pixels * WHEEL_DELTA as i32 + next, delta * 57 + kept);
                assert!(next.abs() < WHEEL_DELTA as i32);
            }
        }
    }
}
