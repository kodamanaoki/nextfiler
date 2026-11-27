//! Rules for decomposing the file name itself.
//!
//! "Where the extension starts" must not be judged separately by batch rename (#43) and the
//! truncation of names in the list (#1470). If the rules split, a discrepancy shows up on the
//! surface, such as a tail that rename treats as an extension being elided as part of the stem in
//! drawing. **There is one rule, here.**

/// The **default separator character** used when folding a location into a name in a flatten
/// copy / flatten move (#1479).
///
/// AFxW's "flatten copy" also defaults to `_`. It can be changed with the setting
/// `file_operations.flatten_separator`.
pub const DEFAULT_FLATTEN_SEPARATOR: char = '_';

/// The upper limit on the length of one file name component (in UTF-16 units).
///
/// 255 for all of NTFS / FAT / ReFS. **A name that exceeds this is always rejected at the
/// destination**, so if an assembled name goes beyond it, it is treated as not having been
/// assembled ([`is_generatable_name`]).
pub const MAX_NAME_UTF16_UNITS: usize = 255;

/// Whether `c` can be used **as one character of a file name** (#1479).
///
/// What it rejects are the characters Windows does not allow in file names (`\ / : * ? " < > |`)
/// and control characters. It is narrower than
/// [`is_plain_child_name`](crate::domain::fs_boundary_path::is_plain_child_name) — that one asks
/// "can it point at one level of a boundary path", and lets `*` and `?` through (there are FSes
/// that actually have such names). **The spelling that this one produces** leans toward what always
/// becomes a name at the destination.
///
/// It is a per-character judgment, so the validity of the whole name is not decided by it (a
/// trailing dot, empty, and `..` cannot be known without looking at the sequence). The one that
/// looks at the whole is [`is_generatable_name`].
pub fn is_usable_in_name(c: char) -> bool {
    !c.is_control() && !matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
}

/// Whether `name` is a reserved device name (`CON` itself, or a form with an extension attached
/// such as `CON.txt`).
///
/// **There is one rule, here.** If the input check of the local FS (`validate_new_file_name`), the
/// check of names assembled by NextFiler ([`is_generatable_name`]) and the temporary-copy naming of
/// `diff_temp` (#3252) judged separately, **a spelling that only one of them lets through would
/// arise** — in fact the flatten copy of #1479, with the separator set to `.`, made `CON.txt` from
/// the location `CON`, and that passed the generation-side check and failed the local check (the
/// re-raised review P2).
///
/// # The set
///
/// `CON`, `PRN`, `AUX`, `NUL`, `CONIN$`, `CONOUT$`, and `COM` / `LPT` followed by one of `1`-`9` or
/// the superscripts `¹ ² ³` (U+00B9, U+00B2, U+00B3), compared ASCII case-insensitively. What it
/// looks at is the part before the first dot (trailing whitespace is dropped), so `CON`, `CON.txt`
/// and `CON .txt` are all reserved.
///
/// # What was measured, and what is not guaranteed
///
/// Measured on Windows 11 26H2 (build 26300), NTFS. Through a full path (`C:\dir\NAME`,
/// `CreateFileW` with `CREATE_NEW`) only bare `NUL` opened as a device (`\\.\NUL`); bare `CON`,
/// `PRN`, `AUX`, `COM1`-`COM9`, `LPT1`-`LPT9`, `CONIN$`, `CONOUT$`, `COM¹` and `LPT¹`, and every
/// form with an extension (`CON.txt`, `CON .txt`, `NUL.txt`, `COM¹.txt`) created ordinary files.
/// Through a relative bare name (`RtlIsDosDeviceName_U` / `GetFullPathNameW`) `CON`, `AUX`, `NUL`,
/// `COM1`, `LPT9`, `CONIN$` and `COM¹` are devices, and none of them is with an extension.
///
/// Windows 10 (a supported OS) was **not measured**; it is known to treat `CON.txt` and the like as
/// devices. These observations are not a guaranteed contract, so the rule **stays on the strict
/// side**: the union of the spellings that the two earlier implementations rejected, not the
/// narrowest set that the Windows 11 measurement would allow.
///
/// `COM0` / `LPT0` are **not** included: they were measured not to be devices even when bare.
pub fn is_reserved_device_name(name: &str) -> bool {
    let stem = match name.find('.') {
        Some(dot) => name[..dot].trim_end(),
        None => name.trim_end(),
    };
    is_reserved_device_stem(stem)
}

/// Whether `stem`, **taken whole**, is one of the reserved device names of
/// [`is_reserved_device_name`] — no extension is cut off and no whitespace is trimmed.
///
/// This is the matching that [`is_reserved_device_name`] applies after it has cut the stem. It is
/// separate for the check of names that **already exist** (`win32_path`, #3252 review P2): there,
/// `CON\u{3000}` (an ideographic space, which `str::trim_end` drops but Windows keeps as part of
/// the name) is an ordinary item and must not be classified like `CON`. The trimming belongs to
/// the strict side that decides names about to be made.
pub fn is_reserved_device_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    // `get` returns `None` when byte 3 is not a character boundary, so a non-ASCII start is safe.
    let (Some(prefix), Some(digit)) = (upper.get(..3), upper.get(3..)) else {
        return false;
    };
    matches!(prefix, "COM" | "LPT")
        && matches!(
            digit,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
}

/// Whether **a name assembled by NextFiler** may be handed to the destination (#1479 review P2).
///
/// # Why [`is_plain_child_name`] is not enough
///
/// What that one rejects is only empty, `.`, `..`, `/` `\` `:`, and it **lets through** `* ? " < >
/// |`, control characters and overly long names, which Windows does not allow. The segments of a
/// location are the real names of the enumerated FS, and Google Drive can put `*` in a folder name,
/// so folding `x.txt` that lives in `a*b` gives `a*b_x.txt` — if this is handed over as a "validated
/// destination name", a flatten copy to local fails to transfer at the new name of
/// `IFileOperation::CopyItem`. The convention "if it would not become a real name, keep the
/// source's name" **holds only when the rejecting condition includes this spelling**.
///
/// # A rule for names about to be made, not for names that already exist
///
/// The judgment is fixed to the strict side (Windows's rules) because it is not worth loosening it
/// again per destination FS. If the destination is Google Drive it would accept `a*b_x.txt`, but
/// **making it for the destination that accepts it** would mean "the same operation gives a
/// different name depending on the kind of destination", which the user cannot predict. If it is not
/// made and falls back to the source's name, a collision merely falls to the overwrite confirmation
/// and nothing is lost.
///
/// **Reserved device names are also checked** (the re-raised review P2). "The separator and the
/// segment always go in front, so `CON.txt` is not born" does not hold — the separator character can
/// be changed by a setting, and `.` is a valid single character, so `CON.txt` comes straight out of
/// the location `CON` and the name `txt`. If it is not checked on the generation side, what remains
/// is a **transfer failure** rather than a fallback to the original name.
///
/// [`is_plain_child_name`]: crate::domain::fs_boundary_path::is_plain_child_name
pub fn is_generatable_name(name: &str) -> bool {
    crate::domain::fs_boundary_path::is_plain_child_name(name)
        && name.chars().all(is_usable_in_name)
        // A trailing dot / space is silently dropped by the normal namespace (#1719 / #1720). A
        // dropped name can point at a neighboring item, so the making side avoids it from the start.
        && !name.ends_with('.')
        && !name.ends_with(' ')
        && !is_reserved_device_name(name)
        && name.encode_utf16().count() <= MAX_NAME_UTF16_UNITS
}

/// Splits `name` into (name part, extension). The extension is from the last `.` onward (including
/// the `.`). A leading dot alone (`.gitignore`) and a trailing dot (`a.`) are not treated as an
/// extension.
pub fn split_stem_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        // A leading dot is not an extension (`.gitignore`). A trailing dot is not treated as an
        // extension either.
        Some(idx) if idx > 0 && idx + 1 < name.len() => (&name[..idx], &name[idx..]),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_stem_ext_variants() {
        assert_eq!(split_stem_ext("a.txt"), ("a", ".txt"));
        assert_eq!(split_stem_ext("archive.tar.gz"), ("archive.tar", ".gz"));
        assert_eq!(split_stem_ext("noext"), ("noext", ""));
        assert_eq!(split_stem_ext(".gitignore"), (".gitignore", ""));
        assert_eq!(split_stem_ext("trailing."), ("trailing.", ""));
    }

    const RESERVED: [&str; 30] = [
        "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM1", "COM2", "COM3", "COM4", "COM5",
        "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7",
        "LPT8", "LPT9", "COM¹", "COM²", "COM³", "LPT¹", "LPT²", "LPT³",
    ];

    #[test]
    fn reserved_device_names_are_rejected_with_and_without_extension() {
        for name in RESERVED {
            let lower = name.to_lowercase();
            for form in [
                name.to_string(),
                lower.clone(),
                format!("{name}.txt"),
                format!("{name} .txt"),
                format!("{name}.tar.gz"),
            ] {
                assert!(is_reserved_device_name(&form), "{form:?} must be reserved");
            }
        }
    }

    /// The whole-name matching used for existing items does not trim, while the creation-side
    /// check does (#3252 review P2): `CON\u{3000}` is an ordinary existing item, but making it is
    /// still refused on the strict side.
    #[test]
    fn stem_matching_takes_the_name_whole() {
        assert!(is_reserved_device_stem("con"));
        assert!(is_reserved_device_stem("COM¹"));
        for name in ["CON\u{3000}", "CON ", "CON.txt", "COM1\u{3000}"] {
            assert!(
                !is_reserved_device_stem(name),
                "{name:?} is not taken whole"
            );
        }
        assert!(is_reserved_device_name("CON\u{3000}"));
    }

    #[test]
    fn device_name_look_alikes_stay_allowed() {
        for name in [
            "CONSOLE", "COM10", "LPT", "COM", "CONIN", "CONTACT", "COM0", "LPT0", "CLOCK$",
            "CONERR$", "LPT¹0", // Byte 3 falls inside `¹`, which must not panic
            "CO¹",
        ] {
            for form in [name.to_string(), format!("{name}.txt")] {
                assert!(!is_reserved_device_name(&form), "{form:?} must be allowed");
            }
        }
    }
}
