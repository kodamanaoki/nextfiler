//! [`SearchQuery`] → the Everything 1.4 search string (#651).
//!
//! The mapping was fixed on 2026-09-14 by sending queries by IPC straight to Everything 1.4.1.1032
//! on the development machine (the table is in "Everything backend" in
//! `docs/dev/development/search_backends.md`):
//!
//! | Condition | Everything syntax | Basis |
//! | --- | --- | --- |
//! | Under the base | `"C:\base\"` (a quoted path with a trailing `\`) | A word that contains `\` is matched against the whole path, and the trailing `\` rejects `C:\base2\` |
//! | Partial name match | `"term"` | Inside quotes `|` `!` `:` `<` `>` `.` are **all literal** |
//! | Name wildcard mask | `"*.docx"` | Inside quotes too, `*` / `?` are wildcards and **match the whole name** = the same as the `NameMatcher` mask (`"*.rs"` 711 hits = the same count as a scan, `?` is one code point, case-insensitivity covers non-ASCII too. Measured 2026-09-22) |
//! | `type:<group>` | `ext:a;b;c` | Several extensions separated by `;` |
//! | `type:folder` / `type:file` | `folder:` / `file:` | |
//! | `after:YYYY-MM-DD` | `dm:>=YYYY-MM-DD` | From 0:00 local time (the same as `SearchMatcher`) |
//!
//! **Conditions it does not take on** make [`supports_query`] return false, and the registry goes
//! on to the recursive scan:
//!
//! - A mask (a word that contains `*` / `?`) that contains `;` or `[` — both are literal inside
//!   quotes (`"*.rs;*.ftl"` 0 hits and `"[s]earch_query.rs"` 0 hits were measured), so the answer
//!   differs from the OR / character set of `NameMatcher`.
//! - A word with whitespace at either end (`NameMatcher::parse` trims, but Everything's quoted
//!   phrase reads whitespace literally, so the result would not be a superset).
//! - A word that contains `"`. It would close the quote (it is also a word known to match no row,
//!   because a Windows file name cannot hold it).
//! - A raw extension of `type:` that contains `;` `|` `!` `<` `>` `"` `*` `?` `:` whitespace or
//!   `\`. The value of `ext:` cannot be protected by quotes, and `;` is read as the separator of
//!   several extensions (`type:foo;bar` → "`foo` or `bar`").
//! - `content:`. `content:` of Everything 1.4 really reads the files instead of using the index,
//!   so it is only as fast as a scan.
//! - `empty:folders`. "Effectively empty" cannot be decided without looking at the recursive
//!   contents underneath, and the index has no such information.
//! - A regular-expression word (`m/…/`). Everything has a regular-expression mode too, but its
//!   dialect differs (a `regex:` prefix, and a syntax that does not match the `regex` crate), so
//!   the answers would not line up with the `regex` crate of the scan.
//!
//! `tag:` is not sent to the index. The assignment table is in the local `tags.toml`, and
//! `SearchFileSystem` checks it with the same predicate (`ItemFilter`) however the items were
//! collected (the convention of #1319). Metadata conditions (`width:` etc., #2572) get the same
//! treatment: they are not sent to the index, and a later stage narrows by reading the real files
//! (the word that is sent stays a superset).

use crate::domain::name_matcher::{is_mask, is_regex};
use crate::domain::virtual_path::{FileTypeGroup, SearchQuery, TypeFilter};
use std::path::Path;

/// The long-path prefix. Everything does not know it (paths in the index look like `C:\...`).
const EXTENDED_PATH_PREFIX: &str = r"\\?\";

/// The character that would close the quote.
const QUOTE: char = '"';

/// Characters that, when they appear in a mask (a word that contains `*` / `?`), make the answer
/// differ from `NameMatcher` even inside quotes (`;` is literal instead of an OR, and `[` is
/// literal instead of a character set; see the module doc for the measurements).
const MASK_UNMAPPABLE: [char; 2] = [';', '['];

/// Characters that Everything reads as operators inside the value of `ext:` (`;` separates several
/// extensions; the rest are operators, functions, quotes, wildcards and whitespace of the whole
/// search string). `ext:` cannot be protected by quotes, so an extension that contains one of them
/// cannot be expressed — mapping `type:foo;bar` to `ext:foo;bar` would mean "`foo` or `bar`", and
/// `x.foo;bar`, which a scan would match, would not even come up as a candidate (a review finding
/// of PR#2096).
const EXT_OPERATORS: [char; 12] = [';', '|', '!', '<', '>', '"', '*', '?', ':', ' ', '\t', '\\'];

/// Whether the condition `query` can be expressed exactly in the index's syntax. False if any of
/// the "conditions it does not take on" in the module description applies.
pub fn supports_query(query: &SearchQuery) -> bool {
    let term = query.term.as_str();
    !term.contains(QUOTE)
        && term.trim() == term
        && !(is_mask(term) && term.contains(MASK_UNMAPPABLE))
        && !is_regex(term)
        && query.content.is_empty()
        && !query.empty_folders
        && !matches!(&query.file_type, Some(TypeFilter::Extension(ext)) if ext.contains(EXT_OPERATORS))
}

/// Returns the **spelling of the base in the index** with a trailing `\` (`C:\base` → `C:\base\`,
/// `C:\` → `C:\`, `\\?\C:\x` → `C:\x\`). Both placing it at the head of the search string and
/// checking whether a returned row is inside the base use this value — deriving them separately
/// would forget to strip `\\?\` in one of them.
pub fn base_prefix(base: &Path) -> String {
    let raw = base.to_string_lossy();
    let raw = raw.strip_prefix(EXTENDED_PATH_PREFIX).unwrap_or(&raw);
    let mut prefix = raw.replace('/', "\\");
    if !prefix.ends_with('\\') {
        prefix.push('\\');
    }
    prefix
}

/// The Everything search string that looks up `query` under `base`.
///
/// The caller calls it only when [`supports_query`] is true. Passing a false condition does not
/// panic; the result is a string that silently drops the parts that cannot be expressed
/// (`content:` etc.) — the convention of checking `supports_query` first exists so that such a
/// result is not reported as "matched".
///
/// A mask is passed quoted as well. Wildcards work inside quotes (measured).
pub fn build_search(base: &Path, query: &SearchQuery) -> String {
    let mut parts: Vec<String> = vec![format!("\"{}\"", base_prefix(base))];
    if !query.term.is_empty() {
        parts.push(format!("\"{}\"", query.term));
    }
    match &query.file_type {
        Some(TypeFilter::Group(FileTypeGroup::Folder)) => parts.push("folder:".to_string()),
        Some(TypeFilter::Group(FileTypeGroup::File)) => parts.push("file:".to_string()),
        Some(TypeFilter::Group(group)) => {
            parts.push(format!("ext:{}", group.extensions().join(";")));
        }
        Some(TypeFilter::Extension(ext)) => parts.push(format!("ext:{ext}")),
        None => {}
    }
    if let Some(date) = query.modified_since {
        parts.push(format!("dm:>={}", date.format("%Y-%m-%d")));
    }
    parts.join(" ")
}
