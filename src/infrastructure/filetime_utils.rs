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

#[cfg(test)]
mod tests {
    use super::*;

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
