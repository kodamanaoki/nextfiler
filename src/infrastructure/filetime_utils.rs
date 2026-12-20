//! Utilities for converting between Windows FILETIME and SystemTime

use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::FILETIME;

/// The number of 100ns ticks from 1601-01-01 to 1970-01-01.
const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
/// The number of 100ns ticks in a second.
const TICKS_PER_SECOND: u64 = 10_000_000;

#[derive(Debug)]
pub enum FileTimeError {
    BeforeEpoch,
}

impl std::fmt::Display for FileTimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileTimeError::BeforeEpoch => write!(f, "SystemTime is before UNIX_EPOCH"),
        }
    }
}

impl std::error::Error for FileTimeError {}

/// Converts a SystemTime to a Windows FILETIME
pub fn system_time_to_filetime(time: SystemTime) -> Result<FILETIME, FileTimeError> {
    let duration = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| FileTimeError::BeforeEpoch)?;
    // Divide before narrowing: the nanoseconds of a date after 2554 do not fit in a `u64`.
    let intervals = (duration.as_nanos() / 100) as u64 + UNIX_EPOCH_TICKS;
    Ok(FILETIME {
        dwLowDateTime: (intervals & 0xFFFFFFFF) as u32,
        dwHighDateTime: (intervals >> 32) as u32,
    })
}

/// Converts a Windows FILETIME to a SystemTime.
///
/// `None` if there is no date: 0 (unset), a time before the UNIX epoch, and a value that a
/// `SystemTime` cannot hold. The last one really arrives: Everything returns all bits set as the
/// creation time of an item that has just disappeared (#3407).
pub fn filetime_to_system_time(ft: FILETIME) -> Option<SystemTime> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    if ticks == 0 {
        return None;
    }
    let unix_ticks = ticks.checked_sub(UNIX_EPOCH_TICKS)?;
    UNIX_EPOCH.checked_add(Duration::new(
        unix_ticks / TICKS_PER_SECOND,
        (unix_ticks % TICKS_PER_SECOND) as u32 * 100,
    ))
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

/// Converts 100ns ticks from 1601-01-01 to a `SystemTime`, keeping a date before 1970, or
/// `None` if a `SystemTime` cannot hold it (#3415). Unlike [`filetime_to_system_time`], 0 and
/// dates before 1970 are dates here: the 7z listing has always shown them, and whether a date is
/// present at all is a separate flag there.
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

    #[test]
    fn test_filetime_to_system_time_zero() {
        let ft = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        assert_eq!(filetime_to_system_time(ft), None);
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
