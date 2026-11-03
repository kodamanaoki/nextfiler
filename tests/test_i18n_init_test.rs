//! The i18n initialization of tests is gathered in one place, `crate::tests::i18n::init_i18n`
//! (#2404).
//!
//! # Why it is checked by machine
//!
//! An uninitialized `fl!` returns the message key as it is, so a test that looks at the content of
//! a message has to initialize the i18n loader first. If each test does that by calling
//! `i18n::init(...)` directly, the language argument (switching the locale with `Some("ja")` and
//! the like spills over to other tests running in parallel, because `LOADER` is one per process)
//! and the postconditions of the initialization vary. Since it is gathered in one place
//! (`init_i18n`), this test checks that no copies appear.
//!
//! # Shape of the restriction
//!
//! In the Rust files of `src/` and `tests/`, the shape of the direct call may appear in the source
//! with comments and string literals masked out only in the allowlist (the product's startup
//! `src/main.rs` and the consolidation target `src/tests/i18n.rs`). A local `Once` guard that a
//! test module used to have must call it directly inside no matter what name it is written under,
//! so this one test catches it.
//!
//! Integration tests are separate binaries with a separate loader, but `nextfiler::tests` is public
//! without a cfg, so they can call the same `nextfiler::tests::i18n::init_i18n()`.
//! `tests/window_state_test.rs` had duplicated a `Once` and an initialization with a language
//! argument in 2 places, so it was moved there (#2656). At that time the fixed `ja` was dropped in
//! favor of the OS locale (no test compares the Japanese strings themselves, and every expected
//! value is built with `fl!`).
//!
//! # What is out of scope
//!
//! - `change_language`. It is the product's runtime language switch, not a test initialization.
//! - Comments and string literals (masked by lexing; `tests/common/mod.rs`).

mod common;
use common::{lex, line_of, rel, rust_files};

/// The mark of a direct call. Built at run time so that it is not written contiguously in the
/// source.
fn banned_call() -> String {
    format!("{}{}", "i18n::in", "it(")
}

/// The allowlist. That it has not rotted is checked by [`the_allow_list_is_alive`].
const ALLOWED: [&str; 2] = ["src/main.rs", "src/tests/i18n.rs"];

/// The line numbers where `needle` appears in the source (excluding comments and strings).
///
/// Lines are counted in the **original source**. `lex` blanks multi-line comments and strings out
/// including their newlines, so counting after masking would shift the line numbers behind them
/// (byte positions are kept).
fn violations(src: &str, needle: &str) -> Vec<usize> {
    let masked = lex(src).masked;
    masked
        .match_indices(needle)
        .map(|(at, _)| line_of(src, at))
        .collect()
}

fn scanned_files() -> Vec<(String, String)> {
    rust_files()
        .into_iter()
        .map(|p| (rel(&p), p))
        .filter(|(r, _)| r.starts_with("src/") || r.starts_with("tests/"))
        .map(|(r, p)| {
            let text = std::fs::read_to_string(&p)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()));
            (r, text)
        })
        .collect()
}

#[test]
fn no_test_calls_i18n_init_directly() {
    let needle = banned_call();
    let mut offenders = Vec::new();
    for (path, text) in scanned_files() {
        if ALLOWED.contains(&path.as_str()) {
            continue;
        }
        for line in violations(&text, &needle) {
            offenders.push(format!("  {path}:{line}"));
        }
    }
    assert!(
        offenders.is_empty(),
        "i18n initialization is called directly (#2404):\n{}\n\
         In tests use `crate::tests::i18n::init_i18n()` (integration tests use `nextfiler::tests::i18n::init_i18n()`).",
        offenders.join("\n")
    );
}

#[test]
fn the_allow_list_is_alive() {
    let needle = banned_call();
    let files = scanned_files();
    for allowed in ALLOWED {
        let (_, text) = files
            .iter()
            .find(|(r, _)| r == allowed)
            .unwrap_or_else(|| panic!("{allowed} is missing; if it moved, update ALLOWED"));
        assert!(
            !violations(text, &needle).is_empty(),
            "{allowed} has no direct call; remove it from the allowlist"
        );
    }
}

#[test]
fn extractor_detects_a_direct_call() {
    let needle = banned_call();
    let src = format!("fn f() {{\n    let _ = crate::infrastructure::{needle}None);\n}}\n");
    assert_eq!(violations(&src, &needle), vec![2]);
}

#[test]
fn extractor_reports_the_source_line_after_multiline_comments_and_strings() {
    let needle = banned_call();
    let src = format!(
        "/* a\nb */\nconst S: &str = \"x\ny\";\nconst R: &str = r#\"p\nq\"#;\nfn f() {{ crate::infrastructure::{needle}None); }}\n"
    );
    assert_eq!(violations(&src, &needle), vec![7]);
}

#[test]
fn extractor_ignores_comments_and_string_literals() {
    let needle = banned_call();
    let src = format!(
        "// {needle}None)\n/// {needle}None)\n/* {needle}None) */\nfn f() {{ let s = \"{needle}None)\"; }}\n"
    );
    assert!(violations(&src, &needle).is_empty());
}

#[test]
fn extractor_does_not_match_the_sanctioned_helper() {
    let needle = banned_call();
    let src = "fn f() { crate::tests::i18n::init_i18n(); }";
    assert!(violations(src, &needle).is_empty());
}
