//! The pure logic of mouse gestures (#1436).
//!
//! Converts pointer movement while the right button is held into a direction sequence (up, down,
//! left, right) and assigns a command to that sequence ([`Gesture`]). This module does not touch
//! Win32 — `item_list_view` watches the actual right-button press and movement, and this module
//! holds only "building a direction sequence from a movement sequence" ([`GestureTracker`]) and
//! "interpreting the string representation of a direction sequence" ([`Gesture::parse`]).
//!
//! The default bindings ([`DEFAULT_GESTURE_BINDINGS`]) and the default detection distance
//! ([`DEFAULT_STROKE_PX_96DPI`]) are placed here, and the resolution on the settings side (layering
//! `[mouse_gestures]` of `config.toml` on top) is done by `keyboard::binding::merge` in the
//! presentation layer.

use std::fmt;

/// The direction of a gesture.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    /// Looks up the direction from `U`/`D`/`L`/`R` (the caller normalizes the case).
    fn from_char(c: char) -> Option<Self> {
        match c {
            'U' => Some(Self::Up),
            'D' => Some(Self::Down),
            'L' => Some(Self::Left),
            'R' => Some(Self::Right),
            _ => None,
        }
    }

    /// The one-character notation used by `to_notation`.
    fn to_char(self) -> char {
        match self {
            Self::Up => 'U',
            Self::Down => 'D',
            Self::Left => 'L',
            Self::Right => 'R',
        }
    }

    /// One arrow character for display.
    fn arrow(self) -> char {
        match self {
            Self::Up => '↑',
            Self::Down => '↓',
            Self::Left => '←',
            Self::Right => '→',
        }
    }
}

/// The direction sequence of a mouse gesture (example: left → right).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Gesture(Vec<Direction>);

impl Gesture {
    /// Interprets a notation such as `"LR"`. Surrounding whitespace is ignored, and so is case.
    ///
    /// The following are errors: an empty string, a character other than `U`/`D`/`L`/`R`, and **a
    /// run of the same direction** (`"LL"`). A run is a form that the recognizer
    /// ([`GestureTracker`]) never generates, so it is regarded as a hand-typing mistake in the
    /// settings file and rejected.
    pub fn parse(s: &str) -> Result<Gesture, String> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("an empty gesture cannot be specified".to_string());
        }
        let mut dirs = Vec::with_capacity(trimmed.len());
        for c in trimmed.chars() {
            let upper = c.to_ascii_uppercase();
            let dir =
                Direction::from_char(upper).ok_or_else(|| format!("'{c}' is none of U/D/L/R"))?;
            if dirs.last() == Some(&dir) {
                return Err(format!(
                    "the same direction '{upper}' repeats (the recognizer never generates this form)"
                ));
            }
            dirs.push(dir);
        }
        Ok(Gesture(dirs))
    }

    /// Whether it has no direction sequence (the empty gesture right after creation).
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The direction sequence itself.
    pub fn directions(&self) -> &[Direction] {
        &self.0
    }

    /// Pushes one direction onto the end.
    pub fn push(&mut self, dir: Direction) {
        self.0.push(dir);
    }

    /// The `"LR"` form used for keys in `config.toml`. The inverse of [`parse`](Self::parse).
    pub fn to_notation(&self) -> String {
        self.0.iter().map(|d| d.to_char()).collect()
    }
}

impl fmt::Display for Gesture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let arrows: Vec<String> = self.0.iter().map(|d| d.arrow().to_string()).collect();
        write!(f, "{}", arrows.join(" "))
    }
}

/// Builds a direction sequence from pointer movement while the right button is held.
///
/// Assumes the screen coordinate system (`y` points down). It adopts the axis with the larger
/// absolute value of `dx`/`dy` (horizontal wins on a tie), and fixes one direction at the point
/// where that value reaches `stroke` (px) or more.
pub struct GestureTracker {
    anchor: (i32, i32),
    dirs: Gesture,
    stroke: i32,
}

impl GestureTracker {
    /// Starts tracking from `start`. A `stroke` below 1 is rounded up to 1.
    pub fn new(start: (i32, i32), stroke: i32) -> Self {
        Self {
            anchor: start,
            dirs: Gesture(Vec::new()),
            stroke: stroke.max(1),
        }
    }

    /// Reports that the pointer moved to `pt`. Returns `true` when one direction was fixed.
    ///
    /// When it merely moved further in the same direction as the previous one, it does not push
    /// and only updates `anchor` (the design is that a run of the same direction never occurs).
    /// A movement below the threshold is ignored and `anchor` is not moved either.
    pub fn feed(&mut self, pt: (i32, i32)) -> bool {
        let dx = pt.0 - self.anchor.0;
        let dy = pt.1 - self.anchor.1;
        let (adx, ady) = (dx.abs(), dy.abs());
        let dominant_is_horizontal = adx >= ady;
        let magnitude = if dominant_is_horizontal { adx } else { ady };
        if magnitude < self.stroke {
            return false;
        }

        let dir = if dominant_is_horizontal {
            if dx >= 0 {
                Direction::Right
            } else {
                Direction::Left
            }
        } else if dy < 0 {
            Direction::Up
        } else {
            Direction::Down
        };

        if self.dirs.0.last() == Some(&dir) {
            // A continuation in the same direction: do not push, only advance the anchor.
            self.anchor = pt;
            return false;
        }

        self.dirs.push(dir);
        self.anchor = pt;
        true
    }

    /// The gesture fixed so far.
    pub fn gesture(&self) -> &Gesture {
        &self.dirs
    }

    /// Whether even one direction has been fixed.
    pub fn has_stroke(&self) -> bool {
        !self.dirs.is_empty()
    }
}

/// The default gesture bindings (`(gesture notation, command name)`).
pub const DEFAULT_GESTURE_BINDINGS: &[(&str, &str)] =
    &[("L", "go-back"), ("R", "go-forward"), ("U", "go-up")];

/// The default detection distance at 96 DPI (px).
pub const DEFAULT_STROKE_PX_96DPI: i32 = 24;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_case_and_whitespace() {
        let g = Gesture::parse(" lr ").unwrap();
        assert_eq!(g.directions(), &[Direction::Left, Direction::Right]);
    }

    #[test]
    fn parse_rejects_empty_invalid_and_repeats() {
        assert!(Gesture::parse("").is_err());
        assert!(Gesture::parse("LX").is_err());
        assert!(Gesture::parse("LL").is_err());
    }

    #[test]
    fn display_uses_arrows() {
        let g = Gesture::parse("LU").unwrap();
        assert_eq!(g.to_string(), "← ↑");
    }

    #[test]
    fn tracker_ignores_movement_below_stroke() {
        let mut t = GestureTracker::new((0, 0), 24);
        assert!(!t.feed((10, 0)));
        assert!(!t.has_stroke());
    }

    #[test]
    fn tracker_picks_dominant_axis() {
        let mut t = GestureTracker::new((0, 0), 24);
        assert!(t.feed((30, 10)));
        assert_eq!(t.gesture().directions(), &[Direction::Right]);

        let mut t = GestureTracker::new((0, 0), 24);
        assert!(t.feed((5, -40)));
        assert_eq!(t.gesture().directions(), &[Direction::Up]);
    }

    #[test]
    fn tracker_does_not_repeat_same_direction() {
        // Even if it moves right "three strokes' worth", only the first one is fixed, and the rest
        // are not pushed as continuations in the same direction (only the anchor advances).
        let mut t = GestureTracker::new((0, 0), 24);
        assert!(t.feed((30, 0)));
        assert!(!t.feed((60, 0)));
        assert!(!t.feed((90, 0)));
        assert_eq!(t.gesture().directions(), &[Direction::Right]);
    }

    #[test]
    fn tracker_records_back_and_forth() {
        let mut t = GestureTracker::new((0, 0), 24);
        assert!(t.feed((30, 0)));
        assert!(t.feed((0, 0)));
        assert_eq!(
            t.gesture().directions(),
            &[Direction::Right, Direction::Left]
        );
    }
}
