//! Geometry and animation eligibility of the loading spinner (#679).
//!
//! While a directory is being listed (`Tab::in_flight_listing`, #533), the tab's icon is replaced
//! with a rotating arc in the style of the Win11 ProgressRing. This file holds only the
//! calculations separated from Win32 drawing; frame stepping (`WM_TIMER`) and drawing are handled
//! on the [`renderer`](super::renderer) side.

use crate::presentation::constants::layout::{TAB_SPINNER_INSET, TAB_SPINNER_THICKNESS};
use windows::Win32::Foundation::RECT;

/// Rotation angle per frame (degrees).
const STEP_DEGREES: f32 = 24.0;

/// Number of frames in one rotation. `TAB_SPINNER_INTERVAL_MS` (100ms) × 15 = 1.5 seconds per
/// rotation.
pub(crate) const PHASE_COUNT: u32 = (360.0 / STEP_DEGREES) as u32;

/// Angle covered by the arc (degrees). The rest of the ring is not drawn.
pub(crate) const SWEEP_DEGREES: f32 = 90.0;

/// Computes the start angle (degrees) of the arc from the frame number. By the GDI+ convention,
/// the 3 o'clock direction is 0 degrees and positive values go clockwise.
///
/// The frame number grows without bound, so it is reduced to one rotation here (callers do not
/// have to write the modulo).
pub(crate) fn arc_start_degrees(phase: u32) -> f32 {
    (phase % PHASE_COUNT) as f32 * STEP_DEGREES
}

/// The rectangle that fits the ring inside the icon rectangle.
///
/// A GDI+ arc puts the **center** of the stroke on the path, so half the line width sticks out of
/// the rectangle. The inset secures that room (the
/// [`AaCanvas::draw_arc`](crate::presentation::gdiplus::AaCanvas::draw_arc) side also shifts
/// inward by half the width, so here it works as a visual margin).
pub(crate) fn ring_rect(icon_rect: &RECT, dpi: u32) -> RECT {
    let inset = TAB_SPINNER_INSET * dpi as i32 / 96;
    RECT {
        left: icon_rect.left + inset,
        top: icon_rect.top + inset,
        right: icon_rect.right - inset,
        bottom: icon_rect.bottom - inset,
    }
}

/// Line width of the ring (px).
pub(crate) fn thickness(dpi: u32) -> f32 {
    (TAB_SPINNER_THICKNESS * dpi as i32 / 96).max(1) as f32
}

/// Whether client-area animation is enabled (`SPI_GETCLIENTAREAANIMATION`).
///
/// False when the user has turned off "Show animations in Windows" or chosen to reduce visual
/// effects. It only stops the rotation; the spinner itself is still drawn as a still image (so
/// that it conveys that loading is in progress).
///
/// The value comes from a single place,
/// [`motion::animations_enabled`](crate::presentation::motion::animations_enabled) (#682). This
/// used to call `SystemParametersInfo` directly, but the hover fade now reads the same setting,
/// so the copy and the update route were consolidated.
pub(crate) fn client_area_animation_enabled() -> bool {
    crate::presentation::motion::animations_enabled()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_full_cycle_returns_to_the_start() {
        assert_eq!(arc_start_degrees(0), 0.0);
        assert_eq!(arc_start_degrees(PHASE_COUNT), 0.0);
        // A frame in the middle gives the same angle even when advanced by one rotation.
        for phase in 0..PHASE_COUNT {
            assert_eq!(
                arc_start_degrees(phase),
                arc_start_degrees(phase + PHASE_COUNT)
            );
        }
    }

    /// During one rotation the angle increases monotonically and does not cross 360 degrees.
    #[test]
    fn the_angle_advances_within_a_single_turn() {
        let mut previous = -1.0f32;
        for phase in 0..PHASE_COUNT {
            let angle = arc_start_degrees(phase);
            assert!(angle > previous, "phase={phase} went backward");
            assert!(angle < 360.0, "phase={phase} exceeded one rotation");
            previous = angle;
        }
    }

    /// Even a frame number at the end of u32 is reduced by the modulo (the timer keeps counting
    /// until it stops).
    #[test]
    fn a_huge_phase_is_folded_into_one_turn() {
        let angle = arc_start_degrees(u32::MAX);
        assert!((0.0..360.0).contains(&angle));
    }

    #[test]
    fn the_ring_sits_inside_the_icon_rect() {
        let icon = RECT {
            left: 8,
            top: 8,
            right: 24,
            bottom: 24,
        };
        let ring = ring_rect(&icon, 96);
        assert_eq!(ring.left, icon.left + TAB_SPINNER_INSET);
        assert_eq!(ring.right, icon.right - TAB_SPINNER_INSET);
        assert_eq!(
            ring.right - ring.left,
            ring.bottom - ring.top,
            "a square icon rectangle gives a perfect circle"
        );
    }

    #[test]
    fn the_ring_scales_with_dpi() {
        let icon = RECT {
            left: 16,
            top: 16,
            right: 48,
            bottom: 48,
        };
        let ring = ring_rect(&icon, 192);
        assert_eq!(ring.left, 16 + TAB_SPINNER_INSET * 2);
        assert_eq!(thickness(192), (TAB_SPINNER_THICKNESS * 2) as f32);
        // The line does not vanish even when rounded at low DPI.
        assert!(thickness(96) >= 1.0);
    }
}
