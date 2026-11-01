//! Utilities for converting between Windows FILETIME and SystemTime

use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::FILETIME;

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
    let intervals = duration.as_nanos() as u64 / 100 + 116444736000000000;
    Ok(FILETIME {
        dwLowDateTime: (intervals & 0xFFFFFFFF) as u32,
        dwHighDateTime: (intervals >> 32) as u32,
    })
}

/// Converts a Windows FILETIME to a SystemTime
pub fn filetime_to_system_time(ft: FILETIME) -> Option<SystemTime> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    if ticks == 0 {
        return None;
    }
    let unix_ticks = ticks.checked_sub(116444736000000000)?;
    Some(UNIX_EPOCH + std::time::Duration::from_nanos(unix_ticks * 100))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
