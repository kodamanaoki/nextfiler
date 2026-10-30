//! Input interpretation for bulk folder creation (#1365).
//!
//! A group of pure functions that extract the hierarchy lists of the folders to create from the
//! single input field of the "New Folder" dialog. Items are separated by `|` and line breaks, and
//! hierarchy levels by `\` and `/`. Absolute paths, `.` / `..`, drive specifications and names that
//! cannot be created are rejected at the input stage, so that no creation outside the parent or in
//! an unintended place can occur. A multi-line paste is folded into a single `|`-separated line by
//! [`join_pasted_lines`].

use crate::domain::file_name::is_generatable_name;

/// A failure of input interpretation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkDirInputError {
    /// There is not a single item to create.
    Empty,
    /// An absolute path that starts with a separator (`\a`, `/a`, `\\server`). The original text of
    /// the item (after trim).
    AbsolutePath(String),
    /// A segment that is `.` / `..`, a drive specification, or a name that cannot be created.
    InvalidSegment(String),
}

fn is_line_break(c: char) -> bool {
    c == '\n' || c == '\r'
}

fn is_hierarchy_separator(c: char) -> bool {
    c == '\\' || c == '/'
}

/// Interprets the input into a sequence of segments per item.
///
/// Leading and trailing whitespace, empty items and empty segments are discarded, and items that
/// are duplicates when compared case-insensitively are discarded, keeping the spelling that came
/// first (the order is the input order).
pub fn parse_bulk_dir_input(input: &str) -> Result<Vec<Vec<String>>, BulkDirInputError> {
    let mut result: Vec<Vec<String>> = Vec::new();
    let mut seen: std::collections::HashSet<Vec<String>> = std::collections::HashSet::new();
    for raw in input.split(|c: char| c == '|' || is_line_break(c)) {
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        if item.starts_with(is_hierarchy_separator) {
            return Err(BulkDirInputError::AbsolutePath(item.to_string()));
        }
        let mut segments: Vec<String> = Vec::new();
        for seg in item.split(is_hierarchy_separator) {
            let seg = seg.trim();
            if seg.is_empty() {
                continue;
            }
            let is_drive = seg.chars().nth(1) == Some(':');
            if seg == "." || seg == ".." || is_drive || !is_generatable_name(seg) {
                return Err(BulkDirInputError::InvalidSegment(seg.to_string()));
            }
            segments.push(seg.to_string());
        }
        if segments.is_empty() {
            continue;
        }
        let key: Vec<String> = segments.iter().map(|s| s.to_lowercase()).collect();
        if seen.insert(key) {
            result.push(segments);
        }
    }
    if result.is_empty() {
        Err(BulkDirInputError::Empty)
    } else {
        Ok(result)
    }
}

/// Whether the interpretation result is only "one item with no hierarchy" (whether it can be
/// treated the same as the conventional single-folder creation).
pub fn is_single_plain(entries: &[Vec<String>]) -> bool {
    entries.len() == 1 && entries[0].len() == 1
}

/// Whether `text` contains a line break (CRLF / LF / CR).
pub fn contains_line_break(text: &str) -> bool {
    text.contains(is_line_break)
}

/// Folds a multi-line paste into a single line separated by `" | "`. Each line is trimmed and empty
/// lines are discarded. Input that contains no line break is returned as is (not even trimmed).
pub fn join_pasted_lines(text: &str) -> String {
    if !contains_line_break(text) {
        return text.to_string();
    }
    text.split(is_line_break)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" | ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&[&str]]) -> Vec<Vec<String>> {
        items
            .iter()
            .map(|i| i.iter().map(|s| s.to_string()).collect())
            .collect()
    }

    #[test]
    fn parse_splits_on_pipe_and_newlines() {
        let r = parse_bulk_dir_input("a|b\r\nc\nd\re").unwrap();
        assert_eq!(r, v(&[&["a"], &["b"], &["c"], &["d"], &["e"]]));
    }

    #[test]
    fn parse_splits_hierarchy_on_both_separators() {
        assert_eq!(
            parse_bulk_dir_input("a\\b/c").unwrap(),
            v(&[&["a", "b", "c"]])
        );
    }

    #[test]
    fn parse_trims_and_drops_empty_entries_and_segments() {
        let r = parse_bulk_dir_input(" a | | b\\\\c\\ ").unwrap();
        assert_eq!(r, v(&[&["a"], &["b", "c"]]));
    }

    #[test]
    fn parse_dedups_case_insensitively_keeping_first() {
        assert_eq!(parse_bulk_dir_input("A|a|b").unwrap(), v(&[&["A"], &["b"]]));
    }

    #[test]
    fn parse_rejects_dot_segments() {
        assert_eq!(
            parse_bulk_dir_input("a\\..\\b"),
            Err(BulkDirInputError::InvalidSegment("..".into()))
        );
        assert_eq!(
            parse_bulk_dir_input("."),
            Err(BulkDirInputError::InvalidSegment(".".into()))
        );
    }

    #[test]
    fn parse_rejects_absolute_and_drive() {
        assert_eq!(
            parse_bulk_dir_input("\\a"),
            Err(BulkDirInputError::AbsolutePath("\\a".into()))
        );
        assert_eq!(
            parse_bulk_dir_input("/a"),
            Err(BulkDirInputError::AbsolutePath("/a".into()))
        );
        assert_eq!(
            parse_bulk_dir_input("C:\\a"),
            Err(BulkDirInputError::InvalidSegment("C:".into()))
        );
        assert_eq!(
            parse_bulk_dir_input("\\\\srv\\s"),
            Err(BulkDirInputError::AbsolutePath("\\\\srv\\s".into()))
        );
    }

    #[test]
    fn parse_rejects_invalid_names() {
        for bad in ["a*b", "con", "a."] {
            assert_eq!(
                parse_bulk_dir_input(bad),
                Err(BulkDirInputError::InvalidSegment(bad.into())),
                "{bad}"
            );
        }
    }

    #[test]
    fn parse_empty_input_is_error() {
        assert_eq!(parse_bulk_dir_input(""), Err(BulkDirInputError::Empty));
        assert_eq!(
            parse_bulk_dir_input(" | \n "),
            Err(BulkDirInputError::Empty)
        );
    }

    #[test]
    fn is_single_plain_true_for_one_flat_entry() {
        assert!(is_single_plain(&v(&[&["a"]])));
    }

    #[test]
    fn is_single_plain_false_for_many_or_nested() {
        assert!(!is_single_plain(&v(&[&["a"], &["b"]])));
        assert!(!is_single_plain(&v(&[&["a", "b"]])));
    }

    #[test]
    fn join_pasted_lines_joins_trimmed_nonempty_lines() {
        assert_eq!(join_pasted_lines("x \r\n\r\n y\nz \r"), "x | y | z");
    }

    #[test]
    fn join_pasted_lines_without_break_is_unchanged() {
        assert_eq!(join_pasted_lines("  a | b  "), "  a | b  ");
        assert!(!contains_line_break("a|b"));
        assert!(contains_line_break("a\rb"));
    }
}
