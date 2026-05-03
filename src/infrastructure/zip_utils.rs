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
/// 2. それ以外 → 指定された Windows コードページでデコードする
///
/// ZIP 仕様は UTF-8 フラグ (汎用ビット 11) 未設定時のファイル名エンコーディングを規定しておらず、
/// 作成側 OS のロケールに依存する。閲覧者の `CP_ACP` を暗黙参照すると環境間で結果が変わるため、
/// アプリケーション設定として明示的に保持されたコードページ (`AppConfig::zip_filename_encoding`)
/// を呼び出し側から渡す。
pub fn decode_entry_name(raw: &[u8], code_page: u32) -> String {
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    decode_with_code_page(raw, code_page)
}

/// 指定された Windows コードページのバイト列を UTF-8 文字列に変換する。
fn decode_with_code_page(bytes: &[u8], code_page: u32) -> String {
    use windows::Win32::Globalization::{MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};

    if bytes.is_empty() {
        return String::new();
    }

    unsafe {
        let wide_len =
            MultiByteToWideChar(code_page, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if wide_len <= 0 {
            return String::from_utf8_lossy(bytes).to_string();
        }

        let mut wide_buf = vec![0u16; wide_len as usize];
        MultiByteToWideChar(
            code_page,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut wide_buf),
        );

        String::from_utf16_lossy(&wide_buf)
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

    /// CP932 (Windows コードページ番号)
    const CP932: u32 = 932;
    /// CP437 (Windows コードページ番号)
    const CP437: u32 = 437;
    /// UTF-8 (Windows コードページ番号)
    const CP_UTF8: u32 = 65001;

    #[test]
    fn test_decode_entry_name_ascii_passes_through() {
        // ASCII バイト列はどのコードページでも UTF-8 として妥当なのでそのまま返る
        assert_eq!(decode_entry_name(b"hello.txt", CP932), "hello.txt");
        assert_eq!(decode_entry_name(b"hello.txt", CP437), "hello.txt");
        assert_eq!(decode_entry_name(b"hello.txt", CP_UTF8), "hello.txt");
    }

    #[test]
    fn test_decode_entry_name_valid_utf8_takes_precedence() {
        // UTF-8 として妥当なバイト列 (UTF-8 フラグ付き ZIP 相当) は code_page に関わらず UTF-8 として復号する
        let utf8 = "日本語.txt".as_bytes();
        assert_eq!(decode_entry_name(utf8, CP932), "日本語.txt");
        assert_eq!(decode_entry_name(utf8, CP437), "日本語.txt");
        assert_eq!(decode_entry_name(utf8, CP_UTF8), "日本語.txt");
    }

    #[test]
    fn test_decode_entry_name_cp932_japanese() {
        // CP932 (Shift-JIS) でエンコードされた "日本語.txt" の固定バイト列
        // 日(0x93 0xFA) 本(0x96 0x7B) 語(0x8C 0xEA) .txt
        let bytes: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt";
        // この時点で UTF-8 妥当性チェックが失敗することを保証
        assert!(
            std::str::from_utf8(bytes).is_err(),
            "前提: CP932 バイト列は UTF-8 として無効"
        );
        assert_eq!(decode_entry_name(bytes, CP932), "日本語.txt");
    }

    #[test]
    fn test_decode_entry_name_cp437_box_drawing() {
        // CP437 の罫線文字 0xB3 = '│' (U+2502 BOX DRAWINGS LIGHT VERTICAL)
        // CP437 で作成された旧来の DOS-era ZIP 互換性を検証する
        let bytes: &[u8] = b"\xb3.txt";
        assert!(
            std::str::from_utf8(bytes).is_err(),
            "前提: CP437 0xB3 は UTF-8 として無効"
        );
        assert_eq!(decode_entry_name(bytes, CP437), "│.txt");
    }
}
