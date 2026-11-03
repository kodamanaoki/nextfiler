//! Forbids writing an i18n message key directly into the **expected value** of a test (#1663).
//!
//! # Why it is checked by machine
//!
//! `fl!` / `tr` **return the message ID as it is** when the loader is uninitialized. Unit tests
//! are usually uninitialized, so writing `assert_eq!(label, "tree-section-wsl")` turns green.
//!
//! But `i18n::LOADER` is **one per process**, and in the same test binary many tests initialize it
//! with `crate::tests::i18n::init_i18n`. `cargo test` runs in parallel by default, so only when
//! the initializing side goes first does `fl!` return translated text, and a test that wrote the
//! key as its expected value fails. With `--test-threads=1` the initializing side lines up behind,
//! so it is **always green** — that is, **a green CI is not safe**. It was actually hit during the
//! work of #1658 (once overall, `4989 passed; 1 failed`), and did not reproduce in 35+ runs right
//! afterward or in 15 runs under CPU saturation.
//!
//! The ones that depended on it at filing were 2 (`presentation::breadcrumb` and
//! `application::navigator::scheme_registry`), and both were fixed. Even having written that,
//! **it comes back at the same rate from the next line written the same way**, so the way of
//! writing is what gets restricted.
//!
//! # Shape of the restriction
//!
//! **A string literal that is "an i18n message key itself" must not appear in the arguments of an
//! assertion.**
//!
//! There are 2 shapes that pass, and both are chosen on the single point of "not depending on the
//! state of the loader".
//!
//! - **Build the expected value through the same resolution route** (`crate::fl!("…")` /
//!   `i18n::tr("…")`). When uninitialized both sides are keys, and when initialized both sides are
//!   translated text, so it holds either way. **But if another test initializes between the
//!   moments at which the two sides are resolved, only one side becomes translated text**, so a
//!   test that uses this shape initializes at the start of its body
//!   (`tests/i18n_test_init_order_test.rs`).
//! - **It can be read as looking at the key itself** (`ErrorDetail::key("…")` / `label_key()` /
//!   `message_key()` / `text_key()`). These do not consult the loader and are APIs that carry or
//!   return a key, so it is right for the expected value to be a key string.
//!
//! # What is not targeted
//!
//! - **Outside assertions.** The `for key in ["…"]` of a catalog check (`settings_transfer.rs` /
//!   `cheat_sheet.rs`) and struct literals that hold a key (`ViewPlaceholder::Error { key: "…" }`)
//!   only read the ftl directly or carry a value, and do not compare the result of resolving
//!   `fl!`.
//! - **Strings that are not keys.** A prefix such as `"settings-migemo-status-"` has no message of
//!   the same name in the ftl, so it is out of scope. The same goes for translated text itself
//!   (`"Not signed in"`).
//! - **Comments.** An assertion written as an example in a doc comment is masked by lexing
//!   (`tests/common/mod.rs`).
//!
//! # Where this check alone is not enough
//!
//! The judgment is confined to "one assertion", so taking it out as
//! `let expected = "tree-section-wsl";` and then comparing slips through. Also, if there is even
//! one call of a key API in the same assertion the whole is let through, so a mix such as
//! `assert_eq!(x.message_key(), "a", resolved, "b")` passes too. Both are shapes that require an
//! intent to "write the key as the expected value", so what is pinned is the route that can be
//! taken by accident.

use std::collections::BTreeSet;
use std::fs;

mod common;
use common::{Lexed, lex, line_of, rel, repo_root, rust_files};

// ---------------------------------------------------------------------------
// Message IDs of the catalog
// ---------------------------------------------------------------------------

/// The reference locale. That the key sets are identical across all locales is guaranteed by
/// `all_locales_have_identical_message_keys` (`src/infrastructure/i18n.rs`), so reading only one
/// is enough.
const REFERENCE_CATALOG: &str = "assets/i18n/en/nextfiler.ftl";

/// Collects the message IDs of the ftl.
///
/// Attributes (`  .attr = …`) and continuation lines drop out because what precedes the `=` is
/// indented. Terms (`-id = …`) cannot be drawn from `fl!`, so they are not picked up.
fn message_keys() -> BTreeSet<String> {
    let path = repo_root().join(REFERENCE_CATALOG);
    let src =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let mut out = BTreeSet::new();
    for line in src.lines() {
        let Some((head, _)) = line.split_once('=') else {
            continue;
        };
        // A line with whitespace at its start is an attribute or a continuation line.
        if head.trim_end() != head.trim() {
            continue;
        }
        let id = head.trim_end();
        if !id.starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            continue;
        }
        out.insert(id.to_string());
    }
    out
}

// ---------------------------------------------------------------------------
// Scan
// ---------------------------------------------------------------------------

/// The calls in which a key string may be written as the expected value. It names **only those
/// that receive / return an i18n key**.
///
/// It does **not decide by the shape of the name** `*_key` / `key_*`. The repository has many
/// names of the same shape unrelated to i18n (by measurement `credential_key` 85, `contains_key`
/// 51, `natural_key` 15, `name_key` 32, `dir_key` 24, `key_of` 8 and others), and if the shape
/// were allowed, a single unrelated call mixed in would make [`asserts_about_a_key`] true and let a
/// bare key in the same assertion slip through (the review finding of PR #1679). **An exclusion
/// falls to the side of missed detection**, so when adding one, first confirm that it "does not
/// depend on the state of the loader".
///
/// The notation is "the last 1 segment" or "the last 2 segments". A short name such as `tr` is
/// written with its qualifier (calling it bare via `use` does not pass, but then it can be written
/// qualified).
const KEY_APIS: &[&str] = &[
    // The same resolution route (both sides keys when uninitialized, both sides translated text
    // when initialized).
    "fl!",
    "i18n::tr",
    "i18n::tr_args",
    // A predicate that draws the expected value twice, before and after the production
    // (`src/infrastructure/i18n.rs`).
    "i18n::resolved_like",
    // Carry / return the key itself (does not consult the loader).
    "ErrorDetail::key",
    "ErrorDetail::key_with",
    "label_key",
    "message_key",
    "text_key",
];

/// Whether the path of a call (`crate::fl!` / `ErrorDetail::key` / `label_key`) is one of
/// [`KEY_APIS`].
fn is_key_api(path: &str) -> bool {
    let segments: Vec<&str> = path.rsplit("::").take(2).collect();
    let Some(last) = segments.first() else {
        return false;
    };
    if KEY_APIS.contains(last) {
        return true;
    }
    match segments.get(1) {
        Some(prev) => KEY_APIS.contains(&format!("{prev}::{last}").as_str()),
        None => false,
    }
}

/// Bytes that can make up a call name with a path (including the `crate`, `::` and `!` of
/// `crate::fl!`).
fn is_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'!')
}

/// Going back from just before `at`, returns the path of the function / macro call that encloses
/// `at`.
///
/// If a `[` or `{` is opened first it is not a call (such as an element of `vec!["…"]`), so
/// `None`.
fn enclosing_callee(masked: &str, at: usize) -> Option<&str> {
    let bytes = masked.as_bytes();
    let mut depth = 0usize;
    let mut i = at;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' if depth == 0 => {
                let path = callee_before(masked, i);
                return (!path.is_empty()).then_some(path);
            }
            b'[' | b'{' if depth == 0 => return None,
            b'(' | b'[' | b'{' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The path of the call just before `open` (the position of the opening bracket). A method call
/// is cut at the `.`, so it takes a form without the receiver, like `label_key`.
fn callee_before(text: &str, open: usize) -> &str {
    let bytes = text.as_bytes();
    let mut start = open;
    while start > 0 && is_path_byte(bytes[start - 1]) {
        start -= 1;
    }
    &text[start..open]
}

/// The argument range `[just after the opening bracket, closing bracket)` of the assertion macros
/// in `masked`.
///
/// The macro name is judged as "an identifier ending in `assert` / `assert_eq` / `assert_ne`"
/// (`debug_assert!` and any future alias are treated the same). The delimiter may be any of
/// `(` / `[` / `{`.
fn assert_spans(masked: &str) -> Vec<(usize, usize)> {
    let bytes = masked.as_bytes();
    let mut out = Vec::new();
    for (bang, _) in masked.match_indices('!') {
        let mut start = bang;
        while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            start -= 1;
        }
        let name = &masked[start..bang];
        if !(name.ends_with("assert") || name.ends_with("assert_eq") || name.ends_with("assert_ne"))
        {
            continue;
        }
        let mut open = bang + 1;
        while open < bytes.len() && bytes[open].is_ascii_whitespace() {
            open += 1;
        }
        let close = match bytes.get(open) {
            Some(b'(') => matching(bytes, open, b'(', b')'),
            Some(b'[') => matching(bytes, open, b'[', b']'),
            Some(b'{') => matching(bytes, open, b'{', b'}'),
            _ => continue,
        };
        if let Some(close) = close {
            out.push((open + 1, close));
        }
    }
    out
}

/// The position of the closing bracket matching the opening bracket at `open`.
fn matching(bytes: &[u8], open: usize, opener: u8, closer: u8) -> Option<usize> {
    let mut depth = 0usize;
    for (i, b) in bytes.iter().enumerate().skip(open) {
        if *b == opener {
            depth += 1;
        } else if *b == closer {
            // Give up on source whose pairing is broken (such as a bare token inside a macro).
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// Whether an assertion is in the shape of "looking at the key itself".
///
/// When the value being compared is itself the key, as in
/// `assert_eq!(ErrorDetail::key("…").to_string(), "…")`, it is right for the expected value to be a
/// key string. It is judged by call name, so merely writing the word "key" in a variable name or a
/// comment does not pass.
fn asserts_about_a_key(masked: &str, span: (usize, usize)) -> bool {
    let text = &masked[span.0..span.1];
    text.match_indices('(')
        .any(|(at, _)| is_key_api(callee_before(text, at)))
}

/// The tally of the scan. Used for the vacuity guard.
#[derive(Debug, Default)]
struct Tally {
    files: usize,
    asserts: usize,
    keys_in_asserts: usize,
}

/// The violations of one file, `(line, key)`.
fn violations_in(src: &str, keys: &BTreeSet<String>, tally: &mut Tally) -> Vec<(usize, String)> {
    let Lexed {
        masked, literals, ..
    } = lex(src);
    let spans = assert_spans(&masked);
    tally.asserts += spans.len();
    let mut out = Vec::new();
    for literal in &literals {
        if !keys.contains(&literal.value) {
            continue;
        }
        let Some(span) = spans
            .iter()
            .find(|(from, to)| (*from..*to).contains(&literal.start))
        else {
            continue;
        };
        tally.keys_in_asserts += 1;
        // An argument of the same resolution route (`fl!` / `tr`) or of an API that carries a key
        // (`ErrorDetail::key`).
        if enclosing_callee(&masked, literal.start - 1).is_some_and(is_key_api) {
            continue;
        }
        // The value being compared is itself the key (such as `label_key()`).
        if asserts_about_a_key(&masked, *span) {
            continue;
        }
        out.push((line_of(src, literal.start), literal.value.clone()));
    }
    out
}

// ---------------------------------------------------------------------------
// 1. The main point: the repository has no violation
// ---------------------------------------------------------------------------

#[test]
fn assertions_never_expect_a_bare_message_key() {
    let keys = message_keys();
    assert!(
        keys.len() >= 500,
        "only {} keys could be read from {REFERENCE_CATALOG}; the ftl reading is broken",
        keys.len()
    );

    let mut tally = Tally::default();
    let mut report = String::new();
    let mut count = 0usize;

    for path in rust_files() {
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        tally.files += 1;
        for (line, key) in violations_in(&src, &keys, &mut tally) {
            count += 1;
            report.push_str(&format!("  {}:{}  {:?}\n", rel(&path), line, key));
        }
    }

    assert!(
        count == 0,
        "{count} places write an i18n message key directly into the expected value of an assertion.\n\
         `fl!` returns the key only while the loader is uninitialized, so it fails when a test that\n\
         calls `i18n::init` runs first in the same test binary (it depends on the test order = a green CI is not safe).\n\
         Build the expected value with `crate::fl!(\"…\")` too, or compare with an API that returns the key (`*_key()`):\n{report}"
    );

    // Vacuity guard. If the scanner breaks, it falls over green with "0 violations". The lower
    // bounds are taken from the measurements of #1663 (610 files / 12240 assertions / 51 keys
    // inside assertions) and are values that ordinary growth and shrinkage do not drop below.
    assert!(
        tally.files >= 400,
        "only {} .rs files were scanned; the starting point of the scan is broken",
        tally.files
    );
    assert!(
        tally.asserts >= 8000,
        "only {} assertions were picked up; the macro detection is broken",
        tally.asserts
    );
    assert!(
        tally.keys_in_asserts >= 30,
        "only {} keys inside assertions were found; the key set or the scan is broken",
        tally.keys_in_asserts
    );
}

// ---------------------------------------------------------------------------
// 2. Pinning the scanner itself
// ---------------------------------------------------------------------------
//
// Against the real code alone, the state where nothing can be found any more cannot be told apart
// from the state where "there is no violation".
//
// The fixtures build source fragments with `format!`. Writing an assertion directly would make
// this file itself trip `assertions_never_expect_a_bare_message_key` above (the key is held as a
// constant outside the assertion).

/// A real key used for the fixtures. Placed outside the assertion (the note above).
const KEY: &str = "tree-section-wsl";

fn violations(src: &str) -> Vec<String> {
    let keys = message_keys();
    let mut tally = Tally::default();
    violations_in(src, &keys, &mut tally)
        .into_iter()
        .map(|(_, key)| key)
        .collect()
}

#[test]
fn the_catalog_supplies_the_fixture_key() {
    // If the fixture key stops existing, the checks below all become vacuous together.
    assert!(message_keys().contains(KEY), "{KEY} is not in the catalog");
}

#[test]
fn the_scanner_flags_a_bare_key_expectation() {
    let src = format!(r#"assert_eq!(label, "{KEY}");"#);
    assert_eq!(violations(&src), vec![KEY.to_string()]);
}

#[test]
fn the_scanner_flags_a_key_inside_a_collection_expectation() {
    // The shape at filing. An element of `vec![…]` is not an argument of a call, so merely
    // following the enclosure could miss it.
    let src = format!(r#"assert_eq!(labels, vec!["{KEY}", "Ubuntu", "home"]);"#);
    assert_eq!(violations(&src), vec![KEY.to_string()]);
}

#[test]
fn the_scanner_flags_a_key_wrapped_in_some() {
    let src = format!(r#"assert_eq!(label.as_deref(), Some("{KEY}"));"#);
    assert_eq!(
        violations(&src),
        vec![KEY.to_string()],
        "`Some(…)` is not a resolution route"
    );
}

#[test]
fn the_scanner_ignores_an_expectation_resolved_through_the_same_path() {
    // The shape after the fix. When uninitialized both sides are keys, and when initialized both
    // sides are translated text.
    let src = format!(r#"assert_eq!(label, Some(crate::fl!("{KEY}")));"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_an_assertion_about_the_key_itself() {
    // The `Display` of `ErrorDetail` writes the key as it is (it does not consult the loader). It
    // is right for the expected value to be a key string.
    let src = format!(r#"assert_eq!(ErrorDetail::key("{KEY}").to_string(), "{KEY}");"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_an_assertion_about_a_key_returning_api() {
    let src = format!(r#"assert_eq!(format.label_key(), "{KEY}");"#);
    assert_eq!(violations(&src), Vec::<String>::new());
    let src = format!(r#"assert_eq!(detail, ErrorDetail::key_with("{KEY}", args));"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_an_expectation_checked_by_the_two_sample_predicate() {
    // `i18n::resolved_like` draws the expected value twice, before and after the production
    // (`src/infrastructure/i18n.rs`).
    let src = format!(r#"assert!(i18n::resolved_like("{KEY}", || produce()).is_ok());"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_key_api_check_does_not_match_unrelated_key_shaped_names() {
    // An exclusion falls to the side of missed detection. The many `*_key` / `key_*` in the
    // repository that are unrelated to i18n must not be let through (the review finding of
    // PR #1679).
    for callee in [
        "natural_key",
        "credential_key",
        "name_key",
        "dir_key",
        "keys_of",
        "key_of",
        "key_msg",
    ] {
        let src = format!(r#"assert_eq!({callee}(x), "{KEY}");"#);
        assert_eq!(
            violations(&src),
            vec![KEY.to_string()],
            "{callee} is let through as an i18n key API"
        );
    }
    // Even if an unrelated `*_key` is mixed into the same assertion, it is not let through.
    let src = format!(r#"assert_eq!(map.contains_key(x), true, "{KEY}");"#);
    assert_eq!(violations(&src), vec![KEY.to_string()]);
}

#[test]
fn the_key_api_check_needs_the_qualifier_for_short_names() {
    // A short name such as `tr` passes only with its qualifier (to avoid confusion with `attr`
    // and the like).
    let src = format!(r#"assert_eq!(label, i18n::tr("{KEY}"));"#);
    assert_eq!(violations(&src), Vec::<String>::new());
    let src = format!(r#"assert_eq!(label, crate::infrastructure::i18n::tr("{KEY}"));"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_keys_outside_assertions() {
    // A catalog check that reads the ftl directly, and a struct literal that carries a key.
    let src = format!(r#"for key in ["{KEY}"] {{ check(key); }}"#);
    assert_eq!(violations(&src), Vec::<String>::new());
    let src = format!(r#"ViewPlaceholder::Error {{ key: "{KEY}", args: vec![] }}"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_strings_that_are_not_keys() {
    // A prefix (there is no message of the same name) and translated text itself.
    let src = r#"assert_eq!(label, "tree-section-"); assert_eq!(label, "WSL");"#;
    assert_eq!(violations(src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_assertions_inside_comments() {
    // The fixed shape / the shape before the fix can be written as examples in a doc comment.
    // Without masking, the explanation of this module itself would be raised as a violation.
    let src = format!("/// assert_eq!(label, \"{KEY}\");\nfn f() {{}}");
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_span_finder_covers_the_assertion_macros() {
    for macro_name in ["assert", "assert_eq", "assert_ne", "debug_assert"] {
        let src = format!(r#"{macro_name}!(label == "{KEY}");"#);
        assert_eq!(
            violations(&src),
            vec![KEY.to_string()],
            "{macro_name}! is not being looked at"
        );
    }
    // A call that is not an assertion is out of scope (drawing with `fl!` is the right shape, so
    // picking it up would make implementation code violate across the board).
    let src = format!(r#"let label = crate::fl!("{KEY}");"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}
