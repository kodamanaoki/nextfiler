//! Guarantees that the payload of `AppError` has no Japanese wording written directly by a
//! developer (#1652).
//!
//! # Why it is checked by machine
//!
//! The payload of `AppError` goes through `message_args()` and is inserted **as is** into the
//! catalog's `{$message}` (`error-authentication = 認証エラー: {$message}`; for
//! `error-search-unsupported = {$message}` the whole body is the payload). Putting a Japanese
//! literal there makes Japanese show up even in the en locale, as
//! **`Authentication error: ブラウザーの起動に失敗しました`**.
//!
//! None of the existing checks reaches it — `all_locales_have_identical_message_keys` only looks
//! at the key sets, `ja_catalog_uses_consistent_terminology` reads only the values of the ftl, and
//! `markdown_uses_consistent_terminology` (removed at #2858) reads only `.md`. That is what was
//! fixed by hand at #1636 for the `"ブラウザーの起動に失敗しました"` of `oauth_token_provider.rs`,
//! and the doc of `JA_TERMS` also recorded this hole.
//!
//! # Shape of the restriction
//!
//! **There is no string literal containing Japanese characters inside the parentheses following
//! `AppError::<variant>`.** Messages that come from the OS or an external source
//! (`e.to_string()`, the error JSON of an API) are not string literals, so they are naturally out
//! of scope, and only wording written by a developer is caught.
//!
//! **No distinction by variant (uniform).** A precise version that looks only at the `{$message}`
//! kind, whose payload is prose, was considered, but it would need a layer that machine-parses
//! `message_args()` of `error.rs`, and if that silently falls off, missed detection — the
//! dangerous side — follows. Being uniform, a false positive falls on the safe side of "failing
//! noisily", and the workaround when one wants to put a Japanese file name in a test is obvious
//! (bind it to a variable and pass that, or make it ASCII).
//!
//! # No exclusion is written
//!
//! No exclusion that skips `#[cfg(test)]` is placed either. It would leak through forms other than
//! `mod tests` (a separate `tests.rs`, a `#[cfg(test)] fn`), and an exclusion is an operation that
//! *throws away*, so getting it wrong silently passes (the lesson of #1544 / #1607). The 5 places
//! that were in tests have been moved to English.
//!
//! # Vacuity guard
//!
//! If the scanner breaks, it falls over green with "0 Japanese literals". So
//!
//! - lower bounds are put on the number of files scanned, the number of `AppError::` spans found,
//!   and the number of string literals picked up inside spans, and
//! - **the scanner itself is pinned with fixtures** (against the real code alone, even a scanner
//!   that can no longer find a single `AppError::` would go undetected).
//!
//! # The scanner is shared
//!
//! The lexing (separating comments from string literals) and the file enumeration are in
//! `tests/common/mod.rs`, shared with `tests/browser_page_i18n_test.rs` (#1658), which looks at the
//! pages returned to the browser. If different faces of the same hole are watched by separate
//! scanners, fixing only one silently loosens the other. The fixtures sit in the files of the
//! users, so if the shared part breaks, **both** turn red.

use std::fs;

// The judgment of whether something is Japanese is shared with `i18n.rs`. The
// `error_detail_messages_are_translated_in_the_reference_locale`, which looks at the
// `error-detail-*` of the en catalog, reads the same table, so this prevents a pass-through from
// arising when the code point ranges are extended in only one of them (the per-code-point pinning
// tests are there as well).
use nextfiler::infrastructure::i18n::contains_japanese;

mod common;
use common::{Lexed, lex, line_of, rel, rust_files};

// ---------------------------------------------------------------------------
// Carving out `AppError::<variant>( … )`
// ---------------------------------------------------------------------------

/// The contents of the parentheses following `AppError::Variant` (the byte range is from just
/// after the opening bracket to just before the closing bracket).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ErrorSpan {
    variant: String,
    /// The starting byte position of `AppError::` (for messages).
    at: usize,
    start: usize,
    end: usize,
}

fn closing_of(open: char) -> char {
    match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        other => panic!("not an opening bracket: {other}"),
    }
}

/// Searches for the closing bracket matching the `open` position of `masked` and returns its
/// position.
fn match_bracket(masked: &str, open: usize) -> Option<usize> {
    let bytes = masked.as_bytes();
    let mut stack: Vec<char> = Vec::new();
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        let c = b as char;
        match c {
            '(' | '[' | '{' => stack.push(c),
            ')' | ']' | '}' => {
                let expected = stack.pop().map(closing_of)?;
                if expected != c {
                    return None;
                }
                if stack.is_empty() {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The prefixes to scan.
///
/// `AppError::` alone is not enough — now that the payload is an [`ErrorDetail`], the detail text
/// can also be written in the form `ErrorDetail::Raw("…")`. If that is placed in a helper function
/// outside `AppError::` (`detail()` in `smb_filesystem/connection.rs` is a real example), it slips
/// through.
///
/// [`ErrorDetail`]: nextfiler::domain::error::ErrorDetail
const MARKERS: &[&str] = &["AppError::", "ErrorDetail::"];

fn error_spans(lexed: &Lexed) -> Vec<ErrorSpan> {
    let masked = &lexed.masked;
    let bytes = masked.as_bytes();
    let mut out = Vec::new();
    for marker in MARKERS {
        let mut from = 0usize;
        while let Some(rel) = masked[from..].find(marker) {
            let at = from + rel;
            from = at + marker.len();
            let mut i = from;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let variant = format!("{marker}{}", &masked[from..i]);
            if variant == *marker {
                continue;
            }
            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || !matches!(bytes[i], b'(' | b'{') {
                // Ones that take no arguments (`AppError::Unauthorized`, `ErrorDetail` in a type
                // annotation).
                continue;
            }
            let Some(close) = match_bracket(masked, i) else {
                panic!("the parenthesis of `{variant}` is not closed (possibly a scanner bug)");
            };
            out.push(ErrorSpan {
                variant,
                at,
                start: i + 1,
                end: close,
            });
        }
    }
    out.sort_by_key(|s| s.at);
    out
}

/// The tally of the scan. Also used for the lower-bound guard (vacuity guard).
#[derive(Debug, Default)]
struct Tally {
    files: usize,
    spans: usize,
    literals_in_spans: usize,
}

/// Collects the violations of one file.
fn violations_in(src: &str, tally: &mut Tally) -> Vec<(usize, String, String)> {
    let lexed = lex(src);
    let mut out = Vec::new();
    for span in error_spans(&lexed) {
        tally.spans += 1;
        for literal in &lexed.literals {
            if literal.start < span.start || literal.start >= span.end {
                continue;
            }
            tally.literals_in_spans += 1;
            if contains_japanese(&literal.value) {
                out.push((
                    line_of(src, span.at),
                    span.variant.clone(),
                    literal.value.clone(),
                ));
            }
        }
    }
    out
}

/// Calls that pin the locale at creation. If one is inside the parentheses of `AppError::…` /
/// `ErrorDetail::…`, the detail text gets baked in **the language at the time it was made** (the
/// review finding of #1652 / PR #1655).
const EAGER_RESOLVERS: &[&str] = &["crate::fl!", "i18n::tr(", "i18n::tr_args("];

/// Collects the "resolutions at creation" of one file.
fn eager_resolutions_in(src: &str) -> Vec<(usize, String, String)> {
    let lexed = lex(src);
    let mut out = Vec::new();
    for span in error_spans(&lexed) {
        // `masked` has strings and comments masked out, so it does not react to examples in
        // comments.
        let body = &lexed.masked[span.start..span.end];
        for call in EAGER_RESOLVERS {
            if body.contains(call) {
                out.push((
                    line_of(src, span.at),
                    span.variant.clone(),
                    (*call).to_string(),
                ));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 1. The main point: the repository has no violation
// ---------------------------------------------------------------------------

#[test]
fn app_error_payloads_carry_no_japanese_literals() {
    let mut tally = Tally::default();
    let mut report = String::new();
    let mut count = 0usize;

    for path in rust_files() {
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        tally.files += 1;
        for (line, variant, value) in violations_in(&src, &mut tally) {
            count += 1;
            report.push_str(&format!(
                "  {}:{}  {}  {:?}\n",
                rel(&path),
                line,
                variant,
                value
            ));
        }
    }

    assert!(
        count == 0,
        "{count} Japanese literals in the payload of AppError. Add a catalog key\n\
         (`error-detail-*`) and pass `ErrorDetail::key(\"…\")`.\n\
         The payload is inserted into the body as is, so written directly it shows Japanese even in the en locale:\n{report}"
    );

    // Vacuity guard. Even if the scanner breaks and can no longer find a single one, the assert
    // above would pass. The lower bounds are taken from the measurements of #1652 (598 files / 893
    // spans / 311 literals inside spans) and are values that ordinary growth and shrinkage do not
    // drop below.
    assert!(
        tally.files >= 400,
        "only {} .rs files were scanned; the starting point of the scan is broken",
        tally.files
    );
    assert!(
        tally.spans >= 600,
        "only {} `AppError::…` spans were found; the scanner is broken",
        tally.spans
    );
    assert!(
        tally.literals_in_spans >= 150,
        "only {} string literals inside spans were picked up; the literal extraction is broken",
        tally.literals_in_spans
    );
}

/// The detail text is **not resolved at creation** (the review finding of #1652 / PR #1655).
///
/// `tests/error_locale_deferral_test.rs` pins the mechanism (carry the `ErrorDetail` and resolve it
/// at display time), but it does not look at **whether the production construction sites use that
/// mechanism** — it builds an `ErrorDetail` directly to check, so it stays green even if one more
/// place is written as `AppError::…(crate::fl!("…"))`. This is the equation on the real code side,
/// and only with both in place is "do not pin at creation" protected.
#[test]
fn app_error_payloads_are_not_resolved_at_construction_time() {
    let mut report = String::new();
    let mut count = 0usize;
    let mut files = 0usize;

    for path in rust_files() {
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        files += 1;
        for (line, variant, call) in eager_resolutions_in(&src) {
            count += 1;
            report.push_str(&format!(
                "  {}:{}  {}  {}\n",
                rel(&path),
                line,
                variant,
                call
            ));
        }
    }

    assert!(files >= 400, "only {files} .rs files were scanned");
    assert!(
        count == 0,
        "{count} places pin the locale at creation. Carry the key and arguments as they are with\n\
         `ErrorDetail::key` / `key_with`, and leave the resolution to `ErrorPresenter::localize`\n\
         (if the language changes between creation and display, only the outer part becomes the new language and they get mixed):\n{report}"
    );
}

// ---------------------------------------------------------------------------
// 2. Pinning the scanner itself
// ---------------------------------------------------------------------------
//
// Against the real code alone, the state where the scanner can no longer find anything cannot be
// told apart from the state where "there is no violation". Here, with synthetic sources, it is
// pinned directly that the scanner picks up what it should and does not pick up what it must not.

/// Scans a synthetic source and returns the sequence of `(variant, literal)`.
fn violations(src: &str) -> Vec<(String, String)> {
    let mut tally = Tally::default();
    violations_in(src, &mut tally)
        .into_iter()
        .map(|(_, variant, value)| (variant, value))
        .collect()
}

// The fixtures are put in raw strings. To the scanner they are **one outer literal**, so the
// `AppError::` inside is not interpreted as code — this file itself does not trip the
// `app_error_payloads_carry_no_japanese_literals` above.

#[test]
fn scanner_flags_a_plain_literal() {
    let src = r#"fn f() { Err(AppError::Unknown("失敗".to_string().into())) }"#;
    assert_eq!(
        violations(src),
        vec![("AppError::Unknown".to_string(), "失敗".to_string())]
    );
}

#[test]
fn scanner_flags_a_literal_inside_format() {
    // The measurement at the filing of #1652 looked only at the literal right after `AppError::…(`
    // and failed to count this shape. The whole span is looked at in order to pick it up.
    let src = r#"AppError::ArchiveError(format!("展開に失敗: {e}").into())"#;
    assert_eq!(
        violations(src),
        vec![(
            "AppError::ArchiveError".to_string(),
            "展開に失敗: {e}".to_string()
        )]
    );
}

#[test]
fn scanner_flags_a_literal_in_a_struct_variant() {
    // The 6 that were missed at filing (`smb_filesystem/connection.rs`) are this shape. A way of
    // measuring that searches for `AppError::…(` does not reach a variant that starts with `{`.
    let src = r#"AppError::SmbConnectionError { message: "共有名が見つかりません".into(), win32_code: None }"#;
    assert_eq!(
        violations(src),
        vec![(
            "AppError::SmbConnectionError".to_string(),
            "共有名が見つかりません".to_string()
        )]
    );
}

#[test]
fn scanner_flags_a_raw_string_literal() {
    let src = r##"AppError::Unknown(r#"失敗"#.to_string().into())"##;
    assert_eq!(
        violations(src),
        vec![("AppError::Unknown".to_string(), "失敗".to_string())]
    );
}

#[test]
fn scanner_ignores_japanese_outside_the_span() {
    // Comments, doc comments, and literals outside the span are out of scope. Only the payload
    // shows on screen, and binding this far would catch the 4800+ Japanese literals in `src/` (such
    // as the assert wording of tests) as collateral.
    let src = r#"
// 失敗
/// 失敗
/* 失敗 */
let msg = "失敗";
assert!(x, "失敗した");
AppError::Unknown(msg)
"#;
    assert_eq!(violations(src), Vec::new());
}

#[test]
fn scanner_ignores_ascii_payloads() {
    let src = r#"AppError::InternalError("I18N LOADER lock poisoned".into())"#;
    assert_eq!(violations(src), Vec::new());
}

#[test]
fn scanner_does_not_treat_a_lifetime_as_a_char_literal() {
    // If `'a` were consumed as a character literal, the `"` up to the next `'` would be lost
    // sight of, and the literal inside the span would be missed.
    let src = r#"fn f<'a>(s: &'a str) { AppError::Unknown("失敗".into()); }"#;
    assert_eq!(
        violations(src),
        vec![("AppError::Unknown".to_string(), "失敗".to_string())]
    );
}

#[test]
fn scanner_does_not_count_brackets_inside_literals() {
    // Counting `'('` or `"("` would shift the bracket pairing and make the span longer (or
    // shorter) than it should be. If the span stretches here, the `"失敗"` behind it would be
    // mistaken for the payload.
    let src =
        r#"AppError::Unknown(s.split('(').next().unwrap_or("(").to_string()); let t = "失敗";"#;
    assert_eq!(violations(src), Vec::new());
}

#[test]
fn scanner_handles_nested_error_construction() {
    let src = r#"AppError::Unknown(format!("{}", AppError::Unknown("失敗".into())).into())"#;
    // It is counted twice, by the outer and the inner (the same literal falls in both spans). Not
    // missing it is the requirement, and being reported in duplicate does no real harm.
    assert_eq!(
        violations(src),
        vec![
            ("AppError::Unknown".to_string(), "失敗".to_string()),
            ("AppError::Unknown".to_string(), "失敗".to_string()),
        ]
    );
}

// The pinning test of `contains_japanese` itself (which scripts it picks up) is in
// `contains_japanese_covers_the_scripts_that_reach_the_screen` of `i18n.rs`, where the function
// lives.
