//! Guarantees that the **pages returned to the user's browser** have no Japanese written directly
//! by a developer (#1658).
//!
//! # Why it is checked by machine
//!
//! Right after receiving the authorization code, the OAuth callback returns a completion page to
//! the browser. This is not an application window, so neither `AppError` nor Win32 drawing is
//! involved: it **just builds HTML and writes it to a socket**. At filing, that HTML had Japanese
//! written directly in 3 places, and Japanese showed even in the en locale. On top of that only
//! `<title>` was English, so the locale was split within a single page. `make_auth_service` hands
//! a single `OAuthTokenProvider` out to 5 routes, so it was a path that **is always taken whenever
//! an OAuth sign-in succeeds**.
//!
//! None of the existing checks reaches it — `app_error_payloads_carry_no_japanese_literals`
//! (#1652) looks only inside the parentheses of `AppError::…` / `ErrorDetail::…`,
//! `ja_catalog_uses_consistent_terminology` reads only the values of the ftl, and
//! `markdown_uses_consistent_terminology` (removed at #2858) reads only `.md`.
//!
//! # Shape of the restriction
//!
//! **A "string literal that goes to the user's browser" has no Japanese characters.**
//!
//! The target is decided by **content**, not by location ([`is_served_to_a_browser`]). `src/` has
//! more than 5000 Japanese string literals, most of which are test expectations and logs, so they
//! cannot be banned across the board. Naming a location, as in "look at
//! `oauth_token_provider.rs`", would break the moment a page is built somewhere else next (the same
//! reason the scan of #1652 is confined to the span of `AppError::`). If it is decided by content,
//! the same check works **whichever file a new page is written in**.
//!
//! # What is not targeted
//!
//! - **Fixtures for parsing the other side's response.** Something where `HTTP/1.1 200 OK` appears
//!   inside XML, like a WebDAV `PROPFIND` response, is not "a page we return". Such fixtures
//!   normally contain Japanese file names, so a status line counts as a response **only when it is
//!   at the start of the literal**.
//! - **Comments.** Markup written as an example in a doc comment is masked by lexing
//!   (`tests/common/mod.rs`).
//!
//! # Where this check alone is not enough
//!
//! The judgment is confined to a single literal, so **splitting the markup and the wording into
//! separate literals slips through**, as in `let msg = "…"; format!("<html>{msg}</html>")`. What
//! catches it regardless of how it is assembled is the job of
//! `tests/auth_callback_page_locale_test.rs`, which looks at the actually rendered page. The static
//! scan sees "a new page was added somewhere", and the dynamic check sees "the content of a page
//! that already exists" — with only one of them, a hole remains.

use std::fs;

// The judgment of whether something is Japanese is shared with `i18n.rs` (and the check of #1652).
// This prevents a pass-through from arising when the code point ranges are extended in only one
// of them.
use nextfiler::infrastructure::i18n::contains_japanese;

mod common;
use common::{lex, line_of, rel, rust_files};

/// Whether this string literal goes to the user's browser as it is.
///
/// - What **we build** as an HTTP response: starts with a status line.
/// - An HTML document: contains `<html` or `<!doctype html`.
///
/// The status line is not looked for with `contains` so as not to catch fixtures that parse the
/// other side's response (such as `<d:status>HTTP/1.1 200 OK</d:status>` in a WebDAV `PROPFIND`
/// response).
fn is_served_to_a_browser(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.starts_with("http/1.") || lower.contains("<html") || lower.contains("<!doctype html")
}

/// The tally of the scan. Used for the lower-bound guard (vacuity guard).
#[derive(Debug, Default)]
struct Tally {
    files: usize,
    literals: usize,
    served: usize,
}

/// Collects the violations of one file. What it returns is `(line, excerpt of the literal)`.
fn violations_in(src: &str, tally: &mut Tally) -> Vec<(usize, String)> {
    let lexed = lex(src);
    let mut out = Vec::new();
    for literal in &lexed.literals {
        tally.literals += 1;
        if !is_served_to_a_browser(&literal.value) {
            continue;
        }
        tally.served += 1;
        if contains_japanese(&literal.value) {
            out.push((line_of(src, literal.start), excerpt(&literal.value)));
        }
    }
    out
}

/// An excerpt for the report. The markup of a whole page is long, so only the head is shown.
fn excerpt(value: &str) -> String {
    const LIMIT: usize = 120;
    if value.chars().count() <= LIMIT {
        return value.to_string();
    }
    let head: String = value.chars().take(LIMIT).collect();
    format!("{head}…")
}

// ---------------------------------------------------------------------------
// 1. The main point: the repository has no violation
// ---------------------------------------------------------------------------

#[test]
fn pages_served_to_the_browser_carry_no_japanese_literals() {
    let mut tally = Tally::default();
    let mut report = String::new();
    let mut count = 0usize;

    for path in rust_files() {
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        tally.files += 1;
        for (line, value) in violations_in(&src, &mut tally) {
            count += 1;
            report.push_str(&format!("  {}:{}  {:?}\n", rel(&path), line, value));
        }
    }

    assert!(
        count == 0,
        "{count} Japanese literals in pages returned to the browser. Move the wording to catalog \
         keys\n\
         (like `auth-callback-*`), and insert it after drawing it with `fl!` and escaping it.\n\
         Written directly, a Japanese page appears even in the en locale:\n{report}"
    );

    // Vacuity guard. If the scanner or the classifier breaks, it falls over green with "0
    // violations". The lower bounds are taken from the measurements of #1658 (608 files / 30824
    // literals / 24 that go to the browser) and are values that ordinary growth and shrinkage do
    // not drop below.
    assert!(
        tally.files >= 400,
        "only {} .rs files were scanned; the starting point of the scan is broken",
        tally.files
    );
    assert!(
        tally.literals >= 20000,
        "only {} string literals were picked up; the lexing is broken",
        tally.literals
    );
    assert!(
        tally.served >= 10,
        "only {} literals that go to the browser were found; the classifier is broken",
        tally.served
    );
}

// ---------------------------------------------------------------------------
// 2. Pinning the classifier and the scanner themselves
// ---------------------------------------------------------------------------
//
// Against the real code alone, the state where nothing can be found any more cannot be told apart
// from the state where "there is no violation".
//
// The fixtures are assembled with **the markup and the Japanese in separate literals**. Written
// together in one literal, this file itself would trip
// `pages_served_to_the_browser_carry_no_japanese_literals` above.

/// `認証が完了しました`. Kept apart from the literals that contain markup (the note above).
const JAPANESE: &str = "認証が完了しました";

fn violations(src: &str) -> Vec<String> {
    let mut tally = Tally::default();
    violations_in(src, &mut tally)
        .into_iter()
        .map(|(_, value)| value)
        .collect()
}

#[test]
fn the_classifier_flags_a_response_we_build() {
    assert!(is_served_to_a_browser(
        "HTTP/1.1 200 OK\\r\\nContent-Type: text/html\\r\\n\\r\\n"
    ));
    assert!(is_served_to_a_browser("<!DOCTYPE html><body>hi</body>"));
    assert!(
        is_served_to_a_browser("<HTML>"),
        "must not miss it because of the case of the tag name"
    );
}

#[test]
fn the_classifier_ignores_a_status_line_inside_a_document() {
    // A fixture for parsing the other side's response (a WebDAV PROPFIND response). It is not a
    // page we return, so it is out of scope. Such fixtures normally contain Japanese file names.
    let propfind = format!(
        "<d:response><d:href>/dav/{}.txt</d:href><d:status>HTTP/1.1 200 OK</d:status></d:response>",
        JAPANESE
    );
    assert!(!is_served_to_a_browser(&propfind));
}

#[test]
fn the_classifier_ignores_ordinary_text() {
    assert!(!is_served_to_a_browser("C:\\\\Users\\\\x"));
    assert!(!is_served_to_a_browser(""));
    assert!(
        !is_served_to_a_browser("a < b && c > d"),
        "must not treat it as markup just because of the inequality signs"
    );
}

#[test]
fn the_scanner_flags_japanese_in_a_page() {
    let src = format!(r#"let page = "<html><h2>{JAPANESE}</h2></html>";"#);
    assert_eq!(
        violations(&src),
        vec![format!("<html><h2>{JAPANESE}</h2></html>")]
    );
}

#[test]
fn the_scanner_flags_japanese_in_a_response_header_literal() {
    let src = format!(r#"format!("HTTP/1.1 200 OK\r\n\r\n<p>{JAPANESE}</p>")"#);
    assert_eq!(
        violations(&src).len(),
        1,
        "the form that starts with a status line"
    );
}

#[test]
fn the_scanner_ignores_a_localized_page() {
    // The shape after the fix. The wording comes from the catalog, so the markup literal has no
    // Japanese.
    let src = r#"format!("<html><h2>{}</h2></html>", escape_html(&crate::fl!("auth-callback-success-title")))"#;
    assert_eq!(violations(src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_japanese_outside_served_literals() {
    // Binding even Japanese that does not show on screen (test expectations, logs) would catch
    // the 5000+ in `src/` as collateral.
    let src = format!(r#"assert_eq!(name, "{JAPANESE}");"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_markup_examples_in_comments() {
    // A page example can be written in a doc comment. Without masking, the explanation of this
    // module itself would be raised as a violation.
    // The string of this fixture itself would be treated as markup, so the Japanese is inserted
    // as a separate literal (the note at the top of the file).
    let src = format!("/// <html><h2>{JAPANESE}</h2></html>\nfn f() {{}}");
    assert_eq!(violations(&src), Vec::<String>::new());
}
