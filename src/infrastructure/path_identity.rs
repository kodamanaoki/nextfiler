//! Path identity (#1502 / PR#1631 review).
//!
//! Decides "do these two paths point at the same file?" **without touching the file system**.
//! Windows paths are case-insensitive, so two spellings that differ only in case
//! (`C:\Ärchiv\a.zip` and `C:\ärchiv\a.zip`) point at the same file.
//!
//! # The decision is delegated to `CompareStringOrdinal(.., TRUE)`
//!
//! A file name is not a linguistic string, so the comparison must be **ordinal**. Microsoft names
//! the case-insensitive mode of `CompareStringOrdinal` for exactly this use
//! ([Handling Sorting in Your Applications]). An implementation that matches sequences folded to
//! upper case with `CharUpperBuffW` **gave the same answer within what was measured**, but that is
//! a measurement, not a guarantee — an "API that converts to upper case" and "the identity of file
//! names" are different promises, so we use the API that claims the latter.
//!
//! [Handling Sorting in Your Applications]:
//!     https://learn.microsoft.com/en-us/windows/win32/intl/handling-sorting-in-your-applications
//!
//! # Do not go through `String` (the #1563 contract)
//!
//! A Windows file name is a sequence of UTF-16 code units and **does not have to be valid
//! UTF-16**. Passing through `to_string_lossy()` collapses every lone surrogate into `U+FFFD`, so
//! **different files look like the same one**. Here the name is handled as `encode_wide()` all the
//! way (the #1563 contract in `local_filesystem/tests.rs` pins down that such names really do come
//! out of a listing). `CompareStringOrdinal` also tells lone surrogates apart as code units when
//! the length is passed explicitly.
//!
//! # Do not touch the file system
//!
//! Bringing paths to their real spelling with `GetLongPathNameW` / `canonicalize` could also fold
//! 8.3 short names and aliases through junctions, but **a single unreachable path blocks for tens
//! of seconds** (#1192 / #1198; 47 seconds at worst, measured on a NAS). This decision is made
//! every time an archive is listed, so no I/O is brought in. The explicit line drawn is that what
//! can be folded goes only as far as **case differences in the same spelling**.

use crate::domain::file_system::NameEquivalence;
use std::path::Path;

/// The UTF-16 code unit sequence of a path. **Neither converted nor folded** (#1563).
///
/// Used to keep it and match it later with [`same_wide`].
pub fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().collect()
}

/// Whether two UTF-16 sequences point at the same file name (ordinal, case-insensitive).
pub fn same_wide(left: &[u16], right: &[u16]) -> bool {
    use windows::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

    // Pass the length explicitly (do not leave it to `-1` null termination). A path never contains
    // `\0`, but being explicit is more faithful to the intent of "compare the code unit sequences
    // as they are", and does not get confused even by a sequence that contains a lone surrogate.
    // SAFETY: Both are valid slices, and the lengths are their real lengths.
    let result = unsafe { CompareStringOrdinal(left, right, true) };
    result == CSTR_EQUAL
}

/// The order in which [`same_wide`] names are equal, for sorting. It is not meant for display.
pub fn order_wide(left: &[u16], right: &[u16]) -> std::cmp::Ordering {
    use windows::Win32::Globalization::{CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal};
    // SAFETY: Both are valid slices, and the lengths are their real lengths.
    match unsafe { CompareStringOrdinal(left, right, true) } {
        CSTR_LESS_THAN => std::cmp::Ordering::Less,
        CSTR_GREATER_THAN => std::cmp::Ordering::Greater,
        _ => std::cmp::Ordering::Equal,
    }
}

/// A key that is equal exactly for the names [`same_wide`] takes for one (#3404). Not meant for
/// display.
pub fn ordinal_key(name: &str) -> String {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::Globalization::{LCMAP_UPPERCASE, LCMapStringEx};
    let source: Vec<u16> = name.encode_utf16().collect();
    if source.is_empty() {
        return String::new();
    }
    // Upper-casing maps one unit to one unit, so the length does not change.
    let mut folded = vec![0u16; source.len()];
    // SAFETY: Both slices outlive the call, and the empty locale name is the invariant locale.
    let written = unsafe {
        LCMapStringEx(
            windows::core::w!(""),
            LCMAP_UPPERCASE,
            &source,
            Some(&mut folded),
            None,
            None,
            LPARAM(0),
        )
    };
    if usize::try_from(written) != Ok(source.len()) {
        log::warn!(
            "LCMapStringEx returned {written} for {} units",
            source.len()
        );
        return name.to_uppercase();
    }
    String::from_utf16_lossy(&folded)
}

/// Whether two paths point at the same file.
pub fn same_path(left: &Path, right: &Path) -> bool {
    same_wide(&wide(left), &wide(right))
}

/// Whether `left` and `right` are the same name in a folder with the rule `rule` (#3391).
///
/// Equal keys ([`NameEquivalence::name_key`]) are enough for every rule except
/// [`NameEquivalence::IgnoreCaseAsWindows`], where Windows has the last word: some names with the
/// same lowercase form coexist in an ordinary folder (`\u{212B}` and `\u{E5}`).
///
/// The keys are compared first, so a pair that lowercasing keeps apart is missed although Windows
/// takes it for one name. Measured over the BMP, that is only the Greek sigma, whose lowercase
/// depends on its place in the word (`ΟΔΟΣ` and `οδοσ`); such a pair counts as two names, as before.
pub fn same_name(rule: NameEquivalence, left: &str, right: &str) -> bool {
    if rule.name_key(left) != rule.name_key(right) {
        return false;
    }
    let wide = |name: &str| name.encode_utf16().collect::<Vec<u16>>();
    rule != NameEquivalence::IgnoreCaseAsWindows || same_wide(&wide(left), &wide(right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    /// A path that contains the lone surrogate `lead`. Changing `lead` gives separate paths that,
    /// in an implementation going through `String`, **collapse into the same `U+FFFD` and can no
    /// longer be told apart** (the same material as `lone_surrogate_name_with` of #1563).
    fn lone_surrogate_path(lead: u16) -> PathBuf {
        let mut wide: Vec<u16> = r"C:\work\".encode_utf16().collect();
        wide.push(lead);
        wide.extend(".zip".encode_utf16());
        PathBuf::from(OsString::from_wide(&wide))
    }

    /// Equal keys and equal names are the same thing for every character that has a case mapping
    /// (#3404), and the candidates of `OwnItems` contain every pair that Windows takes for one name.
    ///
    /// Fails when: the key comes from Unicode lowercasing, which joins `\u{212B}` and `\u{E5}`.
    #[test]
    fn ordinal_keys_are_equal_where_windows_says_so() {
        use crate::domain::job_ui::{OwnItem, OwnItems};
        let wide = |name: &str| name.encode_utf16().collect::<Vec<u16>>();
        for c in (0..=0xFFFF_u32).filter_map(char::from_u32) {
            let variants = c.to_lowercase().chain(c.to_uppercase());
            for other in variants.filter(|other| *other != c) {
                let (name, other) = (format!("x{c}.txt"), format!("x{other}.txt"));
                let same = same_wide(&wide(&name), &wide(&other));
                assert_eq!(
                    ordinal_key(&name) == ordinal_key(&other),
                    same,
                    "{name} {other}"
                );
                if same {
                    let mut own = OwnItems::default();
                    own.note(Path::new("d"), &name, OwnItem::Item(None));
                    assert!(
                        own.find(Path::new("d"), &other, |_| true).is_some(),
                        "{name} {other}"
                    );
                }
            }
        }
    }

    /// ASCII case is folded (spelling variations of drive letters and extensions).
    #[test]
    fn ascii_case_is_folded() {
        assert!(same_path(
            Path::new(r"C:\Temp\Sample.ZIP"),
            Path::new(r"c:\temp\sample.zip")
        ));
    }

    /// **Non-ASCII case is folded too.** Windows opens `C:\Ärchiv\a.zip` and `C:\ärchiv\a.zip` as
    /// the same file, so identity is made to match (a point raised in the PR#1631 re-review).
    #[test]
    fn non_ascii_case_is_folded() {
        assert!(same_path(
            Path::new(r"C:\Ärchiv\a.zip"),
            Path::new(r"C:\ärchiv\a.zip")
        ));
        assert!(same_path(
            Path::new(r"C:\Привет\a.zip"),
            Path::new(r"C:\привет\a.zip")
        ));
        assert!(same_path(
            Path::new(r"C:\Ǳ\a.zip"),
            Path::new(r"C:\ǳ\a.zip")
        ));
    }

    /// **Not every character that has a case mapping is treated as identical.**
    ///
    /// The pairs listed here were chosen by measuring that **NTFS treats them as separate files**
    /// on this development machine (a file created under one name cannot be reached by the other
    /// spelling). The answers of `CompareStringOrdinal` also matched the measurements. This is the
    /// boundary that keeps us from generalizing to "non-ASCII is folded as well", and
    /// **if it changes, it signals that the foundation of identity has changed**.
    ///
    /// - `σίσυφος` / `ΣΊΣΥΦΟΣ`: the final sigma `ς` (U+03C2) is not treated as identical to `Σ`
    /// - `straße` / `STRASSE`: `ß` is not expanded to `SS` (only one-to-one mappings)
    /// - `ﬁle` / `FILE`: the ligature `ﬁ` (U+FB01) is not decomposed
    /// - `ı` / `I`: the Turkish dotless i is not treated as identical to `I`
    #[test]
    fn identity_is_not_full_unicode_case_mapping() {
        for (left, right) in [
            (r"C:\σίσυφος\a.zip", r"C:\ΣΊΣΥΦΟΣ\a.zip"),
            (r"C:\straße\a.zip", r"C:\STRASSE\a.zip"),
            (r"C:\ﬁle\a.zip", r"C:\FILE\a.zip"),
            (r"C:\ı\a.zip", r"C:\I\a.zip"),
        ] {
            assert!(
                !same_path(Path::new(left), Path::new(right)),
                "{left} and {right} were treated as identical. This contradicts the NTFS measurements, so revisit the foundation of identity"
            );
        }
    }

    /// **Lone surrogates are not collapsed.** Two paths that differ only in that code unit stay
    /// distinct.
    #[test]
    fn lone_surrogates_survive_and_stay_distinct() {
        let a = lone_surrogate_path(0xD800);
        let b = lone_surrogate_path(0xD801);
        assert_eq!(
            a.to_string_lossy(),
            b.to_string_lossy(),
            "premise: two paths that a lossy conversion cannot tell apart"
        );

        assert!(!same_path(&a, &b));
        assert!(same_path(&a, &a));
        // The code units are preserved (not turned into U+FFFD).
        assert!(wide(&a).contains(&0xD800));
        assert!(wide(&b).contains(&0xD801));
    }

    /// Only the Windows rule keeps names apart that share a lowercase form (#3391).
    ///
    /// Fails when: the Windows rule falls back to the lowercase form or stops folding case, or the
    /// rule of a cloud file system or of one that distinguishes case changes.
    #[test]
    fn same_name_asks_windows_only_for_its_own_rule() {
        use NameEquivalence::{Exact, IgnoreCase, IgnoreCaseAndAccents, IgnoreCaseAsWindows};
        for (left, right, rule, expected) in [
            ("\u{212B}", "\u{E5}", IgnoreCaseAsWindows, false),
            ("\u{212B}", "\u{E5}", IgnoreCase, true),
            ("\u{212B}", "\u{E5}", IgnoreCaseAndAccents, true),
            ("\u{212B}", "\u{E5}", Exact, false),
            ("\u{C4}.txt", "\u{E4}.TXT", IgnoreCaseAsWindows, true),
            ("Readme.md", "readme.md", IgnoreCaseAsWindows, true),
            ("Readme.md", "readme.md", IgnoreCase, true),
            ("Readme.md", "readme.md", Exact, false),
            ("a", "b", IgnoreCaseAsWindows, false),
        ] {
            assert_eq!(
                same_name(rule, left, right),
                expected,
                "{left:?} {right:?} {rule:?}"
            );
        }
    }

    /// Different paths are different. Two empty paths are the same (it does not fail even at length
    /// 0).
    #[test]
    fn different_paths_are_not_equal() {
        assert!(!same_path(Path::new(r"C:\a.zip"), Path::new(r"C:\b.zip")));
        assert!(!same_path(Path::new(r"C:\a.zip"), Path::new(r"C:\a.zi")));
        assert!(same_path(Path::new(""), Path::new("")));
        assert_eq!(wide(Path::new("")), Vec::<u16>::new());
    }
}
