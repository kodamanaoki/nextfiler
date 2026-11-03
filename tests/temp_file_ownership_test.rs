//! A temporary file that a test hands to the code under test is created only in a form that
//! **can be reclaimed together with its siblings** (#1708).
//!
//! # Why a machine enforces this
//!
//! `ConfigRepository` creates siblings by appending a suffix to the settings file path as a string
//! (`<path>.bak` / `<path>.bak.tmp` / `<path>.invalid`). What the tests handed it was the file made
//! by `tempfile::NamedTempFile::new()`, whose `Drop` removes **only that one file**. The siblings
//! stayed directly under `%TEMP%` owned by no one, and grew monotonically by 6 per `cargo test` run
//! (4,613 of them by the time it was noticed).
//!
//! **This defect does not turn a test red.** No number of green runs can detect it, so it goes on
//! for months until someone notices that the count grows with every run. So the check is not "no
//! leftovers appeared" but **"there is no way of writing code that leaves leftovers"**.
//!
//! # The shape of the restriction
//!
//! **Not a single `NamedTempFile::new()` without arguments is allowed.** This form, where the
//! location is chosen by the library, puts exactly one file directly under `%TEMP%`, and what
//! surrounds it belongs to no one. Use [`TempFile`] / [`TempConfig`] of
//! `nextfiler::tests::temp_files` instead — they own the temporary **directory** as a whole, so
//! even if the code under test writes siblings, `Drop` cleans up everything.
//!
//! The rule itself is "what the receiver writes is not visible to the sender", so code under test
//! that creates no siblings today (the migemo dictionary loader, for one) is also written in the
//! same form. This is why the check has **not a single exclusion**: allowing "this one creates no
//! siblings, so a plain `NamedTempFile` is fine" would silence the check when the code under test
//! starts creating siblings later.
//!
//! # What it does not cover
//!
//! - **`NamedTempFile::new_in(dir)`.** The caller chooses the location, so it does not appear
//!   directly under `%TEMP%`. The atomic writes of the production code (`settings_archive` /
//!   `tag_repository`) use this form, and the temporary file must be in the same directory as the
//!   file it replaces (on another volume `rename` turns into a copy and atomicity breaks).
//! - **Comments and string literals.** They are masked out by lexical analysis
//!   (`tests/common/mod.rs`). Without masking, **the forbidden form could not be explained in
//!   prose** — including in this check's own doc comments.

mod common;
use common::{lex, line_of, rel, rust_files};

/// The mark of the forbidden call (the argument-less constructor of `NamedTempFile`).
///
/// **The mark is assembled at run time instead of being written in the source.** Writing it would
/// make this check's own file show up as a violation and require an exclusion to protect itself
/// (same reason as `tests/com_initialization_test.rs`). It was confirmed once that the way of
/// assembling works, by letting the check detect itself in this form.
///
/// It includes the opening parenthesis, so it does not overlap with `new_in(`.
fn banned_call() -> String {
    format!("{}{}", "NamedTempFile::new", "(")
}

/// The consolidation target. That it is not a no-op is checked separately by
/// [`the_sanctioned_helper_is_alive`].
const OWNER: &str = "src/tests/temp_files.rs";

/// Lexically analyzes `src` and returns the line numbers where the forbidden form appears.
fn offending_lines(src: &str) -> Vec<usize> {
    let needle = banned_call();
    let masked = lex(src).masked;
    masked
        .match_indices(&needle)
        .map(|(at, _)| line_of(&masked, at))
        .collect()
}

/// There is no argument-less `NamedTempFile::new()` anywhere in the repository.
#[test]
fn temp_files_are_never_created_loose_in_the_system_temp_dir() {
    let mut offenders = Vec::new();
    for path in rust_files() {
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        for line in offending_lines(&src) {
            offenders.push(format!("  {}:{line}", rel(&path)));
        }
    }

    assert!(
        offenders.is_empty(),
        "a temporary file is placed alone directly under `%TEMP%` (#1708):\n{}\n\
         Use `TempFile::with_contents` / `TempConfig::new` of `nextfiler::tests::temp_files`.\n\
         Unless the temporary directory is owned as a whole, the siblings (`.bak` etc.) that the \
         code under test creates stay behind.",
        offenders.join("\n")
    );
}

/// The consolidation target is alive.
///
/// The check above says only "the forbidden form is absent", so it stays green even if
/// `temp_files.rs` is deleted. So that it does not **stay green while protecting nothing**, this
/// separately confirms that the replacement form exists.
///
/// The decision is made on the **body with comments masked out**. Searching the plain body would
/// pass green even with the contents emptied, because the doc comment explaining this section
/// contains its own names.
#[test]
fn the_sanctioned_helper_is_alive() {
    let owner = rust_files()
        .into_iter()
        .find(|path| rel(path) == OWNER)
        .unwrap_or_else(|| panic!("{OWNER} is missing; update OWNER if the target moved"));
    let src = std::fs::read_to_string(&owner).expect("cannot read the consolidation target");
    let code = lex(&src).masked;
    for name in ["struct TempFile", "struct TempConfig", "tempdir("] {
        assert!(
            code.contains(name),
            "`{name}` is not found in the implementation of {OWNER}; the consolidation target is a no-op"
        );
    }
}

/// A pinning test for the scanner.
///
/// The scan itself only asserts "zero violations", so it stays green even if the way the mark is
/// built is broken (in #1662 a word-boundary mutation actually passed the scan green). Both
/// **detecting the forbidden form** and **not detecting the allowed forms** are pinned with
/// assembled inputs.
#[test]
fn the_scanner_separates_the_banned_form_from_the_allowed_ones() {
    let banned = banned_call();
    let allowed_in = format!("{}{}", "NamedTempFile::new", "_in(");

    let cases: [(&str, String, usize); 5] = [
        ("no-arg new()", format!("let f = tempfile::{banned});"), 1),
        (
            "creation with a directory",
            format!("let f = tempfile::{allowed_in}dir)?;"),
            0,
        ),
        ("mention in a line comment", format!("// {banned})"), 0),
        (
            "mention in a doc comment",
            format!("/// [`tempfile::{banned})`] is not used"),
            0,
        ),
        (
            "mention in a string literal",
            format!("let msg = \"tempfile::{banned})\";"),
            0,
        ),
    ];

    for (name, src, expected) in cases {
        assert_eq!(
            offending_lines(&src).len(),
            expected,
            "{name}: the scan result differs from the expectation (input: {src})"
        );
    }

    // If a file has several, all of them are listed with line numbers (no cut-off at the first).
    let two = format!("let a = tempfile::{banned});\nlet b = tempfile::{banned});\n");
    assert_eq!(offending_lines(&two), vec![1, 2]);
}
