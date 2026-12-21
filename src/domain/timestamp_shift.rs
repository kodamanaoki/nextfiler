//! A relative shift of timestamps (#1465). It represents a specification that **shifts by a fixed
//! amount relative to the original date and time**, like correcting the clock drift of a digital
//! camera.
//!
//! # Syntax
//!
//! ```text
//! [±]Y:M:D [±]H:M:S    2 groups = date part + time part
//! [±]H:M:S             1 group  = time part only
//! ```
//!
//! The sign is attached **per group**, and if omitted it is `+`. Each group always has exactly 3
//! elements, and it is not read if elements are missing or extra (it cannot be decided whether
//! `1:30` is read as "1 minute 30 seconds" or "1 hour 30 minutes" — whichever way it falls, half of
//! the users would silently shift by a different amount, so the number of elements is fixed and the
//! rest rejected).
//!
//! One group is read as the **time part** because what one wants to shift when correcting clock
//! drift is almost always hours, minutes and seconds, and it is also consistent with Directory
//! Opus's Time Shifting (`+1:30:00` = advance by 1 hour 30 minutes).
//!
//! # Conventions of application
//!
//! Years, months and days are **calendar additions**, and hours, minutes and seconds are **absolute
//! time additions**.
//!
//! - If the day does not exist after moving the year and month, it is **rounded to the end of the
//!   month** (one month after 1/31 is 2/28, or 2/29 in a leap year). This is the same convention as
//!   when [`DateTimeField`](crate::presentation::components::date_time_field) moves the year and
//!   month with the up/down keys, so that two kinds of rounding do not get mixed within the same
//!   dialog.
//! - "Go back one day" means **the same time on the previous day**, not 24 hours. In regions with
//!   daylight saving time the two differ by one hour, so the side that adds as a calendar day is
//!   taken.
//! - Conversely, hours, minutes and seconds are added in absolute time. "Advance by one hour" is
//!   exactly the correction of clock drift, and it is useless if it becomes something other than one
//!   hour because of the calendar.
//!
//! # Single source
//!
//! The interpretation of the spelling ([`TimestampShift::parse`]) and the application
//! ([`TimestampShift::apply`]) are held only here. The dialog just passes the string of the input
//! field, and the applying side just passes the old date and time of each item, and neither writes
//! calendar calculations.

use chrono::{DateTime, Datelike, Days, Local, Months, TimeDelta, TimeZone};
use std::time::SystemTime;

/// The maximum value that can be written in one element.
///
/// The limit itself has no meaning; it exists so that **a specification with the digits mixed up
/// does not become an accident** (the same role as
/// [`split_size::MAX_PARTS`](crate::domain::split_size::MAX_PARTS)). With 4 digits, realistic
/// specifications pass for both years and seconds, and there is also no room for the internal
/// addition to overflow i64.
pub const MAX_COMPONENT: u32 = 9999;

/// The earliest instant accepted as the result of application, in seconds from the UNIX epoch:
/// 1601-01-01 00:00 **UTC**.
///
/// The epoch of the Windows file time (`FILETIME`) is 1601-01-01 UTC, and a date and time before
/// this cannot be written in the first place; on Windows a `SystemTime` cannot hold it either, and
/// chrono's conversion panics. The limit is an instant, not a year of the local calendar: in a time
/// zone ahead of UTC, the first hours of 1601 in local time are still 1600 in UTC (#3453).
pub const MIN_UNIX_SECONDS: i64 = -11_644_473_600;

/// The lower limit of the year (CE) of the local calendar accepted as the result of application.
///
/// The same as the lower limit that the date-time picker (`DateTimeField`) accepts, for the same
/// reason as [`MAX_YEAR`]. It is checked **together with** [`MIN_UNIX_SECONDS`]: in a time zone
/// behind UTC, the first hours of 1601 UTC are still 1600 in local time, which could be written
/// but not shown in the dialog.
pub const MIN_YEAR: i32 = 1601;

/// The upper limit of the year (CE) accepted as the result of application.
///
/// The same as the upper limit that the date-time picker (`DateTimeField`) accepts. Even if a result
/// beyond this could be written, the dialog could neither display nor edit it, and nothing could be
/// done until it is brought back with Undo.
pub const MAX_YEAR: i32 = 9999;

/// A relative shift amount (#1465).
///
/// Years and months are folded into a number of months, and hours, minutes and seconds into a
/// number of seconds — there is one sign per group, so there is no point in holding the elements
/// within a group separately. Only the days are independent because the calendar addition involves
/// rounding to the end of the month ([`Self::apply`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TimestampShift {
    /// The number of months folded from the years and months of the date part (signed).
    months: i64,
    /// The number of days of the date part (signed).
    days: i64,
    /// The number of seconds folded from the time part (signed).
    seconds: i64,
}

impl TimestampShift {
    /// Reads the spelling of the input field. A spelling that cannot be read is `None` (the reasons
    /// are not distinguished — the wording shown on the screen is a single guide to the format, and
    /// even if we said which part is wrong, the place to retype is the same input field).
    pub fn parse(text: &str) -> Option<Self> {
        // Groups are separated by whitespace. Leave it to `split_whitespace` so that a separator
        // that is a full-width space can also be read.
        let groups: Vec<&str> = text.split_whitespace().collect();
        let (date, time) = match groups.as_slice() {
            [time] => (None, *time),
            [date, time] => (Some(*date), *time),
            _ => return None,
        };

        let (months, days) = match date {
            Some(group) => {
                let (sign, [years, months, days]) = parse_group(group)?;
                (
                    sign * (i64::from(years) * 12 + i64::from(months)),
                    sign * i64::from(days),
                )
            }
            None => (0, 0),
        };
        let (sign, [hours, minutes, seconds]) = parse_group(time)?;
        let seconds =
            sign * (i64::from(hours) * 3600 + i64::from(minutes) * 60 + i64::from(seconds));

        Some(Self {
            months,
            days,
            seconds,
        })
    }

    /// Whether this is a specification that moves nothing. Even a spelling that could be read,
    /// `0:0:0 0:0:0` is not a change, so the submitting side is given the means to stop early, the
    /// same as when "not a single kind is checked".
    pub fn is_zero(&self) -> bool {
        self.months == 0 && self.days == 0 && self.seconds == 0
    }

    /// Shifts `base` by this amount. A result outside the representable range (from the later of
    /// [`MIN_UNIX_SECONDS`] and the local [`MIN_YEAR`] to the end of [`MAX_YEAR`]) and **a time that does not exist in that
    /// region** (the hour skipped by daylight saving time) give `None`. For the side where the
    /// same time occurs twice, the earlier one is taken and passed through ([`resolve_local`]).
    ///
    /// The order of application is year/month → day → hours/minutes/seconds. The year and month are
    /// moved first and rounded to the end of the month before the day is added, so "one month and
    /// one day later" becomes "the day after the date of the next month rounded to its end".
    pub fn apply(&self, base: SystemTime) -> Option<SystemTime> {
        let dt: DateTime<Local> = base.into();
        Some(self.apply_at(dt)?.into())
    }

    /// The body of [`Self::apply`]. It takes the time zone as a type, so the behavior of a region
    /// with daylight saving time can be measured from tests (the time zone of the development machine
    /// is Japan = no daylight saving time, so with `Local` as is, the branches before and after the
    /// switch are never passed through).
    fn apply_at<Tz: TimeZone>(&self, dt: DateTime<Tz>) -> Option<DateTime<Tz>> {
        let dt = add_months(dt, self.months)?;
        let dt = add_days(dt, self.days)?;
        let dt = dt.checked_add_signed(TimeDelta::try_seconds(self.seconds)?)?;

        // The lower limit is checked both as an instant and as a local year: the local year alone
        // let the first hours of 1601 through in a time zone ahead of UTC, and the conversion in
        // `apply` panicked (#3453); the instant alone lets local 1600 through behind UTC, which
        // the picker cannot show.
        if dt.timestamp() < MIN_UNIX_SECONDS || dt.year() < MIN_YEAR || dt.year() > MAX_YEAR {
            return None;
        }
        Some(dt)
    }
}

/// Splits one group (`[±]a:b:c`) into a sign and 3 elements.
fn parse_group(group: &str) -> Option<(i64, [u32; 3])> {
    let (sign, rest) = match group.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, group.strip_prefix('+').unwrap_or(group)),
    };

    let mut parts = rest.split(':');
    let mut values = [0u32; 3];
    for slot in values.iter_mut() {
        let part = parts.next()?;
        // `parse` lets a leading `+` or whitespace through, so first confirm that it is digits only.
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let value: u32 = part.parse().ok()?;
        if value > MAX_COMPONENT {
            return None;
        }
        *slot = value;
    }
    // If there is a 4th element, do not read it (`1:2:3:4` is not silently treated as the first 3).
    if parts.next().is_some() {
        return None;
    }

    Some((sign, values))
}

/// Adds calendar months (subtracts if negative). A day that does not exist is rounded to the end of
/// the month (the convention of chrono's `Months`).
fn add_months<Tz: TimeZone>(dt: DateTime<Tz>, months: i64) -> Option<DateTime<Tz>> {
    if months == 0 {
        return Some(dt);
    }
    let count = Months::new(u32::try_from(months.unsigned_abs()).ok()?);
    let naive = if months < 0 {
        dt.naive_local().checked_sub_months(count)
    } else {
        dt.naive_local().checked_add_months(count)
    }?;
    resolve_local(&dt.timezone(), naive)
}

/// Adds calendar days (subtracts if negative). "The same time on the next day", not 24 hours.
fn add_days<Tz: TimeZone>(dt: DateTime<Tz>, days: i64) -> Option<DateTime<Tz>> {
    if days == 0 {
        return Some(dt);
    }
    let count = Days::new(days.unsigned_abs());
    let naive = if days < 0 {
        dt.naive_local().checked_sub_days(count)
    } else {
        dt.naive_local().checked_add_days(count)
    }?;
    resolve_local(&dt.timezone(), naive)
}

/// Turns a wall-clock time decided on the calendar back into local time.
///
/// **A time that appears twice takes the earlier one, and only a time that truly does not exist
/// gives `None`.** The `.single()` that chrono's `checked_add_days` and the like call internally
/// returns `None` even on the side where daylight saving time falls back (the hour in which the
/// same time occurs twice). Used as is, only the photos taken in that hour would be silently
/// excluded as "items that cannot be shifted" — **that moment really exists**, so there is no reason
/// to refuse it.
///
/// **Going through the wall clock is allowed only when a calendar component is actually moved.** If
/// it is solved again from `naive_local()` without moving anything, a moment that was in the
/// **second half** of an ambiguous hour is wound back one hour into the first half — with a shift of
/// the time part only (`+0:30:00`), "advance by 30 minutes" can become "go back 30 minutes". That is
/// why [`add_months`] / [`add_days`] pass 0 straight through (chrono's own `checked_add_days` also
/// returns early for `Days::new(0)` for the same reason).
fn resolve_local<Tz: TimeZone>(tz: &Tz, naive: chrono::NaiveDateTime) -> Option<DateTime<Tz>> {
    tz.from_local_datetime(&naive).earliest()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, MappedLocalTime, TimeZone, Timelike};

    /// Builds a `SystemTime` from local time (the base date and time of the tests).
    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> SystemTime {
        Local
            .with_ymd_and_hms(y, mo, d, h, mi, s)
            .single()
            .expect("cannot build the base date and time")
            .into()
    }

    /// Turns a `SystemTime` back into local year/month/day/hour/minute/second (for comparison).
    fn parts(t: SystemTime) -> (i32, u32, u32, u32, u32, u32) {
        let dt: DateTime<Local> = t.into();
        (
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
        )
    }

    /// The test idiom: apply a spelling that could be read to a base date and time and look at the
    /// result.
    fn shifted(expr: &str, base: SystemTime) -> (i32, u32, u32, u32, u32, u32) {
        let shift = TimestampShift::parse(expr).unwrap_or_else(|| panic!("cannot read {expr}"));
        parts(
            shift
                .apply(base)
                .unwrap_or_else(|| panic!("cannot apply {expr}")),
        )
    }

    /// Example 1 of Issue #1465. **With one group, it is read as the time part.**
    #[test]
    fn a_single_group_is_the_time_part() {
        assert_eq!(
            shifted("+1:30:00", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 30, 11, 30, 0),
            "reading one group as the date part would give 1 year and 30 months later"
        );
    }

    /// Example 2 of Issue #1465. **With two groups, it is the date part + the time part**, and
    /// `-0:0:1 0:0:0` goes back one day.
    #[test]
    fn two_groups_are_the_date_part_then_the_time_part() {
        assert_eq!(
            shifted("-0:0:1 0:0:0", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 29, 10, 0, 0)
        );
    }

    /// The sign is independent per group. One can write "go back the date part and advance the time
    /// part".
    #[test]
    fn each_group_carries_its_own_sign() {
        assert_eq!(
            shifted("-0:0:1 +2:0:0", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 29, 12, 0, 0)
        );
    }

    /// If the sign is omitted, it is the forward side.
    #[test]
    fn the_sign_defaults_to_forward() {
        assert_eq!(
            shifted("0:0:1 0:0:0", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 31, 10, 0, 0)
        );
    }

    /// A year is folded as 12 months and moves together with the month under one sign.
    #[test]
    fn years_and_months_move_together_under_one_sign() {
        assert_eq!(
            shifted("-1:2:0 0:0:0", at(2026, 8, 30, 10, 0, 0)),
            (2025, 6, 30, 10, 0, 0)
        );
    }

    /// If the day does not exist after moving the year and month, it is **rounded to the end of the
    /// month** (the same convention as `DateTimeField`).
    #[test]
    fn the_day_is_clamped_to_the_end_of_the_month() {
        assert_eq!(
            shifted("0:1:0 0:0:0", at(2026, 1, 31, 10, 0, 0)),
            (2026, 2, 28, 10, 0, 0)
        );
    }

    /// In a leap year the rounding target is 2/29.
    #[test]
    fn the_clamp_follows_the_leap_year() {
        assert_eq!(
            shifted("0:1:0 0:0:0", at(2024, 1, 31, 10, 0, 0)),
            (2024, 2, 29, 10, 0, 0)
        );
    }

    /// Round the year and month first and then add the day (in the reverse order it is off by one
    /// day).
    #[test]
    fn the_month_is_applied_before_the_day() {
        assert_eq!(
            shifted("0:1:1 0:0:0", at(2026, 1, 31, 10, 0, 0)),
            (2026, 3, 1, 10, 0, 0),
            "1/31 → (rounded to the end of the month) 2/28 → the next day 3/1"
        );
    }

    /// Hours, minutes and seconds carry over past the date.
    #[test]
    fn the_time_part_carries_into_the_date() {
        assert_eq!(
            shifted("0:0:0 25:0:0", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 31, 11, 0, 0)
        );
    }

    /// A correction of seconds alone (the typical clock drift).
    #[test]
    fn seconds_alone_move_the_clock() {
        assert_eq!(
            shifted("-0:0:37", at(2026, 8, 30, 10, 0, 0)),
            (2026, 8, 30, 9, 59, 23)
        );
    }

    /// All zeros means "no change". It can be read, but the submitting side can stop early.
    #[test]
    fn an_all_zero_shift_is_readable_and_reports_itself_as_no_change() {
        let shift = TimestampShift::parse("0:0:0 0:0:0").expect("all zeros can be read");
        assert!(shift.is_zero());
        let base = at(2026, 8, 30, 10, 0, 0);
        assert_eq!(shift.apply(base), Some(base));
    }

    /// Spellings that cannot be read. **The number of elements is fixed**, so an abbreviation such as
    /// `1:30` is not accepted.
    #[test]
    fn a_malformed_expression_is_refused() {
        for expr in [
            "",                  // blank
            "   ",               // whitespace only
            "1:30",    // too few elements (cannot decide between 1 min 30 s and 1 h 30 min)
            "1:2:3:4", // too many elements
            "1:2:3 4:5:6 7:8:9", // too many groups
            "1:2:",    // an empty element
            ":1:2",    // the first element is empty
            "a:b:c",   // not digits
            "1:2:-3",  // the sign is only at the head of a group
            "1:2:+3",
            "1: 2:3", // whitespace inside an element (the group splits and the element count no longer fits)
            "10000:0:0", // over the limit
            "0:0:0 10000:0:0",
            "--1:2:3",
            "+-1:2:3",
        ] {
            assert!(
                TimestampShift::parse(expr).is_none(),
                "{expr:?} was unexpectedly accepted"
            );
        }
    }

    /// A result outside the representable range is not applied (even if it could be written, it
    /// could not be fixed).
    #[test]
    fn a_result_outside_the_representable_range_is_refused() {
        let shift = TimestampShift::parse("9999:0:0 0:0:0").expect("can be read");
        assert_eq!(
            shift.apply(at(2026, 8, 30, 10, 0, 0)),
            None,
            "a result beyond the upper limit ({MAX_YEAR}) must not be returned"
        );

        let back = TimestampShift::parse("-9999:0:0 0:0:0").expect("can be read");
        assert_eq!(
            back.apply(at(2026, 8, 30, 10, 0, 0)),
            None,
            "a result below the lower limit (1601 UTC) must not be returned"
        );
    }

    /// The lower limit is 1601-01-01 00:00 **UTC**, not the year 1601 of the local calendar
    /// (#3453). In UTC+9, 1601-01-01 08:59 local is still 1600 in UTC and must be refused, while
    /// 09:00 local is the epoch itself and passes. With the check on the local year, 08:59 passed
    /// and the conversion to `SystemTime` panicked.
    #[test]
    fn a_result_before_the_filetime_epoch_in_utc_is_refused() {
        let tz = FixedOffset::east_opt(9 * 3600).expect("UTC+9");
        let base = tz
            .with_ymd_and_hms(1601, 1, 2, 9, 0, 0)
            .single()
            .expect("the base");

        let to_0859 = TimestampShift::parse("-0:0:1 -0:1:0").expect("can be read");
        assert_eq!(
            to_0859.apply_at(base),
            None,
            "1601-01-01 08:59 in UTC+9 is before the FILETIME epoch"
        );

        let to_0900 = TimestampShift::parse("-0:0:1 0:0:0").expect("can be read");
        assert_eq!(
            to_0900.apply_at(base).map(|dt| dt.timestamp()),
            Some(MIN_UNIX_SECONDS),
            "1601-01-01 09:00 in UTC+9 is the FILETIME epoch and is still applied"
        );
    }

    /// Behind UTC the local year is the binding limit: in UTC-5, local 1600-12-31 20:00 is
    /// already 1601 in UTC but cannot be shown in the picker, so it is refused, while local
    /// 1601-01-01 00:00 passes.
    #[test]
    fn a_result_in_the_local_year_1600_is_refused_behind_utc() {
        let tz = FixedOffset::west_opt(5 * 3600).expect("UTC-5");
        let base = tz
            .with_ymd_and_hms(2025, 12, 31, 20, 0, 0)
            .single()
            .expect("the base");
        let back = TimestampShift::parse("-425:0:0 0:0:0").expect("can be read");
        assert_eq!(back.apply_at(base), None, "local 1600 must be refused");

        let to_1601 = TimestampShift::parse("-425:0:0 4:0:0").expect("can be read");
        assert_eq!(
            to_1601
                .apply_at(base)
                .map(|dt| (dt.year(), dt.month(), dt.day(), dt.hour())),
            Some((1601, 1, 1, 0)),
            "local 1601-01-01 00:00 is still applied"
        );
    }

    /// `apply` itself (with the machine's time zone) does not panic for a result at local
    /// 1601-01-01 00:00 (#3453): the example of the Issue, 2026-01-01 08:00 shifted back by 425
    /// years. Whether that is before the epoch depends on the machine's offset, so the expected
    /// value is taken from it. The development machine is UTC+9, where this used to panic.
    #[test]
    fn apply_does_not_panic_in_the_first_hours_of_1601() {
        let shift = TimestampShift::parse("-425:0:0 0:0:0").expect("can be read");
        let result = shift.apply(at(2026, 1, 1, 8, 0, 0));
        let local = Local
            .with_ymd_and_hms(1601, 1, 1, 8, 0, 0)
            .single()
            .expect("1601-01-01 08:00 local");
        if local.timestamp() < MIN_UNIX_SECONDS {
            assert_eq!(result, None, "before the epoch in UTC, so refused");
        } else {
            assert_eq!(result.map(parts), Some((1601, 1, 1, 8, 0, 0)));
        }
    }

    /// Just inside the boundary passes (the range check must not be too broad).
    #[test]
    fn the_edge_of_the_range_is_still_applied() {
        let shift = TimestampShift::parse("1:0:0 0:0:0").expect("can be read");
        assert_eq!(
            shift.apply(at(9998, 6, 15, 10, 0, 0)).map(parts),
            Some((9999, 6, 15, 10, 0, 0))
        );
    }

    // ─── A region with daylight saving time (a time zone for verification) ───────────────
    //
    // The time zone of the development machine is Japan = no daylight saving time, so with `Local`
    // as is, the branches before and after the switch are never passed through. This is a **place
    // where "it is green in Japan, therefore it is correct" cannot be said**, so the region itself
    // is plugged in as a type and measured ([`TimestampShift::apply_at`]).

    /// The standard-time offset (seconds). Equivalent to EST of US Eastern.
    const STANDARD_OFFSET: i32 = -5 * 3600;
    /// The daylight-saving-time offset (seconds). Equivalent to EDT.
    const DAYLIGHT_OFFSET: i32 = -4 * 3600;

    /// A time zone for verification imitating a region with daylight saving time. It has only the
    /// switches of 2026.
    ///
    /// - Forward: 2026-03-08 07:00 UTC (local 02:00 → 03:00. **02:00 to 03:00 does not exist**)
    /// - Back: 2026-11-01 06:00 UTC (local 02:00 → 01:00. **01:00 to 02:00 occurs twice**)
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct DstZone;

    impl DstZone {
        fn standard() -> FixedOffset {
            FixedOffset::east_opt(STANDARD_OFFSET).expect("the standard-time offset")
        }

        fn daylight() -> FixedOffset {
            FixedOffset::east_opt(DAYLIGHT_OFFSET).expect("the daylight-saving-time offset")
        }

        fn naive(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> chrono::NaiveDateTime {
            chrono::NaiveDate::from_ymd_opt(y, mo, d)
                .and_then(|date| date.and_hms_opt(h, mi, 0))
                .expect("the date and time of the boundary")
        }
    }

    impl TimeZone for DstZone {
        type Offset = FixedOffset;

        fn from_offset(_offset: &FixedOffset) -> Self {
            DstZone
        }

        fn offset_from_local_date(
            &self,
            _local: &chrono::NaiveDate,
        ) -> MappedLocalTime<FixedOffset> {
            // The date-only API is not used in this test.
            MappedLocalTime::Single(Self::standard())
        }

        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> MappedLocalTime<FixedOffset> {
            if *local >= Self::naive(2026, 3, 8, 2, 0) && *local < Self::naive(2026, 3, 8, 3, 0) {
                // The skipped hour. This wall-clock time does not exist.
                return MappedLocalTime::None;
            }
            if *local >= Self::naive(2026, 11, 1, 1, 0) && *local < Self::naive(2026, 11, 1, 2, 0) {
                // The hour that occurs twice. The one that comes first is the daylight-saving side
                // (UTC = local + 4 hours).
                return MappedLocalTime::Ambiguous(Self::daylight(), Self::standard());
            }
            let daylight =
                *local >= Self::naive(2026, 3, 8, 3, 0) && *local < Self::naive(2026, 11, 1, 1, 0);
            MappedLocalTime::Single(if daylight {
                Self::daylight()
            } else {
                Self::standard()
            })
        }

        fn offset_from_utc_date(&self, _utc: &chrono::NaiveDate) -> FixedOffset {
            Self::standard()
        }

        fn offset_from_utc_datetime(&self, utc: &chrono::NaiveDateTime) -> FixedOffset {
            let daylight =
                *utc >= Self::naive(2026, 3, 8, 7, 0) && *utc < Self::naive(2026, 11, 1, 6, 0);
            if daylight {
                Self::daylight()
            } else {
                Self::standard()
            }
        }
    }

    /// Builds a `DstZone` date and time from a UTC instant. It is the only entry point where **which
    /// side** of an ambiguous wall-clock time can be specified, so the boundary tests are built from
    /// here.
    fn dst_at_utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<DstZone> {
        DstZone.from_utc_datetime(&DstZone::naive(y, mo, d, h, mi))
    }

    /// Opens a `DateTime` into (year, month, day, hour, minute, offset seconds).
    fn dst_parts(dt: DateTime<DstZone>) -> (i32, u32, u32, u32, u32, i32) {
        (
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.offset().local_minus_utc(),
        )
    }

    /// A shift of the time part only takes a moment in the **second half** of an ambiguous hour as
    /// the base, as it is.
    ///
    /// If it were solved again from the wall clock without moving any calendar component, a moment
    /// that was in the second half (standard-time side) would be wound back one hour into the first
    /// half (daylight-saving side). Advancing 30 minutes from there lands on **01:00**, and a
    /// specification meant as "advance by 30 minutes" takes the form of going back 30 minutes — the
    /// direction of the clock-drift correction is reversed.
    #[test]
    fn a_time_only_shift_keeps_the_later_side_of_an_ambiguous_hour() {
        // 2026-11-01 06:30 UTC = the **second occurrence** of local 01:30 (standard-time side).
        let base = dst_at_utc(2026, 11, 1, 6, 30);
        assert_eq!(
            dst_parts(base),
            (2026, 11, 1, 1, 30, STANDARD_OFFSET),
            "the base is not in the second half of the ambiguous hour (the premise of the test)"
        );

        let shifted = TimestampShift::parse("+0:30:00")
            .expect("can be read")
            .apply_at(base)
            .expect("it only advances 30 minutes, so it is always found");

        assert_eq!(
            dst_parts(shifted),
            (2026, 11, 1, 2, 0, STANDARD_OFFSET),
            "30 minutes after the second-half 01:30 is 02:00. Winding back to the first half gives 01:00"
        );
    }

    /// A shift that **lands on** an ambiguous hour takes the earlier one (the first occurrence) and
    /// passes it through.
    ///
    /// With `.single()` as is, this would be `None`, and only the items taken in that hour would
    /// silently fall into "cannot be shifted". It is a moment that really exists, so it is not
    /// refused.
    #[test]
    fn a_shift_landing_on_an_ambiguous_hour_takes_the_earlier_one() {
        // Advance one day from 01:30 of the previous day (not ambiguous) and land on the 01:30 that
        // occurs twice.
        let base = dst_at_utc(2026, 10, 31, 5, 30);
        assert_eq!(dst_parts(base), (2026, 10, 31, 1, 30, DAYLIGHT_OFFSET));

        let shifted = TimestampShift::parse("0:0:1 0:0:0")
            .expect("can be read")
            .apply_at(base)
            .expect("a time that occurs twice is not refused");

        assert_eq!(
            dst_parts(shifted),
            (2026, 11, 1, 1, 30, DAYLIGHT_OFFSET),
            "it should land on the earlier one (daylight-saving side)"
        );
    }

    /// A shift that lands on a nonexistent hour is not passed (this is the only place that gives
    /// `None`).
    #[test]
    fn a_shift_landing_on_a_nonexistent_hour_is_refused() {
        let base = dst_at_utc(2026, 3, 7, 7, 30); // local 2026-03-07 02:30
        assert_eq!(dst_parts(base), (2026, 3, 7, 2, 30, STANDARD_OFFSET));

        assert_eq!(
            TimestampShift::parse("0:0:1 0:0:0")
                .expect("can be read")
                .apply_at(base),
            None,
            "2026-03-08 02:30 does not exist in this region"
        );
    }
}
