use std::time::SystemTime;

/// ZIPのエントリ名からMacOS固有のメタデータ（__MACOSX/等）かどうかを判定する
pub fn is_macosx_metadata(name: &str) -> bool {
    name.starts_with("__MACOSX/") || name == "__MACOSX"
}

/// パスの区切り文字をスラッシュに正規化する
pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

/// zip::DateTime を SystemTime に変換する
pub fn zip_datetime_to_system_time(dt: zip::DateTime) -> Option<SystemTime> {
    use chrono::{NaiveDate, NaiveDateTime, TimeZone, Utc};

    let naive_date = NaiveDate::from_ymd_opt(dt.year() as i32, dt.month() as u32, dt.day() as u32)?;
    let naive_time =
        chrono::NaiveTime::from_hms_opt(dt.hour() as u32, dt.minute() as u32, dt.second() as u32)?;
    let naive_dt = NaiveDateTime::new(naive_date, naive_time);

    // ZIPはタイムゾーン情報を持たないため、一貫性のためにUTCとみなす
    match Utc.from_local_datetime(&naive_dt) {
        chrono::LocalResult::Single(dt) => Some(dt.into()),
        chrono::LocalResult::Ambiguous(dt, _) => Some(dt.into()),
        chrono::LocalResult::None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, Timelike};
    use zip::DateTime;

    #[test]
    fn test_zip_datetime_conversion() {
        // 2024-01-01 12:00:00
        let dt = DateTime::from_date_and_time(2024, 1, 1, 12, 0, 0).unwrap();
        let system_time = zip_datetime_to_system_time(dt).expect("Conversion failed");

        let datetime: chrono::DateTime<chrono::Utc> = system_time.into();
        assert_eq!(datetime.year(), 2024);
        assert_eq!(datetime.month(), 1);
        assert_eq!(datetime.day(), 1);
        assert_eq!(datetime.hour(), 12);
        assert_eq!(datetime.minute(), 0);
        assert_eq!(datetime.second(), 0);
    }

    #[test]
    fn test_is_macosx_metadata() {
        assert!(is_macosx_metadata("__MACOSX"));
        assert!(is_macosx_metadata("__MACOSX/test.txt"));
        assert!(!is_macosx_metadata("test.txt"));
        assert!(!is_macosx_metadata("folder/__MACOSX"));
    }

    #[test]
    fn test_normalize_path() {
        assert_eq!(normalize_path("path\\to\\file"), "path/to/file");
        assert_eq!(
            normalize_path("path/already/normalized"),
            "path/already/normalized"
        );
    }
}
