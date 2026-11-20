//! Utilities that convert MS-DOS format date-times to `SystemTime`.
//!
//! The date-times stored by ZIP / RAR / CAB / LZH (level 0/1) are in **MS-DOS format**, i.e. a
//! "local wall clock" that carries no time zone information. Windows Explorer displays it as local
//! time as is, so this app follows the same convention (#1154).
//!
//! If it were treated as UTC, the display side (`item_model`) would convert it again to
//! `DateTime<Local>` and the time would look ahead by the time zone offset.
//!
//! The `VT_DATE` of a WPD (MTP) device is the same kind of zone-less wall clock and goes through
//! [`dos_local_to_system_time`] as well (#3062).
//!
//! Formats whose source data is UTC-based, such as 7z (Windows FILETIME), tar / gz (Unix epoch
//! seconds) and ISO (with a GMT offset), are out of scope; each provider handles them as they are.

use chrono::{
    DateTime, Datelike, Local, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta,
    TimeZone, Timelike,
};
use std::time::SystemTime;

/// The step size (in minutes) used when resolving a wall clock that does not exist at the start of
/// DST by moving it forward.
///
/// It is 15 minutes so that it also fits transitions shorter than an hour, such as the 30-minute
/// gap of Lord Howe Island.
const DST_GAP_STEP_MINUTES: i64 = 15;

/// The upper limit (in minutes) of moving forward a wall clock that does not exist at the start of
/// DST.
///
/// Even the largest real time zone transition fits within 2 hours.
const DST_GAP_MAX_MINUTES: i64 = 120;

/// Converts a MS-DOS format date-time, which carries no time zone information, to `SystemTime` as
/// **local time**.
///
/// How DST folds are handled:
///
/// - [`LocalResult::Ambiguous`] (the same wall clock appears twice when DST ends) → the **earlier
///   one** (the offset before the transition) is taken.
/// - [`LocalResult::None`] (the wall clock is skipped and does not exist when DST starts) → it is
///   moved forward in 15-minute steps by up to 2 hours, and the first time that resolves is taken.
///   This gives the same result as shifting by the length of the gap. It is a measure so that
///   there is no route that silently returns `None` and loses the modification time; `None` is
///   returned only when nothing resolves up to the limit.
pub fn dos_local_to_system_time(naive: NaiveDateTime) -> Option<SystemTime> {
    resolve_in_time_zone(&Local, naive)
}

/// Converts already-decomposed MS-DOS date-time fields to `SystemTime` as **local time**.
///
/// Folds are handled the same way as in [`dos_local_to_system_time`].
pub fn dos_ymd_hms_to_system_time(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Option<SystemTime> {
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let time = NaiveTime::from_hms_opt(hour, minute, second)?;
    dos_local_to_system_time(NaiveDateTime::new(date, time))
}

/// Converts a MS-DOS date/time bit string (the upper 16 bits are the date, the lower 16 bits are
/// the time) to `SystemTime` as **local time**.
///
/// All bits 0 means "no date-time", so it returns `None`.
/// Folds are handled the same way as in [`dos_local_to_system_time`].
pub fn dos_bits_to_system_time(dos_datetime: u32) -> Option<SystemTime> {
    if dos_datetime == 0 {
        return None;
    }
    let second = (dos_datetime & 0x1f) * 2;
    let minute = (dos_datetime >> 5) & 0x3f;
    let hour = (dos_datetime >> 11) & 0x1f;
    let day = (dos_datetime >> 16) & 0x1f;
    let month = (dos_datetime >> 21) & 0x0f;
    let year = ((dos_datetime >> 25) & 0x7f) as i32 + 1980;

    dos_ymd_hms_to_system_time(year, month, day, hour, minute, second)
}

/// The inverse of [`dos_local_to_system_time`]. Turns a `SystemTime` into a **local wall clock**
/// and packs it into the MS-DOS `(date, time)` bit strings (16 bits each).
///
/// Seconds are truncated to 2-second units. Years before 1980 and after 2107, which the MS-DOS
/// format cannot represent, give `None`. It is the counterpart that lets the writing side (adding
/// to an archive, changing the date-time) store with the same "local wall clock" convention as the
/// reading side (#1154).
pub fn system_time_to_dos_local(t: SystemTime) -> Option<(u16, u16)> {
    let local = DateTime::<Local>::from(t);
    let year = local.year();
    if !(1980..=2107).contains(&year) {
        return None;
    }
    let date = (((year - 1980) as u16) << 9) | ((local.month() as u16) << 5) | local.day() as u16;
    let time = ((local.hour() as u16) << 11)
        | ((local.minute() as u16) << 5)
        | (local.second() / 2) as u16;
    Some((date, time))
}

/// Resolves a wall clock to a point in time in the given time zone.
///
/// The DST fold convention is implemented here. Tests run only in the development machine's time
/// zone (JST, no DST), so the tests pass a test time zone that has DST in place of `Local`.
fn resolve_in_time_zone<Tz: TimeZone>(tz: &Tz, naive: NaiveDateTime) -> Option<SystemTime> {
    let mut shift_minutes = 0i64;
    loop {
        let candidate = naive.checked_add_signed(TimeDelta::minutes(shift_minutes))?;
        match tz.from_local_datetime(&candidate) {
            LocalResult::Single(dt) => return Some(SystemTime::from(dt)),
            LocalResult::Ambiguous(earliest, _) => return Some(SystemTime::from(earliest)),
            LocalResult::None => {
                shift_minutes += DST_GAP_STEP_MINUTES;
                if shift_minutes > DST_GAP_MAX_MINUTES {
                    return None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Datelike, FixedOffset, Timelike, Utc};

    /// Turns a `SystemTime` back into a local wall clock. The same conversion as the display side
    /// (`item_model`).
    fn to_local(t: SystemTime) -> DateTime<Local> {
        DateTime::<Local>::from(t)
    }

    /// Tests run only in the time zone of the machine running them
    /// (docs/dev/development/testing_strategy.md, "Time zone and code page"), so this verifies
    /// "the input wall clock == the local wall clock" rather than "what hour it is in UTC".
    #[test]
    fn dos_local_keeps_the_wall_clock_in_local_time() {
        let naive = NaiveDate::from_ymd_opt(2026, 7, 30)
            .unwrap()
            .and_hms_opt(18, 45, 0)
            .unwrap();
        let local = to_local(dos_local_to_system_time(naive).expect("should convert"));

        assert_eq!(local.year(), 2026);
        assert_eq!(local.month(), 7);
        assert_eq!(local.day(), 30);
        assert_eq!(local.hour(), 18);
        assert_eq!(local.minute(), 45);
        assert_eq!(local.second(), 0);
    }

    #[test]
    fn dos_ymd_hms_keeps_the_wall_clock_in_local_time() {
        let local =
            to_local(dos_ymd_hms_to_system_time(2024, 1, 1, 12, 0, 0).expect("should convert"));

        assert_eq!(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2024-01-01 12:00:00"
        );
    }

    #[test]
    fn dos_bits_decodes_fields_and_keeps_the_wall_clock() {
        // Build 1985-01-01 09:00:00 as a MS-DOS bit string
        // date: (1985-1980) << 9 | 1 << 5 | 1, time: 9 << 11
        let dos = (((5u32 << 9) | (1 << 5) | 1) << 16) | (9u32 << 11);
        let local = to_local(dos_bits_to_system_time(dos).expect("should convert"));

        assert_eq!(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "1985-01-01 09:00:00"
        );
    }

    /// The MS-DOS seconds field is in 2-second units (twice the stored value is the actual
    /// seconds).
    #[test]
    fn dos_bits_seconds_field_is_two_second_resolution() {
        // 2000-06-15 13:30:44 → the seconds field is 22
        let dos = (((20u32 << 9) | (6 << 5) | 15) << 16) | (13u32 << 11) | (30 << 5) | 22;
        let local = to_local(dos_bits_to_system_time(dos).expect("should convert"));

        assert_eq!(
            local.format("%Y-%m-%d %H:%M:%S").to_string(),
            "2000-06-15 13:30:44"
        );
    }

    #[test]
    fn dos_bits_zero_means_no_timestamp() {
        assert_eq!(dos_bits_to_system_time(0), None);
    }

    #[test]
    fn invalid_date_fields_are_rejected() {
        // Month 13 / day 32 do not exist
        assert_eq!(dos_ymd_hms_to_system_time(2026, 13, 1, 0, 0, 0), None);
        assert_eq!(dos_ymd_hms_to_system_time(2026, 1, 32, 0, 0, 0), None);
        // Hour 24 does not exist either
        assert_eq!(dos_ymd_hms_to_system_time(2026, 1, 1, 24, 0, 0), None);
    }

    /// The inverse conversion is symmetric with the reading side: bit string → `SystemTime` → bit
    /// string returns the original.
    #[test]
    fn system_time_to_dos_local_round_trips_with_dos_local_to_system_time() {
        // 2000-06-15 13:30:44 (seconds are a value that fits in 2-second units)
        let naive = NaiveDate::from_ymd_opt(2000, 6, 15)
            .unwrap()
            .and_hms_opt(13, 30, 44)
            .unwrap();
        let t = dos_local_to_system_time(naive).expect("should convert");
        let (date, time) = system_time_to_dos_local(t).expect("should convert");

        assert_eq!(date, ((20u16 << 9) | (6 << 5) | 15));
        assert_eq!(time, ((13u16 << 11) | (30 << 5) | 22));
        let back = dos_bits_to_system_time(((date as u32) << 16) | time as u32).unwrap();
        assert_eq!(back, t);
    }

    /// Odd seconds are truncated to 2-second units.
    #[test]
    fn system_time_to_dos_local_truncates_odd_seconds() {
        let naive = NaiveDate::from_ymd_opt(2024, 1, 1)
            .unwrap()
            .and_hms_opt(12, 0, 59)
            .unwrap();
        let t = dos_local_to_system_time(naive).unwrap();
        let (_, time) = system_time_to_dos_local(t).unwrap();
        assert_eq!(time & 0x1f, 29);
    }

    /// Years before 1980 and after 2107 cannot be represented in the MS-DOS format.
    #[test]
    fn system_time_to_dos_local_rejects_out_of_range_years() {
        let before = NaiveDate::from_ymd_opt(1979, 12, 31)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let after = NaiveDate::from_ymd_opt(2108, 1, 2)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        assert_eq!(
            system_time_to_dos_local(dos_local_to_system_time(before).unwrap()),
            None
        );
        assert_eq!(
            system_time_to_dos_local(dos_local_to_system_time(after).unwrap()),
            None
        );
        assert_eq!(system_time_to_dos_local(SystemTime::UNIX_EPOCH), None);
    }

    // --- DST fold convention ---
    //
    // `Local` on the development machine (JST) has no DST, so the fold convention is verified
    // with the test time zone below.

    /// A test time zone with standard time UTC+0 that moves ahead by `gap_minutes` in summer time.
    ///
    /// - Summer time starts: 2026-03-29 01:00 UTC (`gap_minutes` from local 01:00 do not exist)
    /// - Summer time ends: 2026-10-25 01:00 UTC (`gap_minutes` from local 01:00 appear twice)
    #[derive(Clone, Debug)]
    struct TestDst {
        gap_minutes: i64,
    }

    impl TestDst {
        fn std_offset(&self) -> FixedOffset {
            FixedOffset::east_opt(0).unwrap()
        }

        fn dst_offset(&self) -> FixedOffset {
            FixedOffset::east_opt((self.gap_minutes * 60) as i32).unwrap()
        }

        /// The instant summer time starts (UTC).
        fn dst_start_utc() -> NaiveDateTime {
            NaiveDate::from_ymd_opt(2026, 3, 29)
                .unwrap()
                .and_hms_opt(1, 0, 0)
                .unwrap()
        }

        /// The instant summer time ends (UTC).
        fn dst_end_utc() -> NaiveDateTime {
            NaiveDate::from_ymd_opt(2026, 10, 25)
                .unwrap()
                .and_hms_opt(1, 0, 0)
                .unwrap()
        }
    }

    impl TimeZone for TestDst {
        type Offset = FixedOffset;

        fn from_offset(offset: &FixedOffset) -> Self {
            TestDst {
                gap_minutes: i64::from(offset.local_minus_utc()) / 60,
            }
        }

        fn offset_from_local_date(&self, _local: &NaiveDate) -> LocalResult<FixedOffset> {
            LocalResult::Single(self.std_offset())
        }

        fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<FixedOffset> {
            let gap = TimeDelta::minutes(self.gap_minutes);
            // The boundary reached still in standard time (local 01:00)
            let gap_start = Self::dst_start_utc();
            let gap_end = gap_start + gap;
            let ambiguous_start = Self::dst_end_utc();
            let ambiguous_end = ambiguous_start + gap;

            if *local < gap_start {
                LocalResult::Single(self.std_offset())
            } else if *local < gap_end {
                // A wall clock that is skipped and does not exist
                LocalResult::None
            } else if *local < ambiguous_start {
                LocalResult::Single(self.dst_offset())
            } else if *local < ambiguous_end {
                // A wall clock that appears twice. The earlier one (the summer time side) is
                // returned first
                LocalResult::Ambiguous(self.dst_offset(), self.std_offset())
            } else {
                LocalResult::Single(self.std_offset())
            }
        }

        fn offset_from_utc_date(&self, _utc: &NaiveDate) -> FixedOffset {
            self.std_offset()
        }

        fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
            if *utc >= Self::dst_start_utc() && *utc < Self::dst_end_utc() {
                self.dst_offset()
            } else {
                self.std_offset()
            }
        }
    }

    fn utc_string(t: SystemTime) -> String {
        DateTime::<Utc>::from(t)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string()
    }

    /// A wall clock that appears twice when DST ends takes the earlier one (the offset before the
    /// transition).
    #[test]
    fn ambiguous_wall_clock_resolves_to_the_earliest_instant() {
        let tz = TestDst { gap_minutes: 60 };
        let naive = NaiveDate::from_ymd_opt(2026, 10, 25)
            .unwrap()
            .and_hms_opt(1, 30, 0)
            .unwrap();

        // The earlier one = the summer time (+01:00) side → UTC 00:30
        assert_eq!(
            utc_string(resolve_in_time_zone(&tz, naive).expect("should resolve")),
            "2026-10-25 00:30:00"
        );
    }

    /// A wall clock that does not exist when DST starts is resolved by moving it forward (a
    /// 1-hour gap).
    #[test]
    fn nonexistent_wall_clock_is_shifted_forward_over_a_one_hour_gap() {
        let tz = TestDst { gap_minutes: 60 };
        let naive = NaiveDate::from_ymd_opt(2026, 3, 29)
            .unwrap()
            .and_hms_opt(1, 30, 0)
            .unwrap();

        // Resolves at 01:30 → 01:45 → 02:00. It is summer time (+01:00), so UTC 01:00
        assert_eq!(
            utc_string(resolve_in_time_zone(&tz, naive).expect("should resolve")),
            "2026-03-29 01:00:00"
        );
    }

    /// A 30-minute gap (equivalent to Lord Howe Island) also resolves in 15-minute steps.
    #[test]
    fn nonexistent_wall_clock_is_shifted_forward_over_a_half_hour_gap() {
        let tz = TestDst { gap_minutes: 30 };
        let naive = NaiveDate::from_ymd_opt(2026, 3, 29)
            .unwrap()
            .and_hms_opt(1, 15, 0)
            .unwrap();

        // Resolves at 01:15 → 01:30. It is summer time (+00:30), so UTC 01:00
        assert_eq!(
            utc_string(resolve_in_time_zone(&tz, naive).expect("should resolve")),
            "2026-03-29 01:00:00"
        );
    }

    /// A gap beyond the limit (2 hours) cannot be resolved and gives `None`.
    #[test]
    fn nonexistent_wall_clock_beyond_the_limit_gives_none() {
        let tz = TestDst { gap_minutes: 180 };
        let naive = NaiveDate::from_ymd_opt(2026, 3, 29)
            .unwrap()
            .and_hms_opt(1, 30, 0)
            .unwrap();

        assert_eq!(resolve_in_time_zone(&tz, naive), None);
    }

    /// An ordinary wall clock that falls in neither a gap nor an overlap resolves as it is.
    #[test]
    fn ordinary_wall_clock_resolves_without_shifting() {
        let tz = TestDst { gap_minutes: 60 };
        let naive = NaiveDate::from_ymd_opt(2026, 7, 30)
            .unwrap()
            .and_hms_opt(18, 45, 0)
            .unwrap();

        // Within the summer time (+01:00) period → UTC 17:45
        assert_eq!(
            utc_string(resolve_in_time_zone(&tz, naive).expect("should resolve")),
            "2026-07-30 17:45:00"
        );
    }
}
