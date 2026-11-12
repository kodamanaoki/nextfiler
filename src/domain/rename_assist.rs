//! Helpers for the single-item rename dialog (#2676) — formatting a name and cutting out a part of
//! the current name.
//!
//! Each of them only takes **the string currently in the input field** (or the name at the time
//! the dialog was opened) and returns a new string, and none touches the file system. The way of
//! splitting off the extension is [`split_name`] — the same [`split_stem_ext`] as batch rename,
//! with one added exception: if the "extension" side contains whitespace, it is not regarded as an
//! extension (folders are not distinguished either).
//!
//! Every formatting step affects **the stem only** and leaves the extension. If the resulting
//! stem would be empty, nothing is changed (doing nothing is more predictable than leaving `.txt`
//! after "removing the copy suffix" from `(2).txt`).

use crate::domain::file_name::split_stem_ext;

/// Which part of the current name to paste (ALT+F / ALT+W / ALT+E of AFxW).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamePart {
    /// The whole name.
    Whole,
    /// Everything except the extension (the stem).
    Stem,
    /// The extension only. **Without the dot** (`txt`).
    Extension,
}

/// Returns the `part` of `original`. [`NamePart::Extension`] of a name without an extension is
/// empty.
pub fn name_part(original: &str, part: NamePart) -> &str {
    let (stem, ext) = split_name(original);
    match part {
        NamePart::Whole => original,
        NamePart::Stem => stem,
        NamePart::Extension => ext.strip_prefix('.').unwrap_or(ext),
    }
}

/// Removes the suffix added by duplication or collision avoidance (` - コピー` / ` - Copy` /
/// ` - 副本` / ` - 복사본` / ` - Kopie` / ` - copia` / ` - Cópia` / ` - Copie` / ` (2)` / `~1`). `None` if nothing changes.
///
/// Stacked suffixes (`a - コピー - コピー (2)`) are removed repeatedly until none is left. The
/// numbers of ` (N)` and `~N` are limited to 1 to 3 digits — removing even a year such as
/// `報告書 (2023)` would erase the meaning of the name in the name of formatting.
pub fn strip_copy_suffix(name: &str) -> Option<String> {
    map_stem(name, |stem| {
        let mut current = stem;
        while let Some(next) = strip_one_copy_suffix(current) {
            if next.is_empty() {
                break;
            }
            current = next;
        }
        current.to_string()
    })
}

/// Removes the leading digits of the stem (including full-width ones) and the separator right
/// after them (whitespace, `_`, `-`, `.`). `None` if it does not start with a digit, or if removing
/// would leave it empty.
pub fn strip_leading_digits(name: &str) -> Option<String> {
    map_stem(name, |stem| {
        let rest = stem.trim_start_matches(is_digit);
        if rest.len() == stem.len() {
            return stem.to_string();
        }
        rest.trim_start_matches(is_separator).to_string()
    })
}

/// Removes the trailing digits of the stem (including full-width ones) and the separator right
/// before them. `None` if it does not end with a digit, or if removing would leave it empty.
pub fn strip_trailing_digits(name: &str) -> Option<String> {
    map_stem(name, |stem| {
        let rest = stem.trim_end_matches(is_digit);
        if rest.len() == stem.len() {
            return stem.to_string();
        }
        rest.trim_end_matches(is_separator).to_string()
    })
}

/// Splits `name` into (stem, extension). Every helper (formatting, pasting, insertion position)
/// goes through this.
///
/// [`split_stem_ext`] unconditionally takes everything after the last `.` as the extension, so
/// `v1.0 - コピー` (a duplicate of a folder containing a dot) splits into the stem `v1` and the
/// extension `.0 - コピー`, and the removal of the suffix does nothing. **If the "extension"
/// contains whitespace, it is not an extension**, and the whole name is put back as the stem — the
/// suffix of a duplicate or collision avoidance always starts with whitespace, and a real
/// extension has none.
pub fn split_name(name: &str) -> (&str, &str) {
    let (stem, ext) = split_stem_ext(name);
    if ext.chars().any(char::is_whitespace) {
        (name, "")
    } else {
        (stem, ext)
    }
}

/// The range to insert into (`(start, end)` in UTF-16 units). `selection` is the current selection
/// of the input field.
///
/// When `pristine` (the input field has not been edited since opening) and **the whole text is
/// selected, it does not replace but inserts at the end of the stem**. The dialog opens with the
/// whole name selected, so replacing the selection naively would make the name vanish entirely on
/// "insert the date right after opening". When the user selected everything themselves
/// (`pristine` is false), and for a caret or a partial selection, the selection is replaced as it
/// is.
pub fn insertion_range(text: &str, selection: (usize, usize), pristine: bool) -> (usize, usize) {
    let (start, end) = (selection.0.min(selection.1), selection.0.max(selection.1));
    let len = utf16_len(text);
    if pristine && len > 0 && start == 0 && end >= len {
        let stem_end = utf16_len(split_name(text).0);
        return (stem_end, stem_end);
    }
    (start.min(len), end.min(len))
}

/// Applies `f` to the stem and puts the extension back. `None` if nothing changes or the stem would
/// be empty.
fn map_stem(name: &str, f: impl FnOnce(&str) -> String) -> Option<String> {
    let (stem, ext) = split_name(name);
    let new_stem = f(stem);
    if new_stem.is_empty() || new_stem == stem {
        return None;
    }
    Some(format!("{new_stem}{ext}"))
}

/// Removes exactly one suffix. `None` if none can be removed.
fn strip_one_copy_suffix(stem: &str) -> Option<&str> {
    const COPY_MARKERS: [&str; 8] = [
        " - コピー",
        " - Copy",
        " - 副本",
        " - 복사본",
        " - Kopie",
        " - copia",
        " - Cópia",
        " - Copie",
    ];
    if let Some(rest) = strip_numbered(stem, " (", ")") {
        return Some(rest);
    }
    if let Some(rest) = COPY_MARKERS
        .iter()
        .find_map(|marker| stem.strip_suffix(marker))
    {
        return Some(rest);
    }
    strip_numbered(stem, "~", "")
}

/// If it ends with `{open}N{close}`, returns what precedes it (N is 1 to 3 ASCII digits).
fn strip_numbered<'a>(stem: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let body = stem.strip_suffix(close)?;
    let digits = body.len() - body.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if !(1..=3).contains(&digits) {
        return None;
    }
    body[..body.len() - digits].strip_suffix(open)
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

fn is_separator(c: char) -> bool {
    matches!(c, ' ' | '　' | '_' | '-' | '.')
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_explorer_and_nextfiler_copy_suffixes() {
        let cases = [
            ("report - コピー.txt", "report.txt"),
            ("report - コピー (2).txt", "report.txt"),
            ("report - Copy (12).txt", "report.txt"),
            // What Simplified Chinese Windows names a duplicate.
            ("report - 副本.txt", "report.txt"),
            ("report - 副本 (2).txt", "report.txt"),
            // What Korean Windows names a duplicate.
            ("report - 복사본.txt", "report.txt"),
            ("report - 복사본 (2).txt", "report.txt"),
            // What German Windows names a duplicate.
            ("report - Kopie.txt", "report.txt"),
            ("report - Kopie (2).txt", "report.txt"),
            ("report - copia.txt", "report.txt"),
            ("report - copia (2).txt", "report.txt"),
            ("report - Cópia.txt", "report.txt"),
            ("report - Cópia (2).txt", "report.txt"),
            ("report - Copie.txt", "report.txt"),
            ("report - Copie (2).txt", "report.txt"),
            ("report (3).txt", "report.txt"),
            ("report~1.txt", "report.txt"),
            ("report - コピー - コピー.txt", "report.txt"),
            ("New Folder (2)", "New Folder"),
            // A duplicate of a folder containing a dot (if the "extension" has whitespace, the whole
            // name is the stem).
            ("v1.0 - コピー", "v1.0"),
            ("My.Project (2)", "My.Project"),
            ("node.js - Copy", "node.js"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                strip_copy_suffix(input).as_deref(),
                Some(expected),
                "{input}"
            );
        }
    }

    #[test]
    fn keeps_parenthesized_years_and_plain_names() {
        assert_eq!(strip_copy_suffix("報告書 (2023).txt"), None);
        assert_eq!(strip_copy_suffix("plain.txt"), None);
        assert_eq!(strip_copy_suffix("a(2).txt"), None);
        assert_eq!(strip_copy_suffix("a~1234.txt"), None);
    }

    #[test]
    fn strip_never_empties_the_name() {
        assert_eq!(strip_copy_suffix(" (2).txt"), None);
        assert_eq!(strip_leading_digits("2024.txt"), None);
        assert_eq!(strip_trailing_digits("2024.txt"), None);
        // It stops just before the point where it would become empty.
        assert_eq!(
            strip_copy_suffix(" - コピー (2).txt").as_deref(),
            Some(" - コピー.txt")
        );
    }

    #[test]
    fn digits_strip_takes_adjacent_separators_and_keeps_extension() {
        assert_eq!(
            strip_leading_digits("001_photo.jpg").as_deref(),
            Some("photo.jpg")
        );
        assert_eq!(
            strip_leading_digits("０１ - 曲.mp3").as_deref(),
            Some("曲.mp3")
        );
        assert_eq!(
            strip_trailing_digits("photo_001.jpg").as_deref(),
            Some("photo.jpg")
        );
        assert_eq!(strip_trailing_digits("IMG 12").as_deref(), Some("IMG"));
        assert_eq!(strip_leading_digits("photo1.jpg"), None);
        assert_eq!(strip_trailing_digits("1photo.jpg"), None);
        // Digits in the extension (the 3 of `.mp3`) are not part of the stem, so they are left alone.
        assert_eq!(strip_trailing_digits("song.mp3"), None);
        // An "extension" containing whitespace is not an extension.
        assert_eq!(
            strip_trailing_digits("Photos.2024 12").as_deref(),
            Some("Photos.2024")
        );
    }

    #[test]
    fn name_part_variants() {
        assert_eq!(name_part("a.txt", NamePart::Whole), "a.txt");
        assert_eq!(name_part("a.txt", NamePart::Stem), "a");
        assert_eq!(name_part("a.txt", NamePart::Extension), "txt");
        assert_eq!(name_part("archive.tar.gz", NamePart::Extension), "gz");
        assert_eq!(name_part("noext", NamePart::Extension), "");
        assert_eq!(name_part(".gitignore", NamePart::Stem), ".gitignore");
        assert_eq!(name_part(".gitignore", NamePart::Extension), "");
        assert_eq!(name_part("v1.0 - コピー", NamePart::Stem), "v1.0 - コピー");
        assert_eq!(name_part("v1.0 - コピー", NamePart::Extension), "");
    }

    #[test]
    fn whole_selection_inserts_at_stem_end_only_while_pristine() {
        // A select-all right after opening goes to the end of the stem. A reversed selection is the same.
        assert_eq!(insertion_range("report.txt", (0, 10), true), (6, 6));
        assert_eq!(insertion_range("report.txt", (10, 0), true), (6, 6));
        assert_eq!(insertion_range("noext", (0, 5), true), (5, 5));
        assert_eq!(insertion_range("v1.0 - コピー", (0, 10), true), (10, 10));
        // A select-all after the user has edited replaces like an ordinary selection.
        assert_eq!(insertion_range("report.txt", (0, 10), false), (0, 10));
        // A caret and a partial selection stay as they are.
        assert_eq!(insertion_range("report.txt", (3, 3), true), (3, 3));
        assert_eq!(insertion_range("report.txt", (0, 6), true), (0, 6));
        // An empty input field has the caret at 0.
        assert_eq!(insertion_range("", (0, 0), true), (0, 0));
        // Counted in UTF-16 units (a surrogate pair is 2).
        assert_eq!(insertion_range("𠮷.txt", (0, 6), true), (2, 2));
    }
}
