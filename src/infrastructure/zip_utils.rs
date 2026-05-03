use std::time::SystemTime;

/// ZIPのエントリ名からMacOS固有のメタデータ（__MACOSX/等）かどうかを判定する
pub fn is_macosx_metadata(name: &str) -> bool {
    name.starts_with("__MACOSX/") || name == "__MACOSX"
}

/// パスの区切り文字をスラッシュに正規化する
pub fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

/// ZIP エントリ名のバイト列を文字列にデコードする。
///
/// 1. UTF-8 として妥当 (UTF-8 フラグありか ASCII のみ) → そのまま UTF-8 として返す
/// 2. それ以外 → 実行環境の ANSI コードページ (CP_ACP) でデコードする
///
/// ZIP 仕様はファイル名のエンコーディングを規定しておらず、UTF-8 フラグ (汎用ビット 11) が
/// 立っていない場合は作成側 OS のロケールに依存する。日本語 Windows で作られた ZIP は
/// CP932 (Shift-JIS) でエンコードされていることが多いが、英語 Windows なら CP1252 など
/// ロケール依存となるため、ハードコードせず実行環境の ACP に委ねる。
pub fn decode_entry_name(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    acp_bytes_to_string(raw)
}

/// 実行環境の ANSI コードページ (CP_ACP) のバイト列を UTF-8 文字列に変換する。
fn acp_bytes_to_string(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};

    if bytes.is_empty() {
        return String::new();
    }

    const CP_ACP: u32 = 0;

    unsafe {
        let wide_len = MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if wide_len <= 0 {
            return String::from_utf8_lossy(bytes).to_string();
        }

        let mut wide_buf = vec![0u16; wide_len as usize];
        MultiByteToWideChar(
            CP_ACP,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut wide_buf),
        );

        String::from_utf16_lossy(&wide_buf)
    }
}

/// UTF-16 文字列を実行環境の ANSI コードページ (CP_ACP) のバイト列に変換する。
/// テストで実行環境のロケールに合わせてエンコードされたバイト列を生成するために使用する。
///
/// 「best fit」フォールバック (近似文字への置換) は信頼できないため `WC_NO_BEST_FIT_CHARS` を
/// 指定し、未マッピング文字があれば `None` を返す。
#[cfg(test)]
pub(crate) fn string_to_acp_bytes(s: &str) -> Option<Vec<u8>> {
    use windows::Win32::Globalization::{WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};
    use windows::core::PCSTR;

    if s.is_empty() {
        return Some(Vec::new());
    }

    const CP_ACP: u32 = 0;

    let wide: Vec<u16> = s.encode_utf16().collect();

    unsafe {
        // windows-0.62 の `windows_core::BOOL` は `i32` 型エイリアス。0 が FALSE。
        let mut used_default: windows::core::BOOL = 0;
        let needed = WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            &wide,
            None,
            PCSTR::null(),
            Some(&mut used_default as *mut _),
        );
        if needed <= 0 || used_default != 0 {
            return None;
        }

        let mut buf = vec![0u8; needed as usize];
        let written = WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            &wide,
            Some(&mut buf),
            PCSTR::null(),
            Some(&mut used_default as *mut _),
        );
        if written <= 0 || used_default != 0 {
            return None;
        }
        buf.truncate(written as usize);
        Some(buf)
    }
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

    #[test]
    fn test_decode_entry_name_ascii() {
        assert_eq!(decode_entry_name(b"hello.txt"), "hello.txt");
    }

    #[test]
    fn test_decode_entry_name_valid_utf8() {
        // UTF-8 で表現された日本語ファイル名 (UTF-8 フラグ付き ZIP 相当)
        let utf8 = "日本語.txt".as_bytes();
        assert_eq!(decode_entry_name(utf8), "日本語.txt");
    }

    #[test]
    fn test_decode_entry_name_acp_round_trip() {
        // 実行環境の ACP で表現可能な文字を選ぶ。"Café" は CP1252 / CP932 / CP936 等で表現可能。
        // ACP で表現できないロケールではテストをスキップする (string_to_acp_bytes が None を返す)。
        let original = "Café.txt";
        let Some(acp_bytes) = super::string_to_acp_bytes(original) else {
            eprintln!("skip: 実行環境の ACP では '{}' を表現できない", original);
            return;
        };

        // ACP バイト列が UTF-8 として無効でなければテストの前提を満たさない (ACP=UTF-8 環境)。
        // 無効 UTF-8 のときのみ ACP デコード経路を検証できる。
        if std::str::from_utf8(&acp_bytes).is_ok() {
            eprintln!("skip: ACP=UTF-8 環境のためフォールバック経路を検証できない");
            return;
        }

        assert_eq!(decode_entry_name(&acp_bytes), original);
    }
}
