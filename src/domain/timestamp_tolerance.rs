//! The tolerance of modification times (#1485). The form, resolved from settings, of **how large a
//! difference is regarded as "the same time"**.
//!
//! The modification time of FAT/exFAT has 2-second granularity, and cloud file systems can also have
//! sub-second parts rounded off by a round trip. The DOS time of archives likewise has 2-second
//! granularity. With strict comparison, a file of identical content would be judged permanently
//! "newer / older" merely because it made a round trip.
//!
//! # Judgments it applies to
//!
//! - "Newer than the opposite pane" of [marking by folder comparison](crate::application::folder_compare)
//!   (#861)
//! - The difference judgment of [folder sync](crate::application::folder_sync) (#940) (it goes
//!   through the same index)
//! - The "newer" mark of the [overwrite confirmation dialog](crate::presentation::dialogs::overwrite_confirm_dialog)
//!
//! # Judgments it does not apply to
//!
//! **"Keep the newer" in unattended mode** (#1448) is left as is = strict comparison. Local native
//! transfer entrusts this policy to the Windows shell's `FOFX_KEEPNEWERFILE`, and there is no way to
//! pass a tolerance. If only the cross-file-system side were loosened, **the same setting and the
//! same operation would become different things depending on the kind of destination** — for the
//! same reason that `local_filesystem::transfer` goes out of its way to align granularity with
//! `expand_colliding_folders`, this is not split here.
//!
//! # Single source
//!
//! The comparison itself is held only by [`TimestampTolerance::is_newer`]. If each judging side
//! wrote its own `>`, layers with the tolerance added and layers without it would get mixed, and the
//! same two files would be "newer" or "the same" depending on where on the screen one looks.
//! Resolving from settings is done in one place,
//! [`AppConfig::timestamp_tolerance`](crate::domain::config::AppConfig::timestamp_tolerance) (the
//! same convention as the `unattended_policy` of #1448).

use std::time::{Duration, SystemTime};

/// The tolerance (seconds) when unset.
///
/// 2 seconds, matching the granularity of FAT/exFAT and DOS time. Before #1485,
/// [`folder_compare`](crate::application::folder_compare) held the same value as a constant, so for
/// comparison marking and folder sync **the behavior does not change if left at the default**. Only
/// the "newer" mark of the overwrite confirmation dialog used strict comparison, so how the mark
/// appears changes even at the default (that is the aim of #1485).
pub const DEFAULT_TOLERANCE_SECS: u32 = 2;

/// The upper limit (seconds) accepted in settings = 1 day.
///
/// There are real operations that want to absorb the 1-hour difference of daylight saving time
/// (3600), so seconds alone are not enough, but if it were unlimited it would become "everything is
/// the same time" and the comparison feature itself would silently die. It is clamped here when read
/// (the same convention as `watch.debounce_ms` / `icons.timeout_ms` — **the resolving side owns the
/// clamp**).
pub const MAX_TOLERANCE_SECS: u32 = 24 * 60 * 60;

/// The difference regarded as "the same time" when comparing modification times (#1485).
///
/// `Duration::ZERO` is strict comparison (a new/old order is assigned if there is even a 1 ns
/// difference).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TimestampTolerance(Duration);

impl Default for TimestampTolerance {
    /// Unset = [`DEFAULT_TOLERANCE_SECS`].
    fn default() -> Self {
        Self::from_secs(DEFAULT_TOLERANCE_SECS)
    }
}

impl TimestampTolerance {
    /// Strict comparison (no tolerance).
    pub const STRICT: Self = Self(Duration::ZERO);

    /// Builds from seconds. A value above [`MAX_TOLERANCE_SECS`] is clamped to it.
    pub fn from_secs(secs: u32) -> Self {
        Self(Duration::from_secs(secs.min(MAX_TOLERANCE_SECS) as u64))
    }

    /// Resolves from the value written in settings. `None` (unset) is [`DEFAULT_TOLERANCE_SECS`].
    ///
    /// **`Some(0)` is strict comparison** and is a different thing from unset. If "return to the
    /// default" and "allow no error" were folded into the same value, strict comparison could no
    /// longer be chosen.
    pub fn from_config_secs(secs: Option<u32>) -> Self {
        match secs {
            Some(secs) => Self::from_secs(secs),
            None => Self::default(),
        }
    }

    /// The number of seconds after resolution. The settings panel shows the saved raw value
    /// (`Option<u32>`) as is, so the one that reads this is **the side that confirms the result of
    /// clamping and default resolution** (tests, diagnostics).
    pub fn as_secs(self) -> u32 {
        self.0.as_secs() as u32
    }

    /// Whether `a` is newer than `b` by **more than** the tolerance.
    ///
    /// `false` if either is unknown. Treating something that cannot be judged as "newer" would
    /// widen the targets of differential copy beyond "what is really newer", so the unknown side
    /// falls to "no difference" (a convention since #861).
    ///
    /// The boundary is true **only when exceeded** — with a tolerance of 2 seconds, a difference of
    /// exactly 2 seconds is "the same time". The granularity of FAT is 2 seconds, so the largest
    /// difference that rounding can produce is exactly 2 seconds.
    pub fn is_newer(self, a: Option<SystemTime>, b: Option<SystemTime>) -> bool {
        let (Some(a), Some(b)) = (a, b) else {
            return false;
        };
        a.duration_since(b).is_ok_and(|d| d > self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn at(secs: u64) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_secs(secs))
    }

    #[test]
    fn the_default_matches_the_fat_granularity() {
        assert_eq!(
            TimestampTolerance::default().as_secs(),
            DEFAULT_TOLERANCE_SECS
        );
        assert_eq!(TimestampTolerance::STRICT.as_secs(), 0);
    }

    /// Unset and `0` are different things. Folding them would make strict comparison impossible to
    /// choose.
    #[test]
    fn an_explicit_zero_is_strict_but_absent_is_the_default() {
        assert_eq!(
            TimestampTolerance::from_config_secs(None),
            TimestampTolerance::default()
        );
        assert_eq!(
            TimestampTolerance::from_config_secs(Some(0)),
            TimestampTolerance::STRICT
        );
    }

    #[test]
    fn values_above_the_maximum_clamp() {
        assert_eq!(
            TimestampTolerance::from_config_secs(Some(u32::MAX)).as_secs(),
            MAX_TOLERANCE_SECS
        );
        assert_eq!(
            TimestampTolerance::from_config_secs(Some(MAX_TOLERANCE_SECS)).as_secs(),
            MAX_TOLERANCE_SECS
        );
    }

    /// A difference of exactly the tolerance is "the same time", and exceeding it even slightly is
    /// "newer".
    ///
    /// 1 µs is used as the step because the resolution of `SystemTime` differs by OS (Windows uses
    /// the 100 ns steps of FILETIME). Adding 1 ns would be rounded to the same time, and a test that
    /// **goes green without measuring the boundary** would result.
    #[test]
    fn the_boundary_is_exclusive() {
        let two = TimestampTolerance::from_secs(2);
        assert!(
            !two.is_newer(at(102), at(100)),
            "a difference of exactly 2 seconds is the same time"
        );
        let just_over = Some(UNIX_EPOCH + Duration::from_secs(102) + Duration::from_micros(1));
        assert!(
            two.is_newer(just_over, at(100)),
            "beyond 2 seconds is newer"
        );
    }

    /// With strict comparison, even a sub-second difference assigns new/old.
    #[test]
    fn strict_separates_the_smallest_difference() {
        let strict = TimestampTolerance::STRICT;
        assert!(!strict.is_newer(at(100), at(100)));
        let epsilon = Some(UNIX_EPOCH + Duration::from_secs(100) + Duration::from_micros(1));
        assert!(strict.is_newer(epsilon, at(100)));
    }

    /// The older side and a missing value are both `false`.
    #[test]
    fn older_or_unknown_is_not_newer() {
        let two = TimestampTolerance::from_secs(2);
        assert!(!two.is_newer(at(100), at(200)));
        assert!(!two.is_newer(None, at(100)));
        assert!(!two.is_newer(at(100), None));
        assert!(!two.is_newer(None, None));
    }
}
