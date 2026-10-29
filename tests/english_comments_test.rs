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
//!   assertion messages is left to D4-14 (#2872). Inside a comment, Japanese quoted in a code span
//!   (`` `決算資料.xlsx` ``, also when it wraps across lines) or a code fence is test data and is
//!   allowed.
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

/// One comment as a reader sees it: a block comment, or a run of line comments on consecutive lines.
struct CommentBlock {
    first_line: usize,
    /// The comments' text, one source line per line.
    text: String,
}

/// Joins line comments on consecutive lines into one block. `lex` returns each `//` line on its
/// own, but a code span or a code fence in rustdoc often wraps across lines; counting backticks
/// line by line would hide the prose after a wrapped span and expose the data inside it.
fn comment_blocks(src: &str) -> Vec<CommentBlock> {
    let mut blocks: Vec<CommentBlock> = Vec::new();
    // End of the previous comment when it was a line comment.
    let mut prev_line_end: Option<usize> = None;
    for c in common::lex(src).comments {
        let is_line = c.text.starts_with("//");
        let continues = is_line
            && prev_line_end.is_some_and(|end| {
                let gap = &src[end..c.start];
                gap.matches('\n').count() == 1 && gap.trim().is_empty()
            });
        prev_line_end = is_line.then(|| c.start + c.text.len());
        match blocks.last_mut() {
            Some(block) if continues => {
                block.text.push('\n');
                block.text.push_str(&c.text);
            }
            _ => blocks.push(CommentBlock {
                first_line: common::line_of(src, c.start),
                text: c.text,
            }),
        }
    }
    blocks
}

/// The block with its code fences (```` ``` ````) and code spans (`` `…` ``) blanked, line for
/// line — where Japanese test data may be quoted. As in CommonMark, a run of N backticks opens a
/// span that only the next run of exactly N closes (so ``` `` a`b `` ``` is one span), and a run
/// without such a partner opens nothing, so a stray backtick cannot hide the rest of the block.
fn without_code(block: &str) -> String {
    // Lines inside a fence are dropped; the fence lines themselves too.
    let mut in_fence = false;
    let kept: Vec<&str> = block
        .split('\n')
        .map(|line| {
            let body = line
                .trim_start()
                .trim_start_matches(['/', '!', '*'])
                .trim_start();
            if body.starts_with("```") {
                in_fence = !in_fence;
                ""
            } else if in_fence {
                ""
            } else {
                line
            }
        })
        .collect();
    let chars: Vec<char> = kept.join("\n").chars().collect();
    let run_at = |i: usize| chars[i..].iter().take_while(|c| **c == '`').count();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '`' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let open = run_at(i);
        // The next run of the same length closes the span; shorter or longer runs are its content.
        let mut j = i + open;
        let close = loop {
            if j >= chars.len() {
                break None;
            }
            if chars[j] == '`' {
                let run = run_at(j);
                if run == open {
                    break Some(j + run);
                }
                j += run;
            } else {
                j += 1;
            }
        };
        match close {
            Some(end) => {
                // Blank the span but keep its line breaks, so that line numbers stay true.
                out.extend(chars[i..end].iter().filter(|c| **c == '\n'));
                i = end;
            }
            None => {
                out.extend(&chars[i..i + open]);
                i += open;
            }
        }
    }
    out
}

/// The source lines of the comments in `src` that contain Japanese outside code spans and fences.
fn japanese_comment_lines(src: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    for block in comment_blocks(src) {
        for (offset, line) in without_code(&block.text).split('\n').enumerate() {
            if contains_japanese(line) {
                lines.push(block.first_line + offset);
            }
        }
    }
    lines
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

/// The lines of a file that contain Japanese: comment lines in a Rust source, any line elsewhere.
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
    /// A span wrapped across lines: `C:/資料/
    /// 決算.xlsx` stays data.
    /// ```
    /// let p = "資料/決算.xlsx";
    /// ```
    /// Test input: ``決算資料.xlsx``, and ``a`資料`b`` with single backticks inside.
}
"##;
    assert!(
        japanese_comment_lines(src).is_empty(),
        "Japanese in string literals, raw strings, code spans (wrapped or not) and code fences \
         must not count as a comment"
    );

    for (src, line) in [
        ("fn f() {}\n// 日本語のコメント\n", 2),
        ("/// 日本語の doc コメント\nfn f() {}\n", 1),
        ("//! 日本語のモジュール doc\n", 1),
        ("fn f() {\n    /* 日本語 */\n}\n", 2),
        ("fn f() {\n    /* outer /* 入れ子 */ */\n}\n", 2),
        ("let s = \"//\"; // 末尾の日本語\n", 1),
        ("// `code` then 日本語 after it\n", 1),
        // The prose after a span that wraps across lines is prose again.
        ("/// see `foo\n/// bar` これは日本語\n", 2),
        // A stray backtick opens nothing.
        ("// it`s 日本語\n", 1),
        // Lines of a block comment are counted one by one.
        ("/* English\n   日本語 */\n", 2),
        // A run closes only on a run of the same length.
        ("// ``open` 日本語\n", 1),
        // A blank line ends a run of line comments, and with it any open span.
        ("// `open\n\n// 日本語`\n", 3),
    ] {
        assert_eq!(
            japanese_comment_lines(src),
            vec![line],
            "Japanese comment not found in {src:?}"
        );
    }
}
