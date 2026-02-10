//! Windows FILETIME と SystemTime の相互変換ユーティリティ

use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::FILETIME;

/// SystemTime を Windows FILETIME に変換する
pub fn system_time_to_filetime(time: SystemTime) -> FILETIME {
    let duration = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let intervals = duration.as_nanos() as u64 / 100 + 116444736000000000;
    FILETIME {
        dwLowDateTime: (intervals & 0xFFFFFFFF) as u32,
        dwHighDateTime: (intervals >> 32) as u32,
    }
}

/// Windows FILETIME を SystemTime に変換する
pub fn filetime_to_system_time(ft: FILETIME) -> Option<SystemTime> {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    if ticks == 0 {
        return None;
    }
    let unix_ticks = ticks.checked_sub(116444736000000000)?;
    Some(UNIX_EPOCH + std::time::Duration::from_nanos(unix_ticks * 100))
}
