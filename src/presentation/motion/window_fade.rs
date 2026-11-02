//! The wiring of the hover fade for custom-drawn controls that redraw the whole window (#682).
//!
//! [`HoverFade`](super::HoverFade) holds only the pure calculation, so something is needed on the
//! side that connects `SetTimer` / `KillTimer` / `InvalidateRect`. The bars (command bar, tab bar,
//! breadcrumb, DriveBar, home, pop-up menu) are all built to `InvalidateRect` the **whole window**
//! every time hover changes, so that wiring is held in this one place.
//!
//! Only the list view (`ItemListView`) does not use this. It holds a large number of rows, so
//! redrawing the whole window is expensive, and only the 2 items, entering and leaving, need a
//! partial redraw (the acceptance condition of #682).
//!
//! # The lifetime of the timer
//!
//! The timer is set only while a fade is in progress. Whether it is set is recorded only by the
//! timing state of [`FadeClock`], and no separate flag is held (if held twice they always drift,
//! leading to a forgotten stop or a double `SetTimer`). Call [`WindowHoverFade::stop`] on
//! `WM_DESTROY`.

use super::{FadeClock, HoverFade, TICK_MS, fade_enabled};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

/// Takes care of the hover fade together with the timer and redraw that advance it.
///
/// `K` is a key pointing at the hover target (a button index, a tab index, `()` for the "+
/// button", etc.). When one control has several independent hover targets (the tab body and the ×
/// button are hovered at the same time), hold one of these for each kind of target.
#[derive(Debug, Clone, Copy)]
pub struct WindowHoverFade<K: Copy + PartialEq> {
    fade: HoverFade<K>,
    clock: FadeClock,
    timer_id: usize,
}

impl<K: Copy + PartialEq> WindowHoverFade<K> {
    /// `timer_id` is a value that does not collide with other `SetTimer` calls in the same window
    /// (timer IDs are local to an HWND, so no coordination across controls is needed).
    pub const fn new(timer_id: usize) -> Self {
        Self {
            fade: HoverFade::new(),
            clock: FadeClock::new(),
            timer_id,
        }
    }

    /// Moves the hover target to `key`. `true` if a redraw is needed.
    ///
    /// `high_contrast` is the color scheme flag the control holds. With high contrast and with the
    /// system's animation-disabled setting, it does not run even one frame, drops to the end and
    /// returns to an instant switch.
    pub fn set_target(&mut self, window: HWND, key: Option<K>, high_contrast: bool) -> bool {
        if !self.fade.set_target(key) {
            return false;
        }
        // A dummy window (unit tests) cannot set a timer, so it is treated as instant.
        if window.is_invalid() || !fade_enabled(high_contrast) {
            self.fade.snap();
            self.stop(window);
        } else {
            self.arm(window);
        }
        invalidate(window);
        true
    }

    /// Called from `WM_TIMER` to advance the fade by one frame and redraw the window. Stops the
    /// timer once it has converged.
    pub fn tick(&mut self, window: HWND) {
        let dt = self.clock.elapsed_ms();
        if !self.fade.tick(dt) {
            self.stop(window);
        }
        invalidate(window);
    }

    /// The strength of hover laid on `key` (0..=1).
    pub fn alpha(&self, key: K) -> f32 {
        self.fade.alpha(key)
    }

    /// The current hover target (not including one that is exiting).
    pub fn target(&self) -> Option<K> {
        self.fade.target()
    }

    /// Returns to the state with neither hover nor fade (e.g. when the arrangement of the targets
    /// is rebuilt. If the key is an index, the same index points to a different thing before and
    /// after a reorder).
    ///
    /// The timer is left set — on the next frame [`tick`](Self::tick) sees that "it is no longer
    /// moving" and drops it by itself. It does not require a window, so it can be called from a
    /// state object that holds no handle. **The redraw is the caller's responsibility** (rebuilding
    /// the arrangement comes with a redraw anyway).
    pub fn clear(&mut self) {
        self.fade.clear();
    }

    /// Drops the timer. Always call it from `WM_DESTROY`.
    pub fn stop(&mut self, window: HWND) {
        if self.clock.is_running() {
            self.clock.stop();
            unsafe {
                let _ = KillTimer(Some(window), self.timer_id);
            }
        }
    }

    fn arm(&mut self, window: HWND) {
        if !self.fade.is_animating() {
            self.stop(window);
            return;
        }
        if self.clock.is_running() {
            return;
        }
        self.clock.start();
        unsafe {
            SetTimer(Some(window), self.timer_id, TICK_MS, None);
        }
    }
}

impl<K: Copy + PartialEq> Default for WindowHoverFade<K> {
    /// Timer ID 1 (many of the bar controls set no other timers).
    fn default() -> Self {
        Self::new(1)
    }
}

fn invalidate(window: HWND) {
    if window.is_invalid() {
        return;
    }
    unsafe {
        let _ = InvalidateRect(Some(window), None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `SetTimer` cannot be called on a dummy window (`HWND(NULL)`). So that unit tests can build
    /// only the state, in this case it does not fade and drops instantly to the end.
    #[test]
    fn a_dummy_window_settles_immediately_instead_of_arming_a_timer() {
        let mut fade: WindowHoverFade<usize> = WindowHoverFade::new(1);
        assert!(fade.set_target(HWND::default(), Some(2), false));
        assert_eq!(fade.alpha(2), 1.0);
        assert_eq!(fade.target(), Some(2));
        assert!(!fade.clock.is_running(), "no timer is set");
    }

    #[test]
    fn re_targeting_the_same_key_needs_no_repaint() {
        let mut fade: WindowHoverFade<usize> = WindowHoverFade::new(1);
        assert!(fade.set_target(HWND::default(), Some(2), false));
        assert!(!fade.set_target(HWND::default(), Some(2), false));
    }

    #[test]
    fn clear_drops_the_hover() {
        let mut fade: WindowHoverFade<usize> = WindowHoverFade::new(1);
        fade.set_target(HWND::default(), Some(2), false);
        fade.clear();
        assert_eq!(fade.target(), None);
        assert_eq!(fade.alpha(2), 0.0);
    }
}
