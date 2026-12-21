//! Utilities for converting between Windows FILETIME and SystemTime

use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::FILETIME;

/// The number of 100ns ticks from 1601-01-01 to 1970-01-01.
const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
/// The number of 100ns ticks in a second.
const TICKS_PER_SECOND: u64 = 10_000_000;

#[derive(Debug)]
pub enum FileTimeError {
    /// Before 1601-01-01 UTC, the start of a FILETIME.
    Before1601,
}

impl std::fmt::Display for FileTimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileTimeError::Before1601 => write!(f, "SystemTime is before 1601-01-01 UTC"),
        }
    }
}

impl std::error::Error for FileTimeError {}

/// Converts a SystemTime to a Windows FILETIME.
///
/// A FILETIME counts from 1601, so a date before 1970 is a date here (#3457): refusing it made
/// the local `update_timestamps` leave the time unchanged and report success. Only a time before
/// 1601 fails, which a Windows `SystemTime` cannot hold anyway.
pub fn system_time_to_filetime(time: SystemTime) -> Result<FILETIME, FileTimeError> {
    // Divide before narrowing: the nanoseconds of a date after 2554 do not fit in a `u64`.
    let intervals = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => (after.as_nanos() / 100) as u64 + UNIX_EPOCH_TICKS,
        Err(e) => {
            // A Windows `SystemTime` is whole ticks, so this division is exact.
            let before = e.duration().as_nanos() / 100;
            u64::try_from(before)
                .ok()
                .and_then(|b| UNIX_EPOCH_TICKS.checked_sub(b))
                .ok_or(FileTimeError::Before1601)?
        }
    };
    Ok(FILETIME {
        dwLowDateTime: (intervals & 0xFFFFFFFF) as u32,
        dwHighDateTime: (intervals >> 32) as u32,
    })
}

/// Converts a Windows FILETIME to a SystemTime.
///
/// A date from 1601 on is kept, including one before 1970 (#3460): the list used to show an empty
/// Modified / Created column for it while Explorer and the timestamp dialog showed the date.
///
/// `None` if there is no date: 0 (unset; FAT stores it for a missing creation time) and a value
/// that a `SystemTime` cannot hold. The latter really arrives: Everything returns all bits set as
/// the creation time of an item that has just disappeared (#3407).
pub fn filetime_to_system_time(ft: FILETIME) -> Option<SystemTime> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    if ticks == 0 {
        return None;
    }
    ticks_since_1601_to_system_time(ticks)
}

/// Converts a time in seconds from the UNIX epoch (negative before it) plus nanoseconds to a
/// `SystemTime`, or `None` if a `SystemTime` cannot hold it.
///
/// A date that comes from a file or a server, in a format that does not bound its year at both
/// ends, goes through here or through [`datetime_to_system_time`]. On Windows a `SystemTime` runs
/// from 1601 to the year 30828, and the plain `UNIX_EPOCH + Duration` (or chrono's `From`) panics
/// outside: one such date in a tar, a 7z, a UDF image or a server listing used to fail the whole
/// listing (#3415), and a four-digit year alone still lets in a date before 1601 (#3448). Each
/// caller keeps its own rule for dates before 1970; this function does not refuse them.
pub fn unix_to_system_time(secs: i64, nanos: u32) -> Option<SystemTime> {
    let whole = if secs >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(secs.unsigned_abs()))?
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(secs.unsigned_abs()))?
    };
    // chrono can carry a leap second as nanoseconds of 1e9 or more; adding them as a duration
    // moves into the next second, as chrono's own conversion does.
    whole.checked_add(Duration::from_nanos(u64::from(nanos)))
}

/// [`unix_to_system_time`] for a chrono date and time in any time zone (#3415).
pub fn datetime_to_system_time<Tz: chrono::TimeZone>(
    datetime: &chrono::DateTime<Tz>,
) -> Option<SystemTime> {
    unix_to_system_time(datetime.timestamp(), datetime.timestamp_subsec_nanos())
}

/// The UTC date and time of a `SystemTime`, keeping a date before 1970 (#3457), or `None` if
/// chrono cannot hold it.
///
/// A plain `duration_since(UNIX_EPOCH).unwrap_or_default()` turns every date before 1970 into
/// 1970-01-01, which Google Drive and Box then stored as the new time while reporting success.
pub fn system_time_to_utc(time: SystemTime) -> Option<chrono::DateTime<chrono::Utc>> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => chrono::DateTime::from_timestamp(
            i64::try_from(after.as_secs()).ok()?,
            after.subsec_nanos(),
        ),
        Err(e) => {
            let before = chrono::TimeDelta::from_std(e.duration()).ok()?;
            chrono::DateTime::UNIX_EPOCH.checked_sub_signed(before)
        }
    }
}

/// Converts 100ns ticks from 1601-01-01 to a `SystemTime`, keeping a date before 1970, or
/// `None` if a `SystemTime` cannot hold it (#3415). Unlike [`filetime_to_system_time`], 0 is a
/// date here: whether a 7z entry has a date at all is a separate flag.
pub fn ticks_since_1601_to_system_time(ticks: u64) -> Option<SystemTime> {
    const SECONDS_1601_TO_1970: i64 = (UNIX_EPOCH_TICKS / TICKS_PER_SECOND) as i64;
    let secs = i64::try_from(ticks / TICKS_PER_SECOND).ok()? - SECONDS_1601_TO_1970;
    unix_to_system_time(secs, (ticks % TICKS_PER_SECOND) as u32 * 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The last instant a `SystemTime` holds on Windows: `i64::MAX` ticks from 1601, which is
    /// 910692730085.4775807 seconds after 1970 (30828-09-14).
    const LAST_SECS: i64 = 910_692_730_085;
    const LAST_NANOS: u32 = 477_580_700;

    /// The limit is the one of a `SystemTime` itself: the last 100ns fits, the next one and the
    /// next second do not, and nothing panics on the way (#3415).
    #[test]
    fn unix_seconds_fit_up_to_the_system_time_limit() {
        let last = unix_to_system_time(LAST_SECS, LAST_NANOS).expect("the last instant fits");
        assert_eq!(
            system_time_to_filetime(last).unwrap(),
            filetime(i64::MAX as u64)
        );
        assert_eq!(unix_to_system_time(LAST_SECS, LAST_NANOS + 100), None);
        assert_eq!(unix_to_system_time(LAST_SECS + 1, 0), None);
        assert_eq!(unix_to_system_time(i64::MAX, 0), None);
        assert_eq!(unix_to_system_time(i64::MIN, 0), None);
    }

    /// Dates before 1970 are kept, and the nanoseconds count forward from the second.
    #[test]
    fn unix_seconds_before_1970_are_dates() {
        assert_eq!(
            unix_to_system_time(-1, 500_000_000),
            UNIX_EPOCH.checked_sub(Duration::from_millis(500))
        );
        assert_eq!(
            unix_to_system_time(1_700_000_000, 123),
            Some(UNIX_EPOCH + Duration::new(1_700_000_000, 123))
        );
    }

    /// A chrono date past the limit is `None` where chrono's `From` panics; one inside matches
    /// chrono's `From`.
    #[test]
    fn datetime_past_the_limit_is_no_date() {
        use chrono::TimeZone;
        let past = chrono::Utc.with_ymd_and_hms(40000, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(datetime_to_system_time(&past), None);
        let inside = chrono::FixedOffset::east_opt(9 * 3600)
            .unwrap()
            .with_ymd_and_hms(30827, 12, 31, 23, 59, 59)
            .unwrap();
        assert_eq!(
            datetime_to_system_time(&inside),
            Some(SystemTime::from(inside))
        );
    }

    /// 1601 ticks keep 1970 and earlier, and stop at the same limit.
    #[test]
    fn ticks_since_1601_keep_old_dates_and_stop_at_the_limit() {
        assert_eq!(
            ticks_since_1601_to_system_time(UNIX_EPOCH_TICKS),
            Some(UNIX_EPOCH)
        );
        let year_1960 = UNIX_EPOCH_TICKS - 315_619_200 * TICKS_PER_SECOND;
        assert_eq!(
            ticks_since_1601_to_system_time(year_1960 + 5),
            UNIX_EPOCH
                .checked_sub(Duration::from_secs(315_619_200))
                .map(|t| t + Duration::from_nanos(500))
        );
        let last = ticks_since_1601_to_system_time(i64::MAX as u64).expect("the last tick fits");
        assert_eq!(
            system_time_to_filetime(last).unwrap(),
            filetime(i64::MAX as u64)
        );
        assert_eq!(ticks_since_1601_to_system_time(i64::MAX as u64 + 1), None);
        assert_eq!(ticks_since_1601_to_system_time(u64::MAX), None);
    }

    fn filetime(ticks: u64) -> FILETIME {
        FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        }
    }

    #[test]
    fn test_system_time_to_filetime_epoch() {
        let epoch = UNIX_EPOCH;
        let ft = system_time_to_filetime(epoch).unwrap();
        // UNIX Epoch (1970-01-01) is 116444736000000000 in Windows File Time (100ns intervals since 1601-01-01)
        let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
        assert_eq!(ticks, 116444736000000000);
    }

    #[test]
    fn test_system_time_to_filetime_known_date() {
        // 1 second after epoch
        let time = UNIX_EPOCH + Duration::from_secs(1);
        let ft = system_time_to_filetime(time).unwrap();
        let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
        // 116444736000000000 + 10,000,000 (1 second in 100ns units)
        assert_eq!(ticks, 116444736000000000 + 10_000_000);
    }

    /// A date before 1970 is a FILETIME too, from 1601 on, and round-trips with the 1601 ticks
    /// (#3457). Refusing it left a local file's time unchanged while reporting success.
    #[test]
    fn system_time_to_filetime_keeps_dates_before_1970() {
        let first = ticks_since_1601_to_system_time(0).expect("1601 fits");
        assert_eq!(system_time_to_filetime(first).unwrap(), filetime(0));
        // 1960-01-01 00:00:00.0000005 UTC.
        let year_1960 = UNIX_EPOCH_TICKS - 315_619_200 * TICKS_PER_SECOND + 5;
        let time = ticks_since_1601_to_system_time(year_1960).expect("1960 fits");
        assert_eq!(system_time_to_filetime(time).unwrap(), filetime(year_1960));
        // 100ns before the epoch is the tick before it, not the epoch.
        let just_before = UNIX_EPOCH - Duration::from_nanos(100);
        assert_eq!(
            system_time_to_filetime(just_before).unwrap(),
            filetime(UNIX_EPOCH_TICKS - 1)
        );
    }

    /// The UTC date of a time before 1970 keeps its sign (#3457): the cloud writers used to send
    /// 1970-01-01 for it.
    #[test]
    fn system_time_to_utc_keeps_dates_before_1970() {
        use chrono::TimeZone;
        let year_1960 = chrono::Utc.with_ymd_and_hms(1960, 1, 1, 12, 0, 0).unwrap();
        let time = datetime_to_system_time(&year_1960).unwrap() + Duration::from_millis(250);
        assert_eq!(
            system_time_to_utc(time),
            Some(year_1960 + chrono::TimeDelta::milliseconds(250))
        );
        let after = chrono::Utc.with_ymd_and_hms(2001, 2, 3, 4, 5, 6).unwrap();
        assert_eq!(
            system_time_to_utc(datetime_to_system_time(&after).unwrap()),
            Some(after)
        );
    }

    #[test]
    fn test_filetime_to_system_time_zero() {
        let ft = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        assert_eq!(filetime_to_system_time(ft), None);
    }

    /// A FILETIME before 1970 is a date (#3460), from the first tick after 0 on, and round-trips
    /// with the writer. 0 stays "unset".
    #[test]
    fn filetime_before_1970_is_a_date() {
        // 1960-01-01 00:00:00.0000005 UTC.
        let year_1960 = UNIX_EPOCH_TICKS - 315_619_200 * TICKS_PER_SECOND + 5;
        for ticks in [1, year_1960, UNIX_EPOCH_TICKS - 1] {
            let time = filetime_to_system_time(filetime(ticks)).expect("a date");
            assert!(time < UNIX_EPOCH, "{ticks}");
            assert_eq!(system_time_to_filetime(time).unwrap(), filetime(ticks));
        }
        assert_eq!(
            filetime_to_system_time(filetime(year_1960)),
            UNIX_EPOCH
                .checked_sub(Duration::from_secs(315_619_200))
                .map(|t| t + Duration::from_nanos(500))
        );
        assert_eq!(filetime_to_system_time(filetime(0)), None);
    }

    /// All bits set is what Everything returns for an unknown date (#3407). The first value past
    /// what a `SystemTime` holds (an `i64` of ticks) is refused too.
    #[test]
    fn filetime_beyond_system_time_is_no_date() {
        for ticks in [u64::MAX, i64::MAX as u64 + 1] {
            assert_eq!(filetime_to_system_time(filetime(ticks)), None, "{ticks:#x}");
        }
    }

    /// A date whose nanoseconds do not fit in a `u64` (after 2554) survives both directions, up to
    /// the largest one, and can be turned into the local time that the lists show.
    #[test]
    fn far_future_filetime_round_trips() {
        use chrono::Datelike;
        // 3000-01-01 00:00:00 UTC.
        let year_3000 = UNIX_EPOCH_TICKS + 32_503_680_000 * TICKS_PER_SECOND;
        for (ticks, years) in [(year_3000, 2999..=3000), (i64::MAX as u64, 30828..=30828)] {
            let time = filetime_to_system_time(filetime(ticks)).expect("representable");
            let back = system_time_to_filetime(time).unwrap();
            assert_eq!(back, filetime(ticks), "{ticks:#x}");
            let local: chrono::DateTime<chrono::Local> = time.into();
            assert!(years.contains(&local.year()), "{local}");
        }
    }

    #[test]
    fn test_filetime_to_system_time_roundtrip() {
        let now = SystemTime::now();
        let ft = system_time_to_filetime(now).expect("Failed to convert now to FILETIME");
        let recovered = filetime_to_system_time(ft).expect("Failed to recover time");

        // FILETIME resolution is 100ns. SystemTime might be more precise.
        // We check if the difference is small enough (< 1 microsecond).
        let diff = now
            .duration_since(recovered)
            .unwrap_or_else(|_| recovered.duration_since(now).unwrap());
        assert!(diff.as_micros() < 1);
    }
}
