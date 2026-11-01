//! Zoom and pan of the image preview (#1362).
//!
//! This holds only pure computation that does not touch Win32. On every `WM_PAINT` the host
//! ([`super`]) calls [`ImageView::dest_rect`] and just `AlphaBlend`s into the returned rectangle.
//!
//! ## The state is two things: the "scale" and the "drawing position of the image's top left"
//!
//! If the pan were held as "the image coordinates of the display center", the meaning of the
//! center would change every time the size of the frame changes, and rounding errors would
//! accumulate going back and forth with the clamp. Here it is held as **the position of the
//! image's top left with the top left of the content rectangle as the origin**
//! ([`ImageView::offset`]). Then the clamp can be written as the single inequality "neither end
//! goes inside the frame", and the fixed point of zooming can be solved as a linear expression of
//! the difference.
//!
//! The scale means **fit** while [`ImageView::scale`] is `None`. The fit scale depends on the size
//! of the frame, so it is not held as a value and is computed from [`fit_scale`] where it is
//! needed. This way the fit display follows the frame even while the pane width is being changed
//! by dragging.

/// The lower limit of shrinking (25%).
pub const MIN_SCALE: f64 = 0.25;
/// The upper limit of enlarging (800%).
pub const MAX_SCALE: f64 = 8.0;
/// The scale for one notch of the wheel.
pub const ZOOM_STEP: f64 = 1.25;

/// The scale that inscribes the image in the frame (the content rectangle).
///
/// Even when the image is smaller than the frame, it is **enlarged** to fill the frame. This is
/// the existing behavior since #795, and changing it here to shrink-only (`.min(1.0)`) would
/// change how small images look.
pub fn fit_scale(view: (i32, i32), image: (i32, i32)) -> f64 {
    let (vw, vh) = (view.0.max(1) as f64, view.1.max(1) as f64);
    let (iw, ih) = (image.0.max(1) as f64, image.1.max(1) as f64);
    (vw / iw).min(vh / ih)
}

/// The display state of the image preview. Each time the content is replaced, it returns to fit
/// with [`ImageView::reset`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageView {
    /// The display scale with actual size as 1.0. `None` is fit (computed from the frame every
    /// time).
    scale: Option<f64>,
    /// The drawing position (px) of the image's top left, with the top left of the content
    /// rectangle as the origin. Not used while `scale` is `None`.
    offset: (f64, f64),
}

impl Default for ImageView {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageView {
    /// The initial state: fit display.
    pub const fn new() -> Self {
        Self {
            scale: None,
            offset: (0.0, 0.0),
        }
    }

    /// Returns to fit display. Called each time the content is replaced (`set_content`).
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Whether fit display is in effect.
    pub fn is_fit(&self) -> bool {
        self.scale.is_none()
    }

    /// The scale actually in use right now.
    pub fn effective_scale(&self, view: (i32, i32), image: (i32, i32)) -> f64 {
        self.scale.unwrap_or_else(|| fit_scale(view, image))
    }

    /// The rectangle `(x, y, w, h)` in which the image is drawn. The coordinates have the top left
    /// of the content rectangle as the origin.
    ///
    /// During fit it is placed at the center of the frame. When a scale is held, [`Self::offset`]
    /// is used as is (the offset has been clamped on every change, so here it is only rounded).
    pub fn dest_rect(&self, view: (i32, i32), image: (i32, i32)) -> (i32, i32, i32, i32) {
        let scale = self.effective_scale(view, image);
        let (w, h) = scaled_size(image, scale);
        match self.scale {
            None => {
                let x = (view.0 - w) / 2;
                let y = (view.1 - h) / 2;
                (x, y, w, h)
            }
            Some(_) => (
                self.offset.0.round() as i32,
                self.offset.1.round() as i32,
                w,
                h,
            ),
        }
    }

    /// Whether the image does not fit in the frame and there is room to move it (true if it
    /// overflows in either direction).
    pub fn can_pan(&self, view: (i32, i32), image: (i32, i32)) -> bool {
        let (w, h) = scaled_size(image, self.effective_scale(view, image));
        w > view.0 || h > view.1
    }

    /// Multiplies the scale without moving the point on the image under `cursor` (a position with
    /// the top left of the content rectangle as the origin).
    ///
    /// The scale is kept within [`MIN_SCALE`] to [`MAX_SCALE`]. Even if the wheel is turned further
    /// in the same direction while stuck at the upper / lower limit, the fixed-point computation
    /// becomes the identity transform, since the scale does not change.
    pub fn zoom_at(
        &mut self,
        view: (i32, i32),
        image: (i32, i32),
        cursor: (i32, i32),
        factor: f64,
    ) {
        self.materialize(view, image);
        let old = self.scale.unwrap_or(1.0);
        let new = (old * factor).clamp(MIN_SCALE, MAX_SCALE);
        // Fix the image coordinate `p` under the cursor: offset' = cursor - p * new.
        // Since `p = (cursor - offset) / old`, only one division is needed.
        let (cx, cy) = (cursor.0 as f64, cursor.1 as f64);
        let px = (cx - self.offset.0) / old;
        let py = (cy - self.offset.1) / old;
        self.scale = Some(new);
        self.offset = (cx - px * new, cy - py * new);
        self.clamp(view, image);
    }

    /// Sets actual size (100%) (the "Actual Size" command of #1488). The point at the center of
    /// the frame does not move.
    ///
    /// Unlike [`Self::toggle_actual_size`] it is **not a toggle** — the caller invoking it as a
    /// command expects "press it and get actual size", so when it is already at actual size
    /// nothing should happen (with a toggle, pressing twice in a row would drop back to fit). The
    /// same reason applies to not taking the cursor position: when called from a menu or a key,
    /// the mouse is somewhere unrelated.
    pub fn set_actual_size(&mut self, view: (i32, i32), image: (i32, i32)) {
        let current = self.effective_scale(view, image);
        if current <= 0.0 {
            return;
        }
        let center = (view.0 / 2, view.1 / 2);
        self.zoom_at(view, image, center, 1.0 / current);
    }

    /// Toggles fit ⇄ actual size (double click). When moving to actual size, the point under
    /// `cursor` is kept.
    pub fn toggle_actual_size(&mut self, view: (i32, i32), image: (i32, i32), cursor: (i32, i32)) {
        if self.is_fit() {
            let fit = fit_scale(view, image);
            // The scale for moving to actual size is the ratio to the fit scale. The fixed-point
            // computation of `zoom_at` is used as is.
            self.zoom_at(view, image, cursor, 1.0 / fit);
        } else {
            self.reset();
        }
    }

    /// Shifts the display position by `(dx, dy)` px (pan by drag or wheel).
    pub fn pan(&mut self, view: (i32, i32), image: (i32, i32), delta: (i32, i32)) {
        self.materialize(view, image);
        self.offset.0 += delta.0 as f64;
        self.offset.1 += delta.1 as f64;
        self.clamp(view, image);
    }

    /// During fit, copies the current appearance as is into the scale and the offset.
    ///
    /// Both zoom and pan are operations relative to "the image visible right there", so both
    /// entry points go through here first. If the copied values do not match the fit branch of
    /// [`Self::dest_rect`], the image jumps the moment the user operates.
    fn materialize(&mut self, view: (i32, i32), image: (i32, i32)) {
        if self.scale.is_some() {
            return;
        }
        let scale = fit_scale(view, image);
        let (w, h) = scaled_size(image, scale);
        self.scale = Some(scale);
        self.offset = (((view.0 - w) / 2) as f64, ((view.1 - h) / 2) as f64);
    }

    /// Tightens the offset according to the direction of overflow.
    ///
    /// - An axis on which the image is **smaller** than the frame is fixed at the center (it
    ///   looks unsettled if it stops pushed against an edge).
    /// - On a larger axis, it is kept within the range where the image's edge does not go inside
    ///   the frame (= the background does not show through).
    fn clamp(&mut self, view: (i32, i32), image: (i32, i32)) {
        let (w, h) = scaled_size(image, self.scale.unwrap_or(1.0));
        self.offset.0 = clamp_axis(self.offset.0, view.0, w);
        self.offset.1 = clamp_axis(self.offset.1, view.1, h);
    }
}

/// The display size after applying the scale (at least 1px).
fn scaled_size(image: (i32, i32), scale: f64) -> (i32, i32) {
    let w = ((image.0.max(1) as f64 * scale).round() as i32).max(1);
    let h = ((image.1.max(1) as f64 * scale).round() as i32).max(1);
    (w, h)
}

/// The clamp for one axis (the rule of [`ImageView::clamp`]).
fn clamp_axis(offset: f64, view: i32, content: i32) -> f64 {
    if content <= view {
        ((view - content) / 2) as f64
    } else {
        offset.clamp((view - content) as f64, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: (i32, i32) = (200, 100);
    /// An image with the same aspect ratio as the frame. The fit scale is exactly 0.5.
    const IMAGE: (i32, i32) = (400, 200);

    #[test]
    fn fit_scale_inscribes_the_image_in_the_view() {
        assert_eq!(fit_scale(VIEW, IMAGE), 0.5);
        // A portrait image is determined by its height.
        assert_eq!(fit_scale((200, 100), (100, 200)), 0.5);
    }

    /// Fit enlarges even when the image is smaller than the frame (the existing behavior since
    /// #795).
    #[test]
    fn fit_scale_also_enlarges_a_small_image() {
        assert_eq!(fit_scale((200, 100), (100, 50)), 2.0);
    }

    #[test]
    fn a_new_view_is_fit_and_centered() {
        let v = ImageView::new();
        assert!(v.is_fit());
        assert_eq!(v.dest_rect(VIEW, IMAGE), (0, 0, 200, 100));
    }

    /// An image whose aspect ratio differs from the frame is centered by fit.
    #[test]
    fn fit_centers_the_image_in_the_view() {
        let v = ImageView::new();
        // 100x100 into a 200x100 frame → scale 1.0, with 50px to spare on each side.
        assert_eq!(v.dest_rect(VIEW, (100, 100)), (50, 0, 100, 100));
    }

    /// The fixed point of zooming: the point on the image under the cursor does not move.
    ///
    /// Zooming at the top left (0,0) keeps the image's top left at (0,0). If this drifts, the
    /// place being looked at escapes outside the frame with every enlargement.
    #[test]
    fn zooming_keeps_the_point_under_the_cursor_fixed() {
        let mut v = ImageView::new();
        v.zoom_at(VIEW, IMAGE, (0, 0), 2.0);
        assert_eq!(
            v.effective_scale(VIEW, IMAGE),
            1.0,
            "2 times 0.5 is actual size"
        );
        let (x, y, w, h) = v.dest_rect(VIEW, IMAGE);
        assert_eq!(
            (x, y),
            (0, 0),
            "the top left is grabbed, so it does not move"
        );
        assert_eq!((w, h), (400, 200));
    }

    /// Even when zooming at the center of the frame, the image coordinate of that point does not
    /// change.
    #[test]
    fn zooming_at_the_center_keeps_the_center_pixel() {
        let mut v = ImageView::new();
        let center = (VIEW.0 / 2, VIEW.1 / 2);
        v.zoom_at(VIEW, IMAGE, center, 2.0);
        let (x, y, w, h) = v.dest_rect(VIEW, IMAGE);
        // The image coordinate of the center (100,50) is (200,100). At actual size,
        // offset = 100 - 200 = -100.
        assert_eq!((x, y), (-100, -50));
        assert_eq!((w, h), (400, 200));
    }

    #[test]
    fn zoom_is_clamped_to_the_allowed_range() {
        let mut v = ImageView::new();
        for _ in 0..40 {
            v.zoom_at(VIEW, IMAGE, (0, 0), ZOOM_STEP);
        }
        assert_eq!(v.effective_scale(VIEW, IMAGE), MAX_SCALE);
        for _ in 0..80 {
            v.zoom_at(VIEW, IMAGE, (0, 0), 1.0 / ZOOM_STEP);
        }
        assert_eq!(v.effective_scale(VIEW, IMAGE), MIN_SCALE);
    }

    /// Even when the wheel is turned further after sticking at the upper limit, the position does
    /// not move (it becomes the identity transform).
    #[test]
    fn zooming_past_the_limit_does_not_shift_the_image() {
        let mut v = ImageView::new();
        for _ in 0..40 {
            v.zoom_at(VIEW, IMAGE, (10, 10), ZOOM_STEP);
        }
        let before = v.dest_rect(VIEW, IMAGE);
        v.zoom_at(VIEW, IMAGE, (10, 10), ZOOM_STEP);
        assert_eq!(v.dest_rect(VIEW, IMAGE), before);
    }

    /// **`set_actual_size` is not a toggle** (#1488).
    ///
    /// The caller invoking it as a command expects "press it and get actual size", so when it is
    /// already at actual size nothing should happen. If this were changed to an implementation that
    /// delegates to [`ImageView::toggle_actual_size`], pressing twice in a row would drop back to
    /// fit — only this test sees that difference (the test that looks at the id → operation
    /// mapping stays green with either implementation).
    #[test]
    fn setting_the_actual_size_twice_stays_at_actual_size() {
        let mut v = ImageView::new();
        v.set_actual_size(VIEW, IMAGE);
        assert_eq!(v.effective_scale(VIEW, IMAGE), 1.0);
        v.set_actual_size(VIEW, IMAGE);
        assert_eq!(
            v.effective_scale(VIEW, IMAGE),
            1.0,
            "does not drop on the second call"
        );
        assert!(!v.is_fit());
    }

    /// It lands on actual size from fit and from a zoomed state alike (both entry points end up
    /// at the same scale).
    #[test]
    fn setting_the_actual_size_lands_on_one_from_either_side() {
        // From fit (0.5 times).
        let mut from_fit = ImageView::new();
        from_fit.set_actual_size(VIEW, IMAGE);
        assert_eq!(from_fit.effective_scale(VIEW, IMAGE), 1.0);

        // From a zoomed state (2 times).
        let mut from_zoom = ImageView::new();
        from_zoom.zoom_at(VIEW, IMAGE, (0, 0), 4.0);
        assert_eq!(from_zoom.effective_scale(VIEW, IMAGE), 2.0);
        from_zoom.set_actual_size(VIEW, IMAGE);
        assert_eq!(from_zoom.effective_scale(VIEW, IMAGE), 1.0);
    }

    /// When moving to actual size, the point on the image that was at the center of the frame does
    /// not move.
    ///
    /// Not looking at the mouse is the difference from the double click, and the center is made
    /// the fixed point instead. If this were the top left or the origin, the image would jump out
    /// of the frame the moment actual size is chosen from the menu.
    #[test]
    fn setting_the_actual_size_keeps_the_center_pixel() {
        let mut v = ImageView::new();
        v.set_actual_size(VIEW, IMAGE);
        // The image coordinate of the center (100,50) is (200,100) at fit (0.5 times). At actual
        // size, offset = 100 - 200 = -100 / 50 - 100 = -50.
        assert_eq!(v.dest_rect(VIEW, IMAGE), (-100, -50, 400, 200));
    }

    #[test]
    fn double_click_toggles_between_fit_and_actual_size() {
        let mut v = ImageView::new();
        v.toggle_actual_size(VIEW, IMAGE, (0, 0));
        assert!(!v.is_fit());
        assert_eq!(v.effective_scale(VIEW, IMAGE), 1.0, "to actual size");
        v.toggle_actual_size(VIEW, IMAGE, (0, 0));
        assert!(v.is_fit(), "once more returns to fit");
        assert_eq!(v.dest_rect(VIEW, IMAGE), (0, 0, 200, 100));
    }

    /// While the image fits in the frame it does not move even when panned (it stays fixed at the
    /// center).
    #[test]
    fn panning_does_nothing_while_the_image_fits() {
        let mut v = ImageView::new();
        assert!(!v.can_pan(VIEW, IMAGE));
        v.pan(VIEW, IMAGE, (50, 50));
        assert_eq!(v.dest_rect(VIEW, IMAGE), (0, 0, 200, 100));
    }

    /// Once enlarged and overflowing, it can be panned. Beyond the edge the background would show
    /// through, so it stops there.
    #[test]
    fn panning_stops_at_the_edges_once_the_image_overflows() {
        let mut v = ImageView::new();
        v.zoom_at(VIEW, IMAGE, (0, 0), 2.0); // 400x200 into a 200x100 frame
        assert!(v.can_pan(VIEW, IMAGE));

        // Even when dragged far to the right, the image's left edge does not go inside the
        // frame's left edge.
        v.pan(VIEW, IMAGE, (999, 999));
        assert_eq!(v.dest_rect(VIEW, IMAGE).0, 0);
        assert_eq!(v.dest_rect(VIEW, IMAGE).1, 0);

        // Even when dragged far to the left, the image's right edge does not go inside the
        // frame's right edge (200 - 400 = -200).
        v.pan(VIEW, IMAGE, (-999, -999));
        assert_eq!(v.dest_rect(VIEW, IMAGE).0, -200);
        assert_eq!(v.dest_rect(VIEW, IMAGE).1, -100);
    }

    /// An axis that shrinks below the frame returns to the center regardless of the pan history.
    #[test]
    fn an_axis_that_shrinks_below_the_view_is_recentered() {
        let mut v = ImageView::new();
        v.zoom_at(VIEW, IMAGE, (0, 0), 2.0);
        v.pan(VIEW, IMAGE, (-200, -100));
        v.zoom_at(VIEW, IMAGE, (0, 0), 0.25); // actual size → 0.25 times (100x50)
        assert_eq!(v.dest_rect(VIEW, IMAGE), (50, 25, 100, 50));
    }

    #[test]
    fn reset_returns_to_fit() {
        let mut v = ImageView::new();
        v.zoom_at(VIEW, IMAGE, (0, 0), 4.0);
        v.reset();
        assert!(v.is_fit());
        assert_eq!(v.dest_rect(VIEW, IMAGE), (0, 0, 200, 100));
    }

    /// Even with a 0 frame, the scale neither diverges nor divides by 0 (this is passed through
    /// the moment the pane is collapsed).
    #[test]
    fn a_degenerate_view_or_image_does_not_blow_up() {
        let v = ImageView::new();
        let (_, _, w, h) = v.dest_rect((0, 0), (0, 0));
        assert!(w >= 1 && h >= 1);
        assert!(fit_scale((0, 0), (0, 0)).is_finite());
    }
}
