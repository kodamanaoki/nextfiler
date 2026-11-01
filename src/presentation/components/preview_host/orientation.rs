//! The orientation of the image preview (rotation and flipping, #1488).
//!
//! This holds only pure computation that does not touch Win32. The host ([`super`]) builds one
//! rearranged DIB with [`Orientation::transform_pbgra`] only when the orientation changes, and
//! every later `WM_PAINT` just `AlphaBlend`s that DIB as before.
//!
//! ## Why "rebuild one DIB" rather than "rotate while drawing"
//!
//! Drawing is a single `AlphaBlend` call (`AC_SRC_ALPHA`), and compositing a transparent PNG
//! correctly over the host's background is the reason this API was chosen. But `AlphaBlend`
//! accepts **neither a negative width (= flipping) nor rotation** — a negative width in
//! `StretchBlt` and `SetWorldTransform` do not work either. The only way to show a rotated image
//! is to keep one more DIB with the original pixels rearranged, and that operation runs only at
//! the moment the orientation changes, so it is not a per-frame cost.
//!
//! The rearranged DIB has its width and height **actually swapped**, so
//! [`super::image_view::ImageView`] (zoom, pan, fit, clamp) keeps working correctly without
//! changing a single line. Only this module and the place that rebuilds the DIB need to know the
//! orientation.
//!
//! ## The state is two things: "the number of quarter turns" and "whether it is mirrored"
//!
//! 4 rotations × with or without flipping give 8 orientations, which is exactly the symmetry of a
//! square (the dihedral group D4). Holding a "horizontal flip flag" and a "vertical flip flag"
//! separately cannot express that a horizontal flip after a 90-degree turn becomes a vertical flip
//! (rotation and mirroring do not commute), and the result would differ with the order of
//! operations. Here everything is reduced to a single convention:
//!
//! > **Apply the mirror to the original image first (when [`Orientation::mirrored`]), then
//! > rotate it clockwise by [`Orientation::turns`] quarter turns**
//!
//! The user's operations (rotate right, rotate left, flip horizontally, flip vertically) all
//! "apply a further transform to the **output** of the current orientation", so the
//! anti-commutation relation (`H ∘ R = R⁻¹ ∘ H`) comes into play when they are reduced to this
//! representation. The formula in each method was derived from it.

/// The orientation of the image preview. [`Orientation::IDENTITY`] means unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Orientation {
    /// The number of clockwise quarter turns (0 to 3). Applied **after the mirror**.
    turns: u8,
    /// The horizontal mirror. Applied **before the rotation**.
    mirrored: bool,
}

impl Orientation {
    /// The orientation of the original image, unchanged.
    pub const IDENTITY: Self = Self {
        turns: 0,
        mirrored: false,
    };

    /// Whether the image is unchanged (= whether no rearranged DIB needs to be built).
    pub fn is_identity(self) -> bool {
        self == Self::IDENTITY
    }

    /// Rotates the displayed image 90 degrees clockwise.
    pub fn rotate_cw(self) -> Self {
        Self {
            turns: (self.turns + 1) % 4,
            ..self
        }
    }

    /// Rotates the displayed image 90 degrees counterclockwise.
    pub fn rotate_ccw(self) -> Self {
        Self {
            turns: (self.turns + 3) % 4,
            ..self
        }
    }

    /// Flips the displayed image horizontally.
    ///
    /// The horizontal mirror `H` is applied to the output, giving `H ∘ Rᵗ ∘ Mᵐ`. Moving `H` to
    /// the right with `H ∘ Rᵗ = R⁻ᵗ ∘ H` gives `R⁻ᵗ ∘ Mᵐ⁺¹` — **the direction of the rotation
    /// is reversed and the mirror is toggled**.
    pub fn flip_horizontal(self) -> Self {
        Self {
            turns: (4 - self.turns) % 4,
            mirrored: !self.mirrored,
        }
    }

    /// Flips the displayed image vertically.
    ///
    /// The vertical mirror is `V = R² ∘ H`, so a further half turn is added to the formula of
    /// [`Self::flip_horizontal`].
    pub fn flip_vertical(self) -> Self {
        Self {
            turns: (6 - self.turns) % 4,
            mirrored: !self.mirrored,
        }
    }

    /// The dimensions output in this orientation. An odd number of quarter turns swaps the width
    /// and the height.
    pub fn output_size(self, width: i32, height: i32) -> (i32, i32) {
        if self.turns % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Rearranges a 32bpp pixel array (top-down, no row padding) into this orientation.
    ///
    /// It does not touch the pixel values, so if the caller passes PBGRA the return value is
    /// still PBGRA (it can be passed to `AlphaBlend` as is). The length of the return value is
    /// always `width * height`, and the order is top-down for the dimensions of
    /// [`Self::output_size`].
    ///
    /// When `src` is shorter than `width * height` it returns an empty vector (a gate so that
    /// this function does not read out of bounds when the caller has grabbed a DIB it cannot
    /// handle).
    pub fn transform_pbgra(self, src: &[u32], width: i32, height: i32) -> Vec<u32> {
        let (w, h) = (width.max(0) as usize, height.max(0) as usize);
        if w == 0 || h == 0 || src.len() < w * h {
            return Vec::new();
        }
        let (ow, _oh) = self.output_size(width, height);
        let ow = ow as usize;
        let mut dst = vec![0u32; w * h];
        for y in 0..h {
            for x in 0..w {
                // The mirror comes before the rotation. Reflect x here, then feed it to the
                // formula below.
                let mx = if self.mirrored { w - 1 - x } else { x };
                // A closed form that collapses the quarter turns into one expression (the same
                // result as a loop that rotates once at a time). With an odd count the output width
                // is h, so the index is built with `ow`.
                let (dx, dy) = match self.turns {
                    0 => (mx, y),
                    1 => (h - 1 - y, mx),
                    2 => (w - 1 - mx, h - 1 - y),
                    _ => (y, w - 1 - mx),
                };
                dst[dy * ow + dx] = src[y * w + x];
            }
        }
        dst
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A known 2×3 pattern (width 2, height 3). The value itself represents the "original
    /// position".
    ///
    /// ```text
    /// 0 1
    /// 2 3
    /// 4 5
    /// ```
    const W: i32 = 2;
    const H: i32 = 3;
    fn src() -> Vec<u32> {
        (0..6).collect()
    }

    /// For readability, returns the transform result as one `Vec` per row.
    fn rows(o: Orientation) -> Vec<Vec<u32>> {
        let out = o.transform_pbgra(&src(), W, H);
        let (ow, oh) = o.output_size(W, H);
        (0..oh as usize)
            .map(|y| out[y * ow as usize..(y + 1) * ow as usize].to_vec())
            .collect()
    }

    #[test]
    fn four_right_turns_return_to_the_original() {
        let mut o = Orientation::IDENTITY;
        for _ in 0..4 {
            o = o.rotate_cw();
        }
        assert_eq!(o, Orientation::IDENTITY);
        assert!(o.is_identity());
    }

    #[test]
    fn rotate_cw_and_ccw_are_inverses() {
        // Check that a round trip from all 8 orientations comes back (this fails if the
        // implementation is off in just one direction).
        for o in all_orientations() {
            assert_eq!(o.rotate_cw().rotate_ccw(), o, "{o:?}");
            assert_eq!(o.rotate_ccw().rotate_cw(), o, "{o:?}");
        }
    }

    #[test]
    fn flipping_twice_is_identity() {
        for o in all_orientations() {
            assert_eq!(o.flip_horizontal().flip_horizontal(), o, "{o:?}");
            assert_eq!(o.flip_vertical().flip_vertical(), o, "{o:?}");
        }
    }

    /// **Rotation and flipping do not commute.** An implementation that holds a "horizontal flip
    /// flag" and a "vertical flip flag" independently of the rotation makes these two the same
    /// orientation (a horizontal flip after a 90-degree turn is not the same as a horizontal
    /// flip before the turn, and it looks like a vertical flip).
    #[test]
    fn a_flip_after_a_quarter_turn_is_not_the_same_as_before_it() {
        let after = Orientation::IDENTITY.rotate_cw().flip_horizontal();
        let before = Orientation::IDENTITY.flip_horizontal().rotate_cw();
        assert_ne!(after, before);
        // Pin down with pixels that they also look different (not just a difference in
        // representation).
        assert_ne!(rows(after), rows(before));
    }

    /// A vertical flip is the same as "half turn + horizontal flip". This pins down the derivation
    /// of the formula (`V = R² ∘ H`).
    #[test]
    fn a_vertical_flip_is_a_half_turn_plus_a_horizontal_flip() {
        for o in all_orientations() {
            assert_eq!(
                o.flip_vertical(),
                o.flip_horizontal().rotate_cw().rotate_cw(),
                "{o:?}"
            );
        }
    }

    #[test]
    fn odd_quarter_turns_swap_the_output_size() {
        let o = Orientation::IDENTITY;
        assert_eq!(o.output_size(W, H), (2, 3));
        assert_eq!(o.rotate_cw().output_size(W, H), (3, 2));
        assert_eq!(o.rotate_cw().rotate_cw().output_size(W, H), (2, 3));
        assert_eq!(o.rotate_ccw().output_size(W, H), (3, 2));
        // A mirror alone does not swap them.
        assert_eq!(o.flip_horizontal().output_size(W, H), (2, 3));
    }

    /// Pins down the destination of all 8 orientations with a known pattern.
    ///
    /// **Confusing a transpose with a mirror** — "rotate 90 degrees clockwise" that turns out to
    /// be a horizontal flip, the mistake this kind of implementation makes most easily — is caught
    /// only here (the group laws hold either way).
    #[test]
    fn transform_pbgra_moves_the_corner_pixel_to_the_expected_corner() {
        let id = Orientation::IDENTITY;
        assert_eq!(rows(id), vec![vec![0, 1], vec![2, 3], vec![4, 5]]);
        // 90 degrees clockwise: the bottom left (4) comes to the top left.
        assert_eq!(rows(id.rotate_cw()), vec![vec![4, 2, 0], vec![5, 3, 1]]);
        // 180 degrees.
        assert_eq!(
            rows(id.rotate_cw().rotate_cw()),
            vec![vec![5, 4], vec![3, 2], vec![1, 0]]
        );
        // 90 degrees counterclockwise: the top right (1) comes to the top left.
        assert_eq!(rows(id.rotate_ccw()), vec![vec![1, 3, 5], vec![0, 2, 4]]);
        // Horizontal flip.
        assert_eq!(
            rows(id.flip_horizontal()),
            vec![vec![1, 0], vec![3, 2], vec![5, 4]]
        );
        // Vertical flip.
        assert_eq!(
            rows(id.flip_vertical()),
            vec![vec![4, 5], vec![2, 3], vec![0, 1]]
        );
        // Horizontal flip, then 90 degrees clockwise (= transpose).
        assert_eq!(
            rows(id.flip_horizontal().rotate_cw()),
            vec![vec![5, 3, 1], vec![4, 2, 0]]
        );
        // Horizontal flip, then 90 degrees counterclockwise.
        assert_eq!(
            rows(id.flip_horizontal().rotate_ccw()),
            vec![vec![0, 2, 4], vec![1, 3, 5]]
        );
    }

    /// It is a rearrangement, so the multiset of output pixels always equals the original (none
    /// dropped, none duplicated).
    #[test]
    fn transform_pbgra_preserves_every_pixel_value() {
        for o in all_orientations() {
            let mut out = o.transform_pbgra(&src(), W, H);
            out.sort_unstable();
            assert_eq!(out, src(), "{o:?}");
        }
    }

    #[test]
    fn a_single_pixel_image_survives_every_orientation() {
        for o in all_orientations() {
            assert_eq!(o.transform_pbgra(&[0xDEAD_BEEF], 1, 1), vec![0xDEAD_BEEF]);
            assert_eq!(o.output_size(1, 1), (1, 1));
        }
    }

    /// When a DIB whose dimensions and actual data disagree is grabbed, it returns empty without
    /// reading out of bounds.
    #[test]
    fn a_short_or_degenerate_source_yields_nothing() {
        let o = Orientation::IDENTITY.rotate_cw();
        assert!(
            o.transform_pbgra(&[0, 1], W, H).is_empty(),
            "not enough pixels"
        );
        assert!(o.transform_pbgra(&src(), 0, 3).is_empty());
        assert!(o.transform_pbgra(&src(), 2, 0).is_empty());
        assert!(o.transform_pbgra(&src(), -1, 3).is_empty());
    }

    /// Lists the 8 orientations by composing operations only (without building the internal
    /// representation directly).
    fn all_orientations() -> Vec<Orientation> {
        let mut v = Vec::new();
        for mirrored in [false, true] {
            let base = if mirrored {
                Orientation::IDENTITY.flip_horizontal()
            } else {
                Orientation::IDENTITY
            };
            let mut o = base;
            for _ in 0..4 {
                v.push(o);
                o = o.rotate_cw();
            }
        }
        assert_eq!(v.len(), 8);
        // The 8 are all different from each other (= the representation has not collapsed).
        for i in 0..v.len() {
            for j in (i + 1)..v.len() {
                assert_ne!(v[i], v[j], "{i} and {j} are the same orientation");
            }
        }
        v
    }
}
