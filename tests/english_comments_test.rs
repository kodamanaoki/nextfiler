//! Comments and scripts are English, except the files still waiting for translation (#2596).
//!
//! # Why a list that can only shrink
//!
//! The comments move to English one unit at a time (D4-1 #2859 … D4-14 #2872). While that runs,
//! the same two things go wrong silently as with the documents (`tests/english_docs_test.rs`):
//!
//! - a **new** file is written with Japanese comments out of habit, and the work to translate grows
//!   behind the translators' backs;
//! - a file is translated but stays on the pending list, so later Japanese comments in it pass.
//!
//! The pending list ([`PENDING_LIST`]) is therefore checked in both directions: a file outside it
//! must have no Japanese, and a file on it must still have some. Translating a unit means removing
//! its section from the list in the same PR. See `docs/dev/development/english_policy.md` §3.4 and
//! §5.
//!
//! # What is checked
//!
//! - **Rust sources**: the comments, doc comments included. String literals are not checked here —
//!   Japanese test data is legitimate (policy §2), and telling it apart from log, panic and
//!   assertion messages is left to D4-14 (#2872). Inside a comment, Japanese quoted in backticks
//!   (`` `決算資料.xlsx` ``) is test data and is allowed.
//! - **Every other tracked text file** (scripts, workflows, manifests, `Cargo.toml`, icons, …): the
//!   whole file. Markdown is left to `tests/english_docs_test.rs`, the catalogs stay translated
//!   (policy §2), and `tests/fixtures/` is test data.

mod common;

use std::collections::BTreeSet;
use std::fs;

use nextfiler::infrastructure::i18n::contains_japanese;

/// The files that may still contain Japanese, one section per D4 unit. Remove a unit's section when
/// the unit is translated. Never add a file — except one split out of a listed file, which goes
/// under the same unit.
const PENDING_LIST: &str = "tests/fixtures/english_comments_pending.txt";

/// Places that are Japanese on purpose, with the reason. A directory ends with `/`.
const JAPANESE_BY_DESIGN: &[(&str, &str)] = &[
    ("assets/i18n/", "the catalogs are translations (policy §2)"),
    ("tests/fixtures/", "test data (policy §2)"),
];

/// Lower bounds for what the listing must find; fewer means the listing broke and every check
/// below passes on nothing.
const MIN_RUST_FILES: usize = 900;
const MIN_OTHER_FILES: usize = 50;

struct Pending {
    /// `(unit heading, path)` in file order.
    entries: Vec<(String, String)>,
}

fn pending() -> Pending {
    let path = common::repo_root().join(PENDING_LIST);
    let text =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {PENDING_LIST}: {e}"));
    let mut unit: Option<String> = None;
    let mut entries = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(heading) = line.strip_prefix("## ") {
            unit = Some(heading.to_string());
        } else if line.is_empty() || line.starts_with('#') {
            continue;
        } else {
            let unit = unit
                .clone()
                .unwrap_or_else(|| panic!("{line} is listed before any `## D4-…` unit heading"));
            entries.push((unit, line.to_string()));
        }
    }
    Pending { entries }
}

impl Pending {
    fn paths(&self) -> BTreeSet<&str> {
        self.entries.iter().map(|(_, p)| p.as_str()).collect()
    }
}

fn is_by_design(rel: &str) -> bool {
    JAPANESE_BY_DESIGN.iter().any(|(place, _)| {
        if place.ends_with('/') {
            rel.starts_with(place)
        } else {
            rel == *place
        }
    })
}

/// Removes the backtick spans of a comment, where Japanese test data may be quoted.
fn without_code_spans(comment: &str) -> String {
    let mut out = String::new();
    for (i, part) in comment.split('`').enumerate() {
        if i % 2 == 0 {
            out.push_str(part);
        }
    }
    out
}

/// The line numbers of the comments in `src` that contain Japanese outside backticks.
fn japanese_comment_lines(src: &str) -> Vec<usize> {
    common::lex(src)
        .comments
        .iter()
        .filter(|c| contains_japanese(&without_code_spans(&c.text)))
        .map(|c| common::line_of(src, c.start))
        .collect()
}

/// What a file is checked for.
enum Kind {
    Rust,
    Other,
}

/// Every tracked text file this test is responsible for, with its kind and contents.
fn scanned_files() -> Vec<(String, Kind, String)> {
    let mut out = Vec::new();
    for path in common::tracked_files() {
        let rel = common::rel(&path);
        if rel.to_ascii_lowercase().ends_with(".md") || is_by_design(&rel) {
            continue;
        }
        // Binary files (images, the icon) are not text and carry no comments.
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let kind = if rel.ends_with(".rs") {
            Kind::Rust
        } else {
            Kind::Other
        };
        out.push((rel, kind, text));
    }
    let rust = out
        .iter()
        .filter(|(_, k, _)| matches!(k, Kind::Rust))
        .count();
    let other = out.len() - rust;
    assert!(
        rust >= MIN_RUST_FILES && other >= MIN_OTHER_FILES,
        "only {rust} Rust files and {other} other text files were found; the listing is broken"
    );
    out
}

/// Where Japanese was found in a file: line numbers (Rust comments) or the first line (other files).
fn japanese_in(kind: &Kind, text: &str) -> Vec<usize> {
    match kind {
        Kind::Rust => japanese_comment_lines(text),
        Kind::Other => text
            .lines()
            .enumerate()
            .filter(|(_, l)| contains_japanese(l))
            .map(|(i, _)| i + 1)
            .collect(),
    }
}

#[test]
fn files_outside_the_pending_list_are_english() {
    let pending = pending();
    let listed = pending.paths();
    let mut japanese = Vec::new();
    for (rel, kind, text) in scanned_files() {
        if listed.contains(rel.as_str()) {
            continue;
        }
        let lines = japanese_in(&kind, &text);
        if let Some(first) = lines.first() {
            japanese.push(format!("{rel}:{first} ({} lines)", lines.len()));
        }
    }
    assert!(
        japanese.is_empty(),
        "these files are not on {PENDING_LIST} but contain Japanese. New comments and scripts are \
         written in English (english_policy.md §3.4); a file split out of a listed file goes under \
         the same unit:\n{}",
        japanese.join("\n")
    );
}

#[test]
fn files_on_the_pending_list_still_contain_japanese() {
    let pending = pending();
    let listed = pending.paths();
    let mut english = Vec::new();
    let mut seen = BTreeSet::new();
    for (rel, kind, text) in scanned_files() {
        if !listed.contains(rel.as_str()) {
            continue;
        }
        seen.insert(rel.clone());
        if japanese_in(&kind, &text).is_empty() {
            english.push(rel);
        }
    }
    assert!(
        english.is_empty(),
        "these files are on {PENDING_LIST} but no longer contain Japanese; remove their lines:\n{}",
        english.join("\n")
    );
    let missing: Vec<&str> = listed
        .iter()
        .copied()
        .filter(|p| !seen.contains(*p))
        .collect();
    assert!(
        missing.is_empty(),
        "these entries of {PENDING_LIST} are not tracked text files (renamed or deleted?); fix or \
         remove them:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_pending_list_has_no_duplicates_and_names_d4_units() {
    let pending = pending();
    let mut seen = BTreeSet::new();
    let duplicates: Vec<&str> = pending
        .entries
        .iter()
        .map(|(_, p)| p.as_str())
        .filter(|p| !seen.insert(*p))
        .collect();
    assert!(
        duplicates.is_empty(),
        "listed more than once in {PENDING_LIST}:\n{}",
        duplicates.join("\n")
    );
    for (unit, _) in &pending.entries {
        assert!(
            unit.starts_with("D4-"),
            "unit heading `## {unit}` does not name a D4 unit"
        );
    }
}

#[test]
fn the_scanner_separates_comments_from_literals() {
    let src = r##"
fn f() {
    let url = "https://example.com/日本語";
    let raw = r#"// 日本語"#;
    let c = '/';
    // English only, with test data `決算資料.xlsx`
    /* English block */
}
"##;
    assert!(
        japanese_comment_lines(src).is_empty(),
        "Japanese in string literals, raw strings and backticks must not count as a comment"
    );

    for (src, line) in [
        ("fn f() {}\n// 日本語のコメント\n", 2),
        ("/// 日本語の doc コメント\nfn f() {}\n", 1),
        ("//! 日本語のモジュール doc\n", 1),
        ("fn f() {\n    /* 日本語 */\n}\n", 2),
        ("fn f() {\n    /* outer /* 入れ子 */ */\n}\n", 2),
        ("let s = \"//\"; // 末尾の日本語\n", 1),
        ("// `code` then 日本語 after it\n", 1),
    ] {
        assert_eq!(
            japanese_comment_lines(src),
            vec![line],
            "Japanese comment not found in {src:?}"
        );
    }
}
