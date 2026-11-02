//! Fluent motion (#682). Connects state changes such as hover with a short fade rather than an
//! instant switch.
//!
//! Win11's Fluent defines a specific duration and easing for state changes. Only those reference
//! values and the "progress calculation", cut off from Win32, are placed here. This module itself
//! touches neither an HDC nor an HWND (= its behavior can be pinned down by unit tests). The
//! wiring of the timer and the redraw is held by [`window_fade`] (the common wiring for bars that
//! redraw the whole window) and by the individual implementation of the list view, which needs
//! partial redraw.
//!
//! # Why interpolate colors (rather than alpha compositing)
//!
//! [`ColorTokens`](crate::presentation::theme::ColorTokens) is designed so that "GDI is expensive
//! at translucent compositing, so translucent tokens are pre-composited onto an opaque base at
//! creation and held as a [`COLORREF`]". The fade is aligned with this too, and paints with an
//! **opaque color** interpolated from the background color to the hover color by [`lerp_color`].
//! This is enough for surfaces with an opaque background (the list, tabs, breadcrumb, DriveBar,
//! home, pop-up menu).
//!
//! The exception is the command bar: on the Mica band (#822) the background is not painted and
//! the glass shows through, so there is no "background color to serve as the start of the
//! interpolation". Only there is alpha applied with GDI+'s ARGB fill
//! ([`AaCanvas::fill_round_rect_alpha`](crate::presentation::gdiplus::AaCanvas::fill_round_rect_alpha)).
//!
//! # Disabling (accessibility)
//!
//! - If `SPI_GETCLIENTAREAANIMATION` is false ("Show animations in Windows" off / "Reduce visual
//!   effects"), every fade is omitted and it returns to an instant switch. The value is held in
//!   only one place, [`animations_enabled`], and is updated by [`refresh_from_system`] from
//!   `WM_SETTINGCHANGE`.
//! - It is likewise omitted by the app setting `[theme] animations = "off"` (#1421). This is an
//!   escape hatch for when you want to stop only the app without changing the OS setting, and is
//!   fed in from [`set_app_animations`]. The two are independent copies, and
//!   [`animations_enabled`] returns their logical AND.
//! - It is omitted in high contrast (#905) too. HC hover is expressed not by a "surface" but by a
//!   1px border, so interpolating the border's color does not become a fade; instead of appearing
//!   faintly, only a **border of a different color** appears. The decision is
//!   [`fade_enabled`].

pub mod window_fade;

pub use window_fade::WindowHoverFade;

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Instant;
use windows::Win32::Foundation::COLORREF;

// ============================================================
// Time and easing (Fluent reference values)
// ============================================================

/// Immediate feedback such as hover.
pub const CONTROL_FASTER_MS: u32 = 83;

/// State transition of a control.
pub const CONTROL_FAST_MS: u32 = 167;

/// Opening/closing and entrance of a panel. A flyout / menu slide-in is outside the scope of #682,
/// so there is no subscriber at present, but the 3 reference values are Fluent's durations
/// themselves, so they are placed without leaving any out.
pub const CONTROL_NORMAL_MS: u32 = 250;

/// The time until hover appears.
pub const HOVER_IN_MS: u32 = CONTROL_FAST_MS;

/// The time until hover disappears.
///
/// Made shorter than the entrance. When the list is crossed quickly, the rows passed leave one
/// after another, so with the same 167ms as the entrance a trail of lingering remnants would
/// follow behind the cursor. It also fits Fluent's "make the exit short with accelerate".
pub const HOVER_OUT_MS: u32 = CONTROL_FASTER_MS;

/// The frame-stepping interval during a fade (ms). `WM_TIMER` is coalesced, so the actual interval
/// can be longer than this. So that the duration does not stretch, always derive the amount of
/// progress from the actual elapsed time measured by [`FadeClock`].
pub const TICK_MS: u32 = 16;

/// A cubic Bézier easing curve. The same convention as CSS's `cubic-bezier(x1, y1, x2, y2)`, with
/// the endpoints fixed at (0,0) and (1,1).
#[derive(Debug, Clone, Copy)]
pub struct CubicBezier {
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
}

impl CubicBezier {
    pub const fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        Self { x1, y1, x2, y2 }
    }

    /// The output (0..=1) for progress `p` (0..=1, the time axis).
    ///
    /// A Bézier is an expression in the parameter `t`, so solve `x(t) = p` and then return `y(t)`.
    /// The x of the control points lies within 0..=1 and `x(t)` is monotonically non-decreasing, so
    /// bisection solves it reliably (unlike Newton's method, it does not break at a point where the
    /// derivative is 0 — `decelerate` has x'(t)=0 at t=0).
    pub fn eval(&self, p: f32) -> f32 {
        let p = p.clamp(0.0, 1.0);
        if p <= 0.0 {
            return 0.0;
        }
        if p >= 1.0 {
            return 1.0;
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        // 24 iterations give a width of 2^-24 (≒6e-8). Enough for the resolution of f32.
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            if axis(mid, self.x1, self.x2) < p {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        axis(0.5 * (lo + hi), self.y1, self.y2)
    }
}

/// One axis of a cubic Bézier with the endpoints fixed at 0 and 1: `3(1-t)²t·p1 + 3(1-t)t²·p2 +
/// t³`.
fn axis(t: f32, p1: f32, p2: f32) -> f32 {
    let u = 1.0 - t;
    3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
}

/// Entrance (decelerate): starts fast and settles slowly.
pub const DECELERATE: CubicBezier = CubicBezier::new(0.0, 0.0, 0.0, 1.0);

/// Exit (accelerate): starts slowly and leaves fast.
pub const ACCELERATE: CubicBezier = CubicBezier::new(1.0, 0.0, 1.0, 1.0);

// ============================================================
// Color interpolation
// ============================================================

/// Linearly interpolates `from` → `to` per channel. `t` is 0..=1 (clamped outside the range).
///
/// The tokens are opaque colors, so `lerp_color(bg, hover_bg, t)` matches "the color of laying
/// hover_bg over bg with alpha t" (because hover_bg itself is already pre-composited onto bg).
pub fn lerp_color(from: COLORREF, to: COLORREF, t: f32) -> COLORREF {
    let t = t.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let a = ((from.0 >> shift) & 0xFF) as f32;
        let b = ((to.0 >> shift) & 0xFF) as f32;
        (a + (b - a) * t).round().clamp(0.0, 255.0) as u32
    };
    COLORREF(channel(0) | (channel(8) << 8) | (channel(16) << 16))
}

// ============================================================
// The fade state of hover
// ============================================================

/// One fade. Holds the state "advanced from the current strength `from` to `to`, up to `progress`
/// of the duration".
///
/// The point is that it holds the **strength at the start**, not the progress. When the cursor
/// leaves during an entrance (or the reverse), the curve swaps between decelerate ⇄ accelerate, so
/// in a design that carries only the linear progress around and applies the easing at draw time,
/// the same progress maps to a different strength at the moment of the switch and the **strength
/// jumps**. If the start is held, it can always continue from the current look (the same
/// convention as interrupting a CSS transition).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Track<K> {
    key: K,
    /// The strength at the time this direction was started (0..=1).
    from: f32,
    /// The destination strength. 1.0 for an entrance, 0.0 for an exit.
    to: f32,
    /// How far it has progressed relative to the duration (0..=1).
    progress: f32,
}

impl<K: Copy + PartialEq> Track<K> {
    /// The current strength. Applies the easing for the direction.
    fn alpha(&self) -> f32 {
        let curve = if self.to > self.from {
            DECELERATE
        } else {
            ACCELERATE
        };
        self.from + (self.to - self.from) * curve.eval(self.progress)
    }

    /// The actual duration (ms). Proportional to the distance it moves. If the full 167ms were
    /// spent when returning to a row that had reached a strength of 0.9, it would keep filling an
    /// almost unchanged difference at length and feel sluggish.
    fn duration_ms(&self, base_ms: u32) -> f32 {
        (base_ms as f32 * (self.to - self.from).abs()).max(1.0)
    }

    fn advance(&mut self, dt_ms: f32, base_ms: u32) {
        self.progress = (self.progress + dt_ms / self.duration_ms(base_ms)).min(1.0);
    }

    fn done(&self) -> bool {
        self.progress >= 1.0
    }
}

/// The fade state that tracks one hover entrance and one exit.
///
/// `K` is a key pointing at "what is hovered" (a row index, a button index, `()`, etc.).
///
/// **At most 2 items move at the same time.** When a third target comes, the one that is exiting is
/// cut off (= that key immediately returns to no hover). This is to satisfy, by the type, the
/// acceptance condition that even when the list is crossed at high speed, the animation targets
/// are only the two rows, entering and leaving.
#[derive(Debug, Clone, Copy)]
pub struct HoverFade<K: Copy + PartialEq> {
    incoming: Option<Track<K>>,
    outgoing: Option<Track<K>>,
}

impl<K: Copy + PartialEq> Default for HoverFade<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy + PartialEq> HoverFade<K> {
    /// The initial state with neither hover nor fade.
    pub const fn new() -> Self {
        Self {
            incoming: None,
            outgoing: None,
        }
    }

    /// Moves the hover target to `key`. `false` if nothing changes (the caller needs neither a
    /// redraw nor a timer).
    ///
    /// For a key that is either entering or exiting, the strength currently shown is taken as the
    /// start and only the direction is changed. If it were counted again from 0, it would flicker
    /// when the cursor jitters at a row boundary.
    pub fn set_target(&mut self, key: Option<K>) -> bool {
        if self.incoming.map(|t| t.key) == key {
            return false;
        }
        // Send the previous target to the exit. The one that was already exiting is cut off (at
        // most 2 items move at the same time).
        let leaving = self.incoming.take().map(|t| Track {
            from: t.alpha(),
            to: 0.0,
            progress: 0.0,
            ..t
        });
        let stale = std::mem::replace(&mut self.outgoing, leaving);
        if let Some(k) = key {
            // If it comes back to the key that was exiting, enter again from that strength.
            let from = stale.filter(|s| s.key == k).map_or(0.0, |s| s.alpha());
            self.incoming = Some(Track {
                key: k,
                from,
                to: 1.0,
                progress: 0.0,
            });
        }
        true
    }

    /// Advances by the elapsed `dt_ms`. `true` if still moving (= keep the timer).
    pub fn tick(&mut self, dt_ms: u32) -> bool {
        let dt = dt_ms as f32;
        if let Some(track) = &mut self.incoming {
            track.advance(dt, HOVER_IN_MS);
        }
        if let Some(track) = &mut self.outgoing {
            track.advance(dt, HOVER_OUT_MS);
            if track.done() {
                self.outgoing = None;
            }
        }
        self.is_animating()
    }

    /// Skips the fade and drops to the end (when animations are disabled, in high contrast, and
    /// when the model is replaced).
    pub fn snap(&mut self) {
        if let Some(track) = &mut self.incoming {
            track.progress = 1.0;
        }
        self.outgoing = None;
    }

    /// Returns to the state with neither hover nor fade.
    pub fn clear(&mut self) {
        self.incoming = None;
        self.outgoing = None;
    }

    /// Whether it is in progress. If `false`, the timer may be stopped.
    pub fn is_animating(&self) -> bool {
        self.outgoing.is_some() || self.incoming.is_some_and(|t| !t.done())
    }

    /// The current hover target (not including one that is exiting).
    pub fn target(&self) -> Option<K> {
        self.incoming.map(|t| t.key)
    }

    /// The keys involved in drawing/redrawing (entering and exiting). Used by callers that redraw
    /// partially.
    pub fn keys(&self) -> [Option<K>; 2] {
        [self.incoming.map(|t| t.key), self.outgoing.map(|t| t.key)]
    }

    /// The strength of hover to lay on `key` (0..=1). The value after applying the easing. A key
    /// that is not tracked gets 0.
    pub fn alpha(&self, key: K) -> f32 {
        self.incoming
            .filter(|t| t.key == key)
            .or(self.outgoing.filter(|t| t.key == key))
            .map_or(0.0, |t| t.alpha())
    }
}

/// A frame-stepping clock that measures the actual elapsed time with [`Instant`]. The interval of
/// `WM_TIMER` does not arrive as requested, so always take the amount of progress from here
/// (counting a fixed 16ms would stretch the duration).
#[derive(Debug, Clone, Copy, Default)]
pub struct FadeClock {
    last: Option<Instant>,
}

impl FadeClock {
    /// The initial state, not timing.
    pub const fn new() -> Self {
        Self { last: None }
    }

    /// Starts/restarts timing (call when setting the timer).
    pub fn start(&mut self) {
        self.last = Some(Instant::now());
    }

    /// The time elapsed since last time (ms). If not started, it is treated as one frame.
    pub fn elapsed_ms(&mut self) -> u32 {
        let now = Instant::now();
        let dt = match self.last {
            Some(last) => now.duration_since(last).as_millis().min(u32::MAX as u128) as u32,
            None => TICK_MS,
        };
        self.last = Some(now);
        dt.max(1)
    }

    /// Stops timing (call when dropping the timer).
    pub fn stop(&mut self) {
        self.last = None;
    }

    /// Whether it is timing. A marker so that the caller does not issue `SetTimer` / `KillTimer`
    /// twice (if the presence of the timer were held in a separate flag, it would drift from this).
    pub fn is_running(&self) -> bool {
        self.last.is_some()
    }
}

// ============================================================
// System setting (SPI_GETCLIENTAREAANIMATION)
// ============================================================

const ANIM_OFF: u8 = 0;
const ANIM_ON: u8 = 1;
const ANIM_UNKNOWN: u8 = 2;

/// A copy of the system setting. There are many readers (every control looks at it on each
/// hover), so it is held in only one place here instead of calling `SystemParametersInfo` every
/// time. The only writers are [`refresh_from_system`] and the first read.
static ANIMATIONS: AtomicU8 = AtomicU8::new(ANIM_UNKNOWN);

/// A copy of the app setting (`[theme] animations`, #1421). The default is enabled = follows the
/// system setting.
///
/// Held in a **variable separate** from the system side. If they were folded into one,
/// [`refresh_from_system`] on `WM_SETTINGCHANGE` would overwrite the app setting, and with a mere
/// change of the OS accent "the animation that was supposed to be off comes back". The only writer
/// is [`set_app_animations`].
static APP_ANIMATIONS: AtomicBool = AtomicBool::new(true);

/// Whether animations may run. **The logical AND of the system setting and the app setting.**
///
/// The system value is queried only the first time, and after that the copy updated on
/// `WM_SETTINGCHANGE` is returned. The app value is `[theme] animations` (#1421), which
/// `LayoutController::apply_theme_all` feeds in with [`set_app_animations`].
pub fn animations_enabled() -> bool {
    APP_ANIMATIONS.load(Ordering::Relaxed) && system_animations_enabled()
}

/// The current value of the system setting (`SPI_GETCLIENTAREAANIMATION`).
fn system_animations_enabled() -> bool {
    match ANIMATIONS.load(Ordering::Relaxed) {
        ANIM_OFF => false,
        ANIM_ON => true,
        _ => {
            let value = query_system();
            store(value);
            value
        }
    }
}

/// Feeds in the app setting (`[theme] animations`, #1421). Returns `true` **only when it
/// changed**.
///
/// It has a return value because, among the subscribers, only the tab spinner (#679) needs the
/// timer to be set again. The caller (`LayoutController::apply_theme_all`) passes through here on
/// every theme re-application, so if it were handed out even when nothing changed, the spinner's
/// timer would be dropped and set again on every DPI change or accent change.
pub fn set_app_animations(enabled: bool) -> bool {
    APP_ANIMATIONS.swap(enabled, Ordering::Relaxed) != enabled
}

/// Queries the system again and updates the copy.
/// Called from `WM_SETTINGCHANGE(SPI_SETCLIENTAREAANIMATION)`.
pub fn refresh_from_system() {
    store(query_system());
}

fn store(value: bool) {
    ANIMATIONS.store(if value { ANIM_ON } else { ANIM_OFF }, Ordering::Relaxed);
}

/// If obtaining it fails, fall to the enabled side — the default is enabled, so that side is less
/// likely to disappoint.
fn query_system() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut enabled = windows::core::BOOL::from(true);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut _ as *mut std::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || enabled.as_bool()
}

/// Whether hover may be faded. In high contrast (#905) hover is expressed by a 1px border, so
/// color interpolation does not become a fade = always fall to an instant switch.
pub fn fade_enabled(high_contrast: bool) -> bool {
    !high_contrast && animations_enabled()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------- Easing ----------

    #[test]
    fn easing_curves_pin_both_ends() {
        for curve in [DECELERATE, ACCELERATE] {
            assert_eq!(curve.eval(0.0), 0.0);
            assert_eq!(curve.eval(1.0), 1.0);
            // Out-of-range values are clamped (when the actual elapsed time exceeds the duration).
            assert_eq!(curve.eval(-0.5), 0.0);
            assert_eq!(curve.eval(1.5), 1.0);
        }
    }

    #[test]
    fn easing_curves_are_monotonic() {
        for curve in [DECELERATE, ACCELERATE] {
            let mut previous = 0.0;
            for step in 0..=100 {
                let value = curve.eval(step as f32 / 100.0);
                assert!(
                    value >= previous - 1e-5,
                    "curve went backwards at {step}: {previous} -> {value}"
                );
                previous = value;
            }
        }
    }

    #[test]
    fn decelerate_matches_the_closed_form() {
        // cubic-bezier(0,0,0,1) has x(t) = t³, so t = p^(1/3) and y(t) = 3(1-t)t² + t³.
        // The generic evaluator itself is cross-checked by the numeric solution (bisection)
        // matching the analytic one.
        for step in 0..=20 {
            let p = step as f32 / 20.0;
            let t = p.powf(1.0 / 3.0);
            let expected = 3.0 * (1.0 - t) * t * t + t * t * t;
            let actual = DECELERATE.eval(p);
            assert!(
                (actual - expected).abs() < 1e-3,
                "p={p}: expected {expected}, got {actual}"
            );
        }
    }

    #[test]
    fn decelerate_leads_and_accelerate_lags_the_linear_ramp() {
        // An entrance starts fast and settles slowly (= always above linear), and an exit is the
        // opposite.
        for step in 1..20 {
            let p = step as f32 / 20.0;
            assert!(DECELERATE.eval(p) > p, "decelerate should lead at {p}");
            assert!(ACCELERATE.eval(p) < p, "accelerate should lag at {p}");
        }
    }

    // ---------- Color interpolation ----------

    #[test]
    fn lerp_color_pins_both_ends() {
        let from = COLORREF(0x00102030);
        let to = COLORREF(0x00A0B0C0);
        assert_eq!(lerp_color(from, to, 0.0), from);
        assert_eq!(lerp_color(from, to, 1.0), to);
        // Out-of-range values are clamped too (the color does not jump even if the progress
        // slightly exceeds 1).
        assert_eq!(lerp_color(from, to, -1.0), from);
        assert_eq!(lerp_color(from, to, 2.0), to);
    }

    #[test]
    fn lerp_color_blends_each_channel_independently() {
        // COLORREF is 0x00BBGGRR. If only R is moved, only R changes.
        let mixed = lerp_color(COLORREF(0x00000000), COLORREF(0x000000FF), 0.5);
        assert_eq!(mixed, COLORREF(0x00000080));
        let mixed = lerp_color(COLORREF(0x00000000), COLORREF(0x00FF0000), 0.5);
        assert_eq!(mixed, COLORREF(0x00800000));
        // All 3 channels at once.
        let mixed = lerp_color(COLORREF(0x00000000), COLORREF(0x00FFFFFF), 0.5);
        assert_eq!(mixed, COLORREF(0x00808080));
    }

    // ---------- HoverFade ----------

    #[test]
    fn entering_reports_a_change_and_re_entering_does_not() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        assert!(fade.set_target(Some(3)));
        assert!(!fade.set_target(Some(3)));
        assert_eq!(fade.target(), Some(3));
    }

    #[test]
    fn hover_rises_over_the_entrance_duration_and_then_settles() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        assert_eq!(fade.alpha(1), 0.0);
        assert!(fade.tick(HOVER_IN_MS / 2));
        let midway = fade.alpha(1);
        assert!(
            midway > 0.0 && midway < 1.0,
            "expected a partial hover, got {midway}"
        );
        assert!(!fade.tick(HOVER_IN_MS));
        assert_eq!(fade.alpha(1), 1.0);
        assert!(!fade.is_animating());
    }

    #[test]
    fn leaving_fades_the_previous_key_out_while_the_new_one_rises() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.tick(HOVER_IN_MS);
        fade.set_target(Some(2));
        assert_eq!(
            fade.alpha(1),
            1.0,
            "an exit is still at full strength at the moment it starts"
        );
        assert_eq!(fade.alpha(2), 0.0);
        fade.tick(HOVER_OUT_MS / 2);
        assert!(fade.alpha(1) < 1.0 && fade.alpha(1) > 0.0);
        assert!(fade.alpha(2) > 0.0);
        // It disappears once the exit's duration has passed.
        fade.tick(HOVER_OUT_MS);
        assert_eq!(fade.alpha(1), 0.0);
    }

    #[test]
    fn leaving_the_view_fades_the_last_key_out() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.tick(HOVER_IN_MS);
        assert!(fade.set_target(None));
        assert_eq!(fade.target(), None);
        assert!(fade.is_animating());
        assert!(fade.alpha(1) > 0.0);
        fade.tick(HOVER_OUT_MS);
        assert!(!fade.is_animating());
        assert_eq!(fade.alpha(1), 0.0);
    }

    #[test]
    fn returning_to_a_leaving_key_resumes_from_its_current_level() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.tick(HOVER_IN_MS);
        fade.set_target(Some(2));
        fade.tick(HOVER_OUT_MS / 2);
        let level = fade.alpha(1);
        assert!(
            level > 0.0 && level < 1.0,
            "should be in the middle of an exit: {level}"
        );
        // The cursor jittered at a row boundary and came back: do not count again from 0.
        fade.set_target(Some(1));
        assert_eq!(
            fade.alpha(1),
            level,
            "the strength at the moment of return is the same as the strength it was leaving"
        );
    }

    #[test]
    fn interrupting_a_fade_never_jumps_the_level() {
        // Leaving in the middle of an entrance ⇄ returning in the middle of an exit, repeated, the
        // look stays continuous. The curve swaps between decelerate ⇄ accelerate, so an
        // implementation that does not hold the start would jump here.
        let mut fade: HoverFade<usize> = HoverFade::default();
        let mut level = 0.0;
        for step in 0..8 {
            let target = if step % 2 == 0 { Some(1) } else { Some(2) };
            fade.set_target(target);
            assert!(
                (fade.alpha(1) - level).abs() < 1e-5,
                "step {step}: jumped to {} (it was {level} just before)",
                fade.alpha(1)
            );
            fade.tick(30);
            level = fade.alpha(1);
        }
    }

    #[test]
    fn only_two_keys_animate_at_once() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.tick(HOVER_IN_MS);
        fade.set_target(Some(2)); // 1 exits, 2 enters
        fade.set_target(Some(3)); // The third: 1 is cut off, 2 exits
        assert_eq!(
            fade.alpha(1),
            0.0,
            "when the third comes, the one exiting is cut off"
        );
        assert_eq!(fade.keys(), [Some(3), Some(2)]);
    }

    #[test]
    fn untracked_keys_have_no_hover() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        assert_eq!(fade.alpha(9), 0.0);
    }

    #[test]
    fn snap_finishes_the_entrance_and_drops_the_exit() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.tick(HOVER_IN_MS);
        fade.set_target(Some(2));
        fade.snap();
        assert!(!fade.is_animating(), "no timer is set after a snap");
        assert_eq!(fade.alpha(2), 1.0);
        assert_eq!(fade.alpha(1), 0.0);
    }

    #[test]
    fn clear_drops_everything() {
        let mut fade: HoverFade<usize> = HoverFade::default();
        fade.set_target(Some(1));
        fade.clear();
        assert_eq!(fade.target(), None);
        assert_eq!(fade.keys(), [None, None]);
        assert!(!fade.is_animating());
    }

    #[test]
    fn non_index_keys_work_too() {
        // A hover that is only "present/absent", like the + button.
        let mut fade: HoverFade<()> = HoverFade::default();
        assert!(fade.set_target(Some(())));
        fade.tick(HOVER_IN_MS);
        assert_eq!(fade.alpha(()), 1.0);
    }

    // ---------- The gatekeeper of disabling ----------

    /// The copy is one for the whole process, so the tests that touch it are closed into one (if
    /// run in parallel with another test, they would trample each other's settings). The copy of
    /// the app setting (#1421) is housed here too for the same reason.
    #[test]
    fn either_high_contrast_or_the_system_setting_disables_the_fade() {
        let restore = ANIMATIONS.load(Ordering::Relaxed);
        let restore_app = APP_ANIMATIONS.load(Ordering::Relaxed);

        store(true);
        set_app_animations(true);
        assert!(
            fade_enabled(false),
            "only the normal color scheme + animations enabled fades"
        );
        assert!(!fade_enabled(true), "high contrast is always instant");

        store(false);
        assert!(
            !fade_enabled(false),
            "with the system setting off it is instant even in the normal color scheme"
        );
        assert!(!fade_enabled(true));

        // The app setting (`[theme] animations = "off"`) takes effect independently of the system
        // setting.
        store(true);
        assert!(
            set_app_animations(false),
            "returns true when the value changes"
        );
        assert!(
            !fade_enabled(false),
            "even with the system setting enabled, it is instant if the app setting is off"
        );
        assert!(
            !animations_enabled(),
            "the spinner looks at the same single point too"
        );
        assert!(
            !set_app_animations(false),
            "the same value does not make the timer be set again"
        );

        // Re-reading the system setting does not trample the app setting (the very reason they are
        // held in separate copies).
        refresh_from_system();
        assert!(
            !animations_enabled(),
            "does not come back on WM_SETTINGCHANGE"
        );

        assert!(set_app_animations(true));
        store(true);
        assert!(animations_enabled(), "runs when both are enabled");

        ANIMATIONS.store(restore, Ordering::Relaxed);
        APP_ANIMATIONS.store(restore_app, Ordering::Relaxed);
    }

    // ---------- Frame-stepping clock ----------

    #[test]
    fn the_clock_reports_one_frame_before_it_is_started() {
        let mut clock = FadeClock::default();
        assert_eq!(clock.elapsed_ms(), TICK_MS);
    }

    #[test]
    fn the_clock_never_reports_a_zero_step() {
        // If it returned 0ms elapsed, the progress would not advance by even one frame and would
        // keep running stuck.
        let mut clock = FadeClock::default();
        clock.start();
        assert!(clock.elapsed_ms() >= 1);
    }
}
