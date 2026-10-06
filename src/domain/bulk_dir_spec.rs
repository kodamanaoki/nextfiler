//! 一括フォルダー作成（#1365）の入力解釈。
//!
//! 「新規フォルダー」ダイアログの 1 本の入力欄から、作るフォルダーの階層列を取り出す純粋関数群。
//! 項目は `|` と改行で区切り、階層は `\` と `/` で区切る。絶対パス・`.` / `..`・ドライブ指定・
//! 作れない名前は入力の段階で拒否し、親の外へ出る作成や意図しない場所への作成を起こさない。
//! 複数行の貼り付けは [`join_pasted_lines`] で `|` 区切りの 1 行へ畳む。

use crate::domain::file_name::is_generatable_name;

/// 入力解釈の失敗。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkDirInputError {
    /// 作るべき項目が 1 つも無い。
    Empty,
    /// 区切りで始まる絶対パス（`\a`、`/a`、`\\server`）。項目の原文（trim 後）。
    AbsolutePath(String),
    /// `.` / `..`・ドライブ指定・作れない名前のセグメント。
    InvalidSegment(String),
}

fn is_line_break(c: char) -> bool {
    c == '\n' || c == '\r'
}

fn is_hierarchy_separator(c: char) -> bool {
    c == '\\' || c == '/'
}

/// 入力を、項目ごとのセグメント列へ解釈する。
///
/// 前後の空白と空の項目・空のセグメントは捨て、大文字小文字を区別せず重複した項目は
/// 最初に出た綴りを残して捨てる（順序は入力順）。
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

/// 解釈結果が「階層の無い 1 項目」だけか（従来の単一フォルダー作成と同じ扱いにできるか）。
pub fn is_single_plain(entries: &[Vec<String>]) -> bool {
    entries.len() == 1 && entries[0].len() == 1
}

/// `text` が改行（CRLF / LF / CR）を含むか。
pub fn contains_line_break(text: &str) -> bool {
    text.contains(is_line_break)
}

/// 複数行の貼り付けを `" | "` 区切りの 1 行へ畳む。各行は trim し、空行は捨てる。
/// 改行を含まない入力はそのまま返す（trim もしない）。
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
