//! Do not let a test read its own source directly with `include_str!` (#2039).
//!
//! # Why a machine enforces this
//!
//! `include_str!` passes the bytes as they are. A check on how code is written (for example
//! `the_filter_does_not_enumerate_op_types` in `job_list.rs`) reads its own source and looks for
//! an LF-based pattern such as `"\n}\n"`, so in a working tree expanded to CRLF by
//! `core.autocrlf` it matches nothing, and what fails is not the check target but the later
//! `expect`. CI is always LF, so it stays green and only the developer machine turns red.
//! `crate::source_of!` is the common entry that levels this out (`src/tests/source.rs`), and every
//! time an `include_str!("....rs")` that does not go through it is added, the same breakage comes
//! back. Even if one place is fixed, it comes back with the same probability from the next line
//! written the same way, so the way of writing is what gets restricted.
//!
//! # The shape of the restriction
//!
//! It is a violation if the argument of `include_str!(` is a string literal ending in `.rs`.
//! `crate::source_of!("foo.rs")` is not caught because its spelling is not `include_str!(`, and
//! the definition side of `source_of!` (`include_str!($file)`) is not caught because its argument
//! is not a literal.
//!
//! # What it does not cover
//!
//! - **`include_str!` that reads `.ftl` / `.md` / `config.toml.example` and the like.** Each is
//!   read through the fluent, `.lines()` or toml parser, and all of them absorb CRLF (the line
//!   break sequence does not appear directly in the pattern being checked). What is restricted
//!   here is only the form "read its own source with an LF-based string search".
//! - **Scans that read sources from `tests/` with `fs::read_to_string`.** Those are covered by
//!   the `eol=lf` declaration of `.gitattributes` (which makes the working tree itself LF).

mod common;
use common::{Lexed, Literal};
use common::{lex, line_of, rel, rust_files};

/// Returns the position (the index of `)`) where the match of `open` closes, in `haystack` from
/// `from` on.
///
/// The same implementation as the function of the same name in `tests/test_wait_budget_test.rs`
/// (if scanners duplicate each other, fixing only one silently loosens the other).
fn matching_paren(haystack: &str, open: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let mut depth = 0usize;
    for (i, b) in bytes.iter().enumerate().skip(open) {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Searches the `masked` of `lexed` (the form with comments and literals collapsed) for
/// `include_str!(…)`, and if the argument is a string literal ending in `.rs`, returns its start
/// byte position as a violation.
fn direct_rs_reads(lexed: &Lexed) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(hit) = lexed.masked[from..].find("include_str!(") {
        let open = from + hit + "include_str!".len();
        let Some(close) = matching_paren(&lexed.masked, open) else {
            break;
        };
        // The argument's literal is the one in `literals` whose `start` falls in the range
        // `(open, close)`.
        if let Some(Literal { value, .. }) = lexed
            .literals
            .iter()
            .find(|lit| lit.start > open && lit.start < close)
            && value.ends_with(".rs")
        {
            out.push(open);
        }
        from = close;
    }
    out
}

/// Nowhere in the repository is the own source read directly with `include_str!`.
#[test]
fn self_reading_tests_go_through_source_of() {
    let mut violations = Vec::new();
    for path in rust_files() {
        let src = std::fs::read_to_string(&path).expect("cannot read the Rust source");
        let lexed = lex(&src);
        for at in direct_rs_reads(&lexed) {
            violations.push(format!("{}:{}", rel(&path), line_of(&src, at)));
        }
    }
    assert!(
        violations.is_empty(),
        "the own source is read directly with `include_str!`. Use `crate::source_of!` \
         (in a CRLF working tree the `expect` fails instead of the check target, #2039):\n  {}",
        violations.join("\n  ")
    );

    // Do not turn green if the merge point itself is gone. The definition of `source_of!` has the
    // form `include_str!($file)` (`$file` is an identifier, not a literal, so the scan above does
    // not catch it).
    let funnel = std::fs::read_to_string(common::repo_root().join("src/tests/source.rs"))
        .expect("cannot read src/tests/source.rs");
    assert!(
        funnel.contains("include_str!($file)"),
        "`include_str!($file)` is gone from the definition of `source_of!` (the merge point is broken)"
    );
}

/// A pinning test for the scan itself. It pins both the forms that pass and the forms that fail —
/// with only the failing side, making the decision "always false" would still be green.
#[test]
fn the_scan_distinguishes_direct_reads_from_the_funnel() {
    let direct = r#"let s = include_str!("foo.rs");"#;
    assert_eq!(direct_rs_reads(&lex(direct)).len(), 1);

    let non_rust_asset = r#"let s = include_str!("../../assets/i18n/en/nextfiler.ftl");"#;
    assert!(direct_rs_reads(&lex(non_rust_asset)).is_empty());

    let via_funnel = r#"let s = crate::source_of!("foo.rs");"#;
    assert!(direct_rs_reads(&lex(via_funnel)).is_empty());

    let commented = r#"// let s = include_str!("foo.rs");"#;
    assert!(direct_rs_reads(&lex(commented)).is_empty());
}

/// `.gitattributes` pins the line endings of the working tree to LF.
///
/// Without it, the working tree is expanded to CRLF on a machine with `core.autocrlf=true`.
/// `source_of!` protects only the few tests that read themselves with `include_str!`, and the
/// scans that read sources from `tests/` with `fs::read_to_string` rely on this declaration alone.
#[test]
fn the_repository_pins_lf_in_the_working_tree() {
    let path = common::repo_root().join(".gitattributes");
    let contents = std::fs::read_to_string(&path).expect("cannot read .gitattributes");
    let pins_lf = contents.lines().any(|line| {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            return false;
        }
        let mut tokens = line.split_whitespace();
        tokens.next() == Some("*") && line.contains("eol=lf")
    });
    assert!(
        pins_lf,
        "`.gitattributes` does not pin the line endings of the working tree to LF (#2039)"
    );
}
