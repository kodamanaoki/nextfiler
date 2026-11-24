//! Lexical analysis and file enumeration shared by the checks that scan Rust sources.
//!
//! # Why it is shared
//!
//! Two checks guard the route by which "Japanese written by a developer reaches the user without
//! passing through the catalog".
//!
//! - [`tests/error_message_i18n_test.rs`] — the payload of `AppError` / `ErrorDetail` (#1652)
//! - [`tests/browser_page_i18n_test.rs`] — the HTTP responses / HTML returned to the browser
//!   (#1658)
//!
//! Both start from "tell comments and string literals apart, then read the contents of the
//! literals". If this were duplicated, fixing only one copy would silently loosen the other (split
//! a gatekeeper into 2 places and removing one still leaves the checks green — the same shape as
//! #1625). The tests that pin the scanner itself sit in the files that use it.
//!
//! The comment-language check (`tests/english_comments_test.rs`, #2596) also uses the same scanner
//! to extract only the comments — so that a `"//"` inside a string literal is not mistaken for the
//! start of a comment.
//!
//! [`tests/error_message_i18n_test.rs`]: ../error_message_i18n_test.rs
//! [`tests/browser_page_i18n_test.rs`]: ../browser_page_i18n_test.rs

// Some items are used by only one of the integration tests. Each test binary is compiled
// separately, so the side that does not use them gets `dead_code`.
#![allow(dead_code)]

/// A scanner that collects the functions of `src/presentation` and traces calls backward to build
/// a closure (#1725 / #1896).
pub mod fn_scan;

/// The search for values that must not be published (#3266).
pub mod personal_values;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Directories excluded from the scan: only build artifacts and nested work areas that are not
/// part of the repository.
const SKIPPED_DIRS: &[&str] = &["target", ".git", ".claude", "node_modules"];

/// Scan targets. Rust sources exist only in the implementation (`src/`) and the integration tests
/// (`tests/`).
const SCANNED_ROOTS: &[&str] = &["src", "tests"];

pub fn rust_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in SCANNED_ROOTS {
        collect(&repo_root().join(root), &mut out, &|path| {
            path.extension().is_some_and(|e| e == "rs")
        });
    }
    out.sort();
    assert!(
        !out.is_empty(),
        "no Rust source was found. The scan origin or the skip rule is broken"
    );
    out
}

/// Collects every file in the repository without filtering by kind.
///
/// The spelling of the product name (`tests/product_name_test.rs`, #1662) is written in Rust,
/// Markdown, the settings sample and PowerShell alike, so there is **no extension allowlist**.
/// Whether a file is text is decided by its contents — filtering by extension would let a new kind
/// of file silently fall outside the scan.
pub fn all_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect(&repo_root(), &mut out, &|_| true);
    out.sort();
    assert!(
        !out.is_empty(),
        "no file was found. The scan origin or the skip rule is broken"
    );
    out
}

/// Collects only the files that **go into the repository** (honoring `.gitignore`).
///
/// The difference from [`all_files`] is that it does not look at files that are not there. For the
/// checks that measure the invariants of publishing (`tests/publishing_test.rs`, #1511) this is
/// the correct population — local real data such as each user's `config.toml` or `.agent/`
/// **legitimately holds personal values**, so walking the disk naively would turn the check red on
/// a "correct state".
///
/// `--cached --others --exclude-standard` returns "tracked + untracked but not ignored". Narrowing
/// to tracked files only would let a new file before `git add` fall outside the scan — what we
/// want to see before publishing is **everything that could be committed**, so that is not
/// dropped.
pub fn tracked_files() -> Vec<PathBuf> {
    let root = repo_root();
    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .expect("cannot run git ls-files");
    // Neither message quotes what git printed: it can hold the path of the checkout or file names,
    // and the publishing check must not print a personal value (#3266).
    assert!(
        out.status.success(),
        "git ls-files failed ({}); run it by hand to see why",
        out.status
    );
    // `-z` separates with NUL and also disables path quoting (`core.quotepath`).
    let listing = String::from_utf8(out.stdout)
        .unwrap_or_else(|_| panic!("the output of git ls-files is not UTF-8"));
    let mut files: Vec<PathBuf> = listing
        .split('\0')
        .filter(|line| !line.is_empty())
        .map(|line| root.join(line))
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "no file that goes into the repository was found. The way git ls-files is called is broken"
    );
    files
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>, keep: &dyn Fn(&Path) -> bool) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("cannot read the directory entry").path();
        if path.is_dir() {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if SKIPPED_DIRS.contains(&name) {
                continue;
            }
            collect(&path, out, keep);
        } else if keep(&path) {
            out.push(path);
        }
    }
}

pub fn rel(path: &Path) -> String {
    path.strip_prefix(repo_root())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Whether a source file only exists for tests.
pub fn is_test_path(rel: &str) -> bool {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    rel.starts_with("tests/")
        || rel.starts_with("src/tests/")
        || rel.contains("/tests/")
        || rel.contains("_test/")
        || base == "tests.rs"
        || base == "mock.rs"
        || base.ends_with("_tests.rs")
        || base.ends_with("_test.rs")
}

pub fn line_of(src: &str, byte: usize) -> usize {
    src[..byte.min(src.len())].matches('\n').count() + 1
}

/// Places where files that cannot be read as text may be put (a directory ends with `/`, a single
/// file is a repository-relative path). Shared by the checks that scan every file
/// (`tests/product_name_test.rs` / `tests/publishing_test.rs` / `tests/control_char_test.rs`).
///
/// - `tests/fixtures/` — data for verifying archive extraction (`.zip` / `.7z` / `.iso`, etc.).
/// - `assets/icons/nextfiler.ico` — the app icon (#2193). A product that `gen_app_icon` makes from
///   the SVG; the original that can carry a spelling or an identifier is `nextfiler.svg` (that
///   one is included in the scan).
///
/// If something appears anywhere else, a person has to decide whether it really need not be
/// scanned.
pub const BINARY_PLACES: &[&str] = &["tests/fixtures/", "assets/icons/nextfiler.ico"];

/// Whether `rel` (in the form of [`rel`]) matches any of [`BINARY_PLACES`].
pub fn is_allowed_binary(rel: &str) -> bool {
    BINARY_PLACES.iter().any(|place| {
        if place.ends_with('/') {
            rel.starts_with(place)
        } else {
            rel == *place
        }
    })
}

// ---------------------------------------------------------------------------
// Lexical analysis
// ---------------------------------------------------------------------------

/// One string literal. `start` is the byte position of the start of the **contents** (just after
/// the quote).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Literal {
    pub start: usize,
    pub value: String,
}

/// The result of flattening a source into a form in which bracket pairing can be counted.
#[derive(Debug)]
pub struct Lexed {
    /// The **same byte length** as the original source. String literals, character literals and
    /// comments are blanked out with spaces. The blanked range is taken on character boundaries,
    /// so the text stays valid UTF-8.
    pub masked: String,
    /// The contents of the string literals that were blanked out.
    pub literals: Vec<Literal>,
    /// The comments that were blanked out (the whole text including `//` / `/* */`).
    pub comments: Vec<Comment>,
}

/// One comment. `start` is the byte position of the leading `/`. `text` is the whole text
/// including the delimiters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub start: usize,
    pub text: String,
}

/// If this is the start of `r"..."` / `r#"..."#` / `br#"..."#`, returns `(the number of leading
/// `#`, the index where the contents start)`. The index is a position in `chars`.
fn raw_string_start(chars: &[(usize, char)], i: usize) -> Option<(usize, usize)> {
    // If the previous character is part of an identifier, `r` is not a prefix (e.g. the `r` of
    // `for`).
    if i > 0 {
        let prev = chars[i - 1].1;
        if prev.is_alphanumeric() || prev == '_' {
            return None;
        }
    }
    let mut j = i;
    if chars.get(j).map(|(_, c)| *c) == Some('b') {
        j += 1;
    }
    if chars.get(j).map(|(_, c)| *c) != Some('r') {
        return None;
    }
    j += 1;
    let hash_start = j;
    while chars.get(j).map(|(_, c)| *c) == Some('#') {
        j += 1;
    }
    if chars.get(j).map(|(_, c)| *c) != Some('"') {
        return None;
    }
    Some((j - hash_start, j + 1))
}

/// Blanks out string literals, character literals and comments with spaces.
///
/// There are two reasons for blanking them. One is not to count `"("` or `'('` when counting
/// bracket pairs; the other is not to mistake what is written in a comment for real code (HTML or
/// `AppError::` written as an example in a doc comment would be reported as a violation).
pub fn lex(src: &str) -> Lexed {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let n = chars.len();
    let mut bytes = src.as_bytes().to_vec();
    let mut literals = Vec::new();
    let mut comments = Vec::new();

    // Converts [from, to) on chars into a byte range of the original source and fills it with
    // spaces.
    let byte_at =
        |idx: usize| -> usize { chars.get(idx).map(|(b, _)| *b).unwrap_or_else(|| src.len()) };

    let mut i = 0usize;
    while i < n {
        let c = chars[i].1;

        // Line comment
        if c == '/' && chars.get(i + 1).map(|(_, c)| *c) == Some('/') {
            let start = i;
            while i < n && chars[i].1 != '\n' {
                i += 1;
            }
            comments.push(Comment {
                start: byte_at(start),
                text: src[byte_at(start)..byte_at(i)].to_string(),
            });
            bytes[byte_at(start)..byte_at(i)].fill(b' ');
            continue;
        }

        // Block comment (Rust allows nesting)
        if c == '/' && chars.get(i + 1).map(|(_, c)| *c) == Some('*') {
            let start = i;
            let mut depth = 0usize;
            while i < n {
                if chars[i].1 == '/' && chars.get(i + 1).map(|(_, c)| *c) == Some('*') {
                    depth += 1;
                    i += 2;
                    continue;
                }
                if chars[i].1 == '*' && chars.get(i + 1).map(|(_, c)| *c) == Some('/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                    continue;
                }
                i += 1;
            }
            comments.push(Comment {
                start: byte_at(start),
                text: src[byte_at(start)..byte_at(i)].to_string(),
            });
            bytes[byte_at(start)..byte_at(i)].fill(b' ');
            continue;
        }

        // Raw string
        if let Some((hashes, body)) = raw_string_start(&chars, i) {
            let mut j = body;
            let end = loop {
                if j >= n {
                    break n;
                }
                if chars[j].1 == '"'
                    && (1..=hashes).all(|k| chars.get(j + k).map(|(_, c)| *c) == Some('#'))
                {
                    break j;
                }
                j += 1;
            };
            literals.push(Literal {
                start: byte_at(body),
                value: chars[body..end].iter().map(|(_, c)| *c).collect(),
            });
            let after = (end + 1 + hashes).min(n);
            bytes[byte_at(i)..byte_at(after)].fill(b' ');
            i = after;
            continue;
        }

        // An ordinary string literal (the `b` of `b"..."` stays in the preceding code fragment but
        // is harmless)
        if c == '"' {
            let body = i + 1;
            let mut j = body;
            let mut value = String::new();
            while j < n {
                let ch = chars[j].1;
                if ch == '\\' {
                    value.push(ch);
                    if let Some((_, next)) = chars.get(j + 1) {
                        value.push(*next);
                    }
                    j += 2;
                    continue;
                }
                if ch == '"' {
                    break;
                }
                value.push(ch);
                j += 1;
            }
            literals.push(Literal {
                start: byte_at(body),
                value,
            });
            let after = (j + 1).min(n);
            bytes[byte_at(i)..byte_at(after)].fill(b' ');
            i = after;
            continue;
        }

        // Character literal. Tell it apart from a lifetime (`'a`) by its shape — otherwise it
        // would swallow everything from `'a str|` to the next `'` and lose sight of the `"` in
        // between.
        if c == '\'' {
            if chars.get(i + 1).map(|(_, c)| *c) == Some('\\') {
                let mut j = i + 2;
                while j < n && chars[j].1 != '\'' {
                    j += 1;
                }
                let after = (j + 1).min(n);
                bytes[byte_at(i)..byte_at(after)].fill(b' ');
                i = after;
                continue;
            }
            if chars.get(i + 2).map(|(_, c)| *c) == Some('\'') {
                let after = i + 3;
                bytes[byte_at(i)..byte_at(after)].fill(b' ');
                i = after;
                continue;
            }
            // A lifetime. Advance by one character only.
            i += 1;
            continue;
        }

        i += 1;
    }

    Lexed {
        masked: String::from_utf8(bytes)
            .expect("the blanked range is on character boundaries, so it stays UTF-8"),
        literals,
        comments,
    }
}
