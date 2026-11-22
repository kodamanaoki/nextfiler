use crate::infrastructure::code_page;
use crate::infrastructure::dos_time;
use std::time::SystemTime;

/// Of the errors of the `zip` crate, **moves only the key-related ones onto types** (#1397).
///
/// They must not be mixed into the generic [`AppError::ArchiveError`]. The callers ask again only
/// for these two, so dropping a key error into the generic error turns a typo into "the archive is
/// corrupt" and removes the chance of re-entry.
///
/// **Shared by the browsing side (`ZipArchiveProvider`) and the extraction side
/// (`local_filesystem::archive`).** Placing it on only one side makes them drift apart on the same
/// archive: the listing asks for a key while the extraction says it is corrupt — the same reason
/// [`decode_entry_name`] is shared (#1283).
///
/// [`AppError::ArchiveError`]: crate::domain::error::AppError::ArchiveError
pub fn password_error(
    error: zip::result::ZipError,
    archive_path: &std::path::Path,
) -> crate::domain::error::AppError {
    use crate::domain::error::AppError;
    use zip::result::ZipError;

    // Only the file name is carried (enough for the dialog or toast to say which archive).
    let name = archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match error {
        ZipError::UnsupportedArchive(message) if message == ZipError::PASSWORD_REQUIRED => {
            AppError::ArchivePasswordRequired(name)
        }
        ZipError::InvalidPassword => AppError::ArchivePasswordIncorrect(name),
        other => AppError::ArchiveError(other.to_string().into()),
    }
}

/// The key bytes the creation side (`write_zip`) uses for encryption — **this environment's ANSI
/// code page**, or UTF-8 when it cannot be represented (#2178). The browsing and extraction sides
/// also try this same value through [`password_candidates`].
///
/// ZIP encryption (ZipCrypto / AES) treats the key as **bytes**, and the specification does not
/// define how characters are encoded. Each tool decides for itself; every implementation on
/// Windows that was measured uses the ANSI code page (the read side of 7-Zip 26.01 uses `CP_ACP`
/// in `ZipHandler.cpp`, as do Explorer's zipfldr and the bsdtar bundled with Windows, for both
/// reading and writing), and only the tools of Unix locales (Info-ZIP, the 7z on Linux) use
/// UTF-8. This aligns with the side that lets 7-Zip / Explorer on the same machine open the
/// archives NextFiler creates.
///
/// When `code_page` is UTF-8 (65001) the two are the same bytes. A key that contains characters
/// the ACP cannot represent (emoji and the like) is not degraded to similar characters by
/// best-fit (it would silently become a different key) but encoded as UTF-8 — NextFiler itself
/// and the Unix tools can open it. Unlike rar, this is not a `char*` entry point, so there is no
/// need to reject it.
pub fn password_bytes(password: &str, code_page: u32) -> Vec<u8> {
    code_page::encode(password, code_page).unwrap_or_else(|| password.as_bytes().to_vec())
}

/// This environment's ANSI code page (`GetACP`). The value that production passes as the
/// `ansi_code_page` of [`password_bytes`] and [`password_candidates`] (tests pass the number
/// directly).
pub fn ansi_code_page() -> u32 {
    unsafe { windows::Win32::Globalization::GetACP() }
}

/// The candidates for the key bytes that browsing and extraction try, and the order to try them
/// in (#2178). Never empty, and without duplicates.
///
/// The order is **the archive's code page (`archive_code_page`) → this environment's ANSI code
/// page (`ansi_code_page`) → UTF-8**. Candidates that give the same bytes, and those that cannot
/// be represented, are dropped.
///
/// - The archive's code page is the same value that decodes the entry names without the UTF-8
///   flag (`ArchiveEncoding::code_page_for`; the setting `zip_filename_encoding` is the `GetACP`
///   of the first launch and can be overridden per archive). The two things ZIP leaves
///   unspecified in its encoding — names without the flag, and keys — are encoded the same way
///   by the creating tool in the same environment, so they are read with the same value. If the
///   name code page is overridden for a foreign archive, the key is tried with it too.
/// - The ANSI code page is for archives made by the other tools on the same machine (7-Zip /
///   Explorer / bsdtar) and by [`password_bytes`]. With the setting left at its default it equals
///   the archive's code page and the two are folded into one.
/// - UTF-8 is for the tools of Unix locales.
///
/// The side that tries the candidates in turn must watch for **a wrong candidate that happens to
/// pass the verification value**. All that `by_index_decrypt` checks at construction is the
/// password verification value (2 bytes for AES, 1 byte for ZipCrypto), so it accepts a wrong
/// candidate with probability 1/65536 and 1/256 respectively, and the candidate fails only at
/// the end (CRC / authentication code). Ending that failure as "the key was authenticated, so the
/// archive is corrupt" (#1397) reports an archive that the next candidate could have opened as
/// "the archive is corrupt". **If a candidate fails at the end and another candidate remains, try
/// that one too**; report "Incorrect password" only when every candidate fails at the
/// verification value, and report corruption only when a candidate that passed the verification
/// value fails at the end and no other remains.
pub fn password_candidates(
    password: &str,
    archive_code_page: u32,
    ansi_code_page: u32,
) -> Vec<Vec<u8>> {
    let mut candidates: Vec<Vec<u8>> = Vec::with_capacity(3);
    for code_page in [archive_code_page, ansi_code_page] {
        if let Some(bytes) = code_page::encode(password, code_page)
            && !candidates.contains(&bytes)
        {
            candidates.push(bytes);
        }
    }
    let utf8 = password.as_bytes();
    if !candidates.iter().any(|c| c == utf8) {
        candidates.push(utf8.to_vec());
    }
    candidates
}

/// Decides from a ZIP entry name whether it is macOS-specific metadata (`__MACOSX/` and the like).
pub fn is_macosx_metadata(name: &str) -> bool {
    name.starts_with("__MACOSX/") || name == "__MACOSX"
}

/// Normalizes a ZIP entry name (or a requested internal path): separators become `/` and `.`
/// segments are dropped (#3193), keeping a trailing `/` so that a directory entry still reads as
/// one.
///
/// Windows' `tar.exe -a -cf x.zip .` (bsdtar 3.8.9) writes `./`, `./folder/`, `./hello.txt`, so
/// without dropping `.` every entry would land below a directory named `.`. The rule is the one
/// the other providers share ([`normalize_entry_path`]); a bare `./` becomes empty and is the
/// root itself. The browsing side (`zip_provider`) and the editing side (`zip_edit`) both go
/// through here, so an entry the listing shows is the one an edit finds.
///
/// [`normalize_entry_path`]: crate::infrastructure::archive_entry_name::normalize_entry_path
pub fn normalize_path(path: &str) -> String {
    let normalized = crate::infrastructure::archive_entry_name::normalize_entry_path(path);
    if !normalized.is_empty() && is_dir_entry_name(path) {
        format!("{normalized}/")
    } else {
        normalized
    }
}

/// Of the ZIP general purpose bit flags, bit 11 (0x0800), which indicates that the file name is
/// UTF-8.
pub const ZIP_UTF8_FLAG: u16 = 0x0800;

/// Returns whether the UTF-8 flag is set in the value of `ZipFile::flags().as_u16()`.
///
/// zip 9 also sets this bit when it adopts the Unicode Path extension (0x7075), so it is
/// equivalent to "the name was interpreted as UTF-8" of zip 8 and earlier.
pub fn has_utf8_flag(flags: u16) -> bool {
    flags & ZIP_UTF8_FLAG != 0
}

/// Decodes a ZIP entry name into a string.
///
/// In the ZIP specification the encoding of the file name is decided by **general purpose bit
/// flag 11 (the UTF-8 flag)**. But `ZipFile::name()` of zip 9 does not look at this flag; it
/// decodes by "read as UTF-8 first, CP437 if that fails" (up to zip 8 it was flag ON → UTF-8,
/// OFF → CP437). So the flag must not be inferred from whether the result of `name()` matches
/// `name_raw()`: even with the flag OFF, raw bytes that happen to be valid UTF-8 match, and the
/// configured code page is ignored. The caller passes `name_raw()` and the bool obtained by
/// passing `flags().as_u16()` through [`has_utf8_flag`].
///
/// The rule: if "`utf8_flag` is ON and raw is valid UTF-8" or "raw is ASCII only", raw is turned
/// into a string as it is. Otherwise (flag OFF, or flag ON but invalid UTF-8) raw is decoded again
/// with the configured code page.
///
/// Example: `b"\xC2\xA9.txt"` in CP437 is `┬⌐.txt`, but read as UTF-8 it is `©.txt`.
pub fn decode_entry_name(raw: &[u8], utf8_flag: bool, code_page: u32) -> String {
    if raw.is_ascii() {
        return String::from_utf8_lossy(raw).into_owned();
    }
    if utf8_flag && let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    code_page::decode(raw, code_page)
}

/// Whether a ZIP entry name denotes a directory (it ends with `/` or `\`).
///
/// The rule is the same as in the `zip` crate, but **the name passed in is different**.
/// `ZipFile::is_dir()` looks at the name the crate decoded (CP437 without the UTF-8 flag), so a
/// name that ends with a **character whose second byte is 0x5C**, such as `表` (`0x95 0x5C`) in
/// CP932, looks as if it ends with `\` and a file is misjudged to be a directory. Passing a name
/// that went through [`decode_entry_name`] here avoids it.
///
/// This is the shared point that lets the browsing side (`ZipArchiveProvider`) and the extraction
/// side (`local_filesystem::archive`) use the same judgment. If only one side judges by the
/// decoded name, the two disagree: the listing treats the same entry as a directory and the
/// extraction as a file (#1283).
pub fn is_dir_entry_name(name: &str) -> bool {
    name.ends_with('/') || name.ends_with('\\')
}

/// Converts a zip::DateTime to a SystemTime.
///
/// The date and time held by the ZIP local header / central directory are in MS-DOS format, a
/// local time without time zone information, so they are interpreted as local time (#1154).
pub fn zip_datetime_to_system_time(dt: zip::DateTime) -> Option<SystemTime> {
    dos_time::dos_ymd_hms_to_system_time(
        dt.year() as i32,
        dt.month() as u32,
        dt.day() as u32,
        dt.hour() as u32,
        dt.minute() as u32,
        dt.second() as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::code_page::CP_UTF8;
    use chrono::{Datelike, Timelike};
    use zip::DateTime;

    /// The MS-DOS date and time of ZIP are interpreted as local time (#1154).
    ///
    /// Tests run only in the time zone of the machine running them
    /// (docs/dev/development/testing_strategy.md, "Time zone and code page"), so this verifies
    /// not "what time it is in UTC" but "the wall clock of the input == the wall clock of the
    /// same `DateTime<Local>` that the display side uses".
    #[test]
    fn test_zip_datetime_conversion() {
        // 2024-01-01 12:00:00
        let dt = DateTime::from_date_and_time(2024, 1, 1, 12, 0, 0).unwrap();
        let system_time = zip_datetime_to_system_time(dt).expect("Conversion failed");

        let datetime: chrono::DateTime<chrono::Local> = system_time.into();
        assert_eq!(datetime.year(), 2024);
        assert_eq!(datetime.month(), 1);
        assert_eq!(datetime.day(), 1);
        assert_eq!(datetime.hour(), 12);
        assert_eq!(datetime.minute(), 0);
        assert_eq!(datetime.second(), 0);
    }

    // ── Key encoding (#2178) ────────────────────────────────────────────────

    /// `秘密` in CP932 (the bytes a Windows tool passes).
    const SJIS_HIMITSU: &[u8] = b"\x94\xe9\x96\xa7";

    /// A non-ASCII key goes in the order archive code page → ANSI code page → UTF-8.
    ///
    /// With UTF-8 alone (the original implementation) the archives made by bsdtar and old 7-Zip
    /// cannot be opened, and with the ACP alone the archives made by Unix tools cannot be opened.
    /// The archive's code page comes first because it is the side the user can override, with the
    /// same value as for names.
    #[test]
    fn password_candidates_try_the_archive_code_page_then_ansi_then_utf8() {
        // When the setting is the default (same as the ACP): folded into two.
        assert_eq!(
            password_candidates("秘密", 932, 932),
            vec![SJIS_HIMITSU.to_vec(), "秘密".as_bytes().to_vec()]
        );
        // When the archive's override differs from the ACP (a GBK archive on Japanese Windows):
        // three, the override first.
        assert_eq!(
            password_candidates("秘密", 936, 932),
            vec![
                b"\xc3\xd8\xc3\xdc".to_vec(),
                SJIS_HIMITSU.to_vec(),
                "秘密".as_bytes().to_vec()
            ]
        );
        assert_eq!(password_bytes("秘密", 932), SJIS_HIMITSU);
    }

    /// With an ASCII key and a UTF-8 environment all the candidates are the same bytes, so there is
    /// one candidate — trying the same key twice only doubles the time it takes to say
    /// "Incorrect password" for a wrong key and gains nothing.
    #[test]
    fn ascii_and_utf8_code_pages_yield_a_single_candidate() {
        assert_eq!(
            password_candidates("hunter2", 932, 1252),
            vec![b"hunter2".to_vec()]
        );
        assert_eq!(
            password_candidates("秘密", CP_UTF8, CP_UTF8),
            vec!["秘密".as_bytes().to_vec()]
        );
    }

    /// A key that contains characters a code page cannot represent skips that code page — a
    /// different key degraded to similar characters by best-fit is not mixed into the candidates
    /// (the side where `code_page::encode` returns `None`). If none can represent it, UTF-8 alone
    /// remains, and the creation side uses the same single one.
    #[test]
    fn a_key_the_code_page_cannot_carry_falls_back_to_utf8() {
        let key = "pass\u{1F511}word";
        assert_eq!(
            password_candidates(key, 932, 1252),
            vec![key.as_bytes().to_vec()]
        );
        assert_eq!(password_bytes(key, 932), key.as_bytes());
        // Characters absent from 1252 but present in 932: skip 1252, leaving 932 and UTF-8.
        assert_eq!(
            password_candidates("秘密", 1252, 932),
            vec![SJIS_HIMITSU.to_vec(), "秘密".as_bytes().to_vec()]
        );
    }

    #[test]
    fn test_is_macosx_metadata() {
        assert!(is_macosx_metadata("__MACOSX"));
        assert!(is_macosx_metadata("__MACOSX/test.txt"));
        assert!(!is_macosx_metadata("test.txt"));
        assert!(!is_macosx_metadata("folder/__MACOSX"));
    }

    /// The directory judgment looks only at the end of the name. `ò\`, which is `表` (0x95 0x5C)
    /// of CP932 decoded as CP437, looks like a "directory", but a correctly decoded `表` is a
    /// file — this difference is the key to aligning the classification of the browsing and
    /// extraction sides (#1283 / PR#1284 review P2).
    #[test]
    fn test_is_dir_entry_name() {
        assert!(is_dir_entry_name("dir/"));
        assert!(
            is_dir_entry_name("dir\\"),
            "a name ending with `\\` is treated as in the zip crate"
        );
        assert!(!is_dir_entry_name("file.txt"));
        assert!(!is_dir_entry_name(""));

        let raw: &[u8] = b"\x95\x5c";
        assert!(
            is_dir_entry_name(&decode_entry_name(raw, false, CP437)),
            "it looks like a directory when decoded as CP437"
        );
        assert!(
            !is_dir_entry_name(&decode_entry_name(raw, false, CP932)),
            "decoded as CP932 it is a file named `表`"
        );
    }

    #[test]
    fn test_normalize_path() {
        assert_eq!(normalize_path("path\\to\\file"), "path/to/file");
        assert_eq!(
            normalize_path("path/already/normalized"),
            "path/already/normalized"
        );
    }

    /// `.` segments are dropped while a trailing `/` survives (#3193): the names Windows'
    /// `tar.exe -a` writes become the plain ones, and a bare `./` becomes the root.
    #[test]
    fn normalize_path_drops_dot_segments_and_keeps_the_dir_slash() {
        for (raw, want) in [
            ("./", ""),
            (".", ""),
            ("./folder/", "folder/"),
            ("./hello.txt", "hello.txt"),
            (".\\folder\\inner.txt", "folder/inner.txt"),
            ("a/./b/", "a/b/"),
            ("../up.txt", "../up.txt"),
            (".hidden", ".hidden"),
        ] {
            assert_eq!(normalize_path(raw), want, "normalize_path({raw:?})");
        }
    }

    /// CP932 (Windows code page number)
    const CP932: u32 = 932;
    /// CP437 (Windows code page number)
    const CP437: u32 = 437;

    #[test]
    fn test_decode_entry_name_ascii_is_kept_regardless_of_flag() {
        let raw: &[u8] = b"hello.txt";
        for flag in [false, true] {
            assert_eq!(decode_entry_name(raw, flag, CP932), "hello.txt");
            assert_eq!(decode_entry_name(raw, flag, CP437), "hello.txt");
            assert_eq!(decode_entry_name(raw, flag, CP_UTF8), "hello.txt");
        }
    }

    #[test]
    fn test_decode_entry_name_utf8_flag_on_japanese() {
        // UTF-8 flag ON and valid UTF-8: kept as is regardless of code_page
        let raw: &[u8] = "日本語.txt".as_bytes();
        assert_eq!(decode_entry_name(raw, true, CP437), "日本語.txt");
        assert_eq!(decode_entry_name(raw, true, CP932), "日本語.txt");
    }

    #[test]
    fn test_decode_entry_name_cp932_japanese_with_flag_off() {
        // `日`(0x93 0xFA) `本`(0x96 0x7B) `語`(0x8C 0xEA) .txt
        let raw: &[u8] = b"\x93\xfa\x96\x7b\x8c\xea.txt";
        assert_eq!(decode_entry_name(raw, false, CP932), "日本語.txt");
    }

    #[test]
    fn test_decode_entry_name_cp437_box_drawing_with_flag_off() {
        // 0xB3 = '│' (U+2502)
        let raw: &[u8] = b"\xb3.txt";
        assert_eq!(decode_entry_name(raw, false, CP437), "│.txt");
    }

    #[test]
    fn test_decode_entry_name_valid_utf8_bytes_with_flag_off_uses_code_page() {
        // Important: even if the bytes happen to be valid UTF-8, with the UTF-8 flag OFF the
        // configured code page takes priority.
        // \xC2\xA9.txt is `©.txt` as UTF-8, but `┬⌐.txt` with the CP437 setting.
        let raw: &[u8] = b"\xc2\xa9.txt";
        assert!(
            std::str::from_utf8(raw).is_ok(),
            "precondition: raw happens to be valid UTF-8"
        );
        assert_eq!(
            decode_entry_name(raw, false, CP437),
            "┬⌐.txt",
            "with the UTF-8 flag OFF, code_page should be used even if raw is valid UTF-8"
        );
    }

    #[test]
    fn test_decode_entry_name_utf8_flag_on_but_invalid_utf8_uses_code_page() {
        let raw: &[u8] = b"\x93\xfa\x96\x7b.txt";
        #[allow(invalid_from_utf8)]
        let invalid = std::str::from_utf8(raw).is_err();
        assert!(invalid, "precondition: invalid UTF-8");
        assert_eq!(decode_entry_name(raw, true, CP932), "日本.txt");
    }

    #[test]
    fn test_has_utf8_flag() {
        assert!(has_utf8_flag(0x0800));
        assert!(has_utf8_flag(0x0801));
        assert!(!has_utf8_flag(0));
        assert!(!has_utf8_flag(0x0001));
    }
}
