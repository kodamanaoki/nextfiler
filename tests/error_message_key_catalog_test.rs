//! Guarantees that the keys [`AppError::message_key`] returns actually exist in the i18n catalogs
//! (#1868).
//!
//! # Why it is checked by machine
//!
//! `message_key()` only returns a key string; resolving it is up to the display side
//! (`ErrorPresenter::localize`). **A misspelling still type-checks, and the tests still pass** —
//! when a new variant was added at `#1868`, a mutation that changed one character of the key left
//! `cargo test` all green. It breaks only at run time, only when that error occurs, and since it
//! shows only "in the situation where that error happened", it is hard to notice.
//!
//! None of the existing checks reaches this:
//!
//! - `all_locales_have_identical_message_keys` (`i18n.rs`) only looks at **whether the key sets of
//!   ja and en are the same**. A key missing from both stays missing from both and still matches.
//! - `error_message_i18n_test` looks at **whether the `AppError` payload has a Japanese literal**.
//! - `i18n_key_expectation_test` is a restriction that forbids writing keys directly into **test
//!   expectations**, and points the opposite way.
//!
//! # Shape of the restriction
//!
//! **Every string literal that appears in the body of `message_key()` is a message ID in both the
//! ja and en catalogs.**
//!
//! Both ja and en are checked so as not to lean on `all_locales_have_identical_message_keys`. That
//! is a different invariant running in a different test binary, and if it ever changes to allow
//! adding to only one side, this check would loosen silently.
//!
//! # The analysis is done on the AST
//!
//! `syn` on the Rust side and `fluent-syntax` on the ftl side (both already dev-dependencies). A
//! line-based pick-up of `=> "…"` drops the keys inside an arm that opens a block
//! (`ArchivePasswordUnsupportedFormat(_) => { … }`) — in fact, the regular expression tried out
//! before writing this restriction missed exactly that. **A miss stays green**, so it reads in a
//! way that does not depend on variations in how the code is written.
//!
//! # Vacuity guard
//!
//! If the extractor breaks, it falls over green with "0 keys". So
//!
//! - a lower bound is put on the number of keys picked up, and
//! - **the extractor itself is pinned with fixtures** (against the real code alone, even failing to
//!   find `message_key` would go undetected).

use std::collections::BTreeSet;
use std::path::PathBuf;

mod common;

/// The scan target. The file that defines `AppError::message_key`.
const ERROR_SOURCE: &str = "src/domain/error.rs";

/// The catalogs. A key is required to exist in **all** of those listed here.
const CATALOGS: &[&str] = &[
    "assets/i18n/ja/nextfiler.ftl",
    "assets/i18n/en/nextfiler.ftl",
];

/// The lower bound on the number of keys that should be picked up (55 as of 2026-08-26). It is a
/// sentinel so that an extractor that broke and yields 0 is not read as "no violation"; it does
/// not pin the exact count.
const MIN_KEYS: usize = 50;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Collects every string literal that appears in the body of `message_key`.
///
/// Regardless of the shape of the arm (returns an expression / opens a block / delegates to another
/// implementation), it walks the whole AST of the body and picks up only the strings of `ExprLit`.
/// An arm that has no literal, such as `Unresolved(inner) => inner.message_key()`, is naturally out
/// of scope.
fn keys_in_message_key(source: &str) -> Vec<String> {
    use syn::visit::Visit;

    struct Literals(Vec<String>);
    impl<'ast> Visit<'ast> for Literals {
        fn visit_expr_lit(&mut self, node: &'ast syn::ExprLit) {
            if let syn::Lit::Str(s) = &node.lit {
                self.0.push(s.value());
            }
        }
    }

    struct FindFn(Option<syn::Block>);
    impl<'ast> Visit<'ast> for FindFn {
        fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
            if node.sig.ident == "message_key" {
                self.0 = Some(node.block.clone());
            }
        }
    }

    let file = syn::parse_file(source).expect("error.rs should parse as Rust");
    let mut finder = FindFn(None);
    finder.visit_file(&file);
    let block = finder
        .0
        .expect("`fn message_key` not found; if renamed, revisit ERROR_SOURCE as well");
    let mut literals = Literals(Vec::new());
    literals.visit_block(&block);
    literals.0
}

/// Collects the message IDs of an ftl (from the `fluent-syntax` AST; `-term` terms are out of
/// scope).
fn message_ids(source: &str) -> BTreeSet<String> {
    use fluent_syntax::ast;

    let resource =
        fluent_syntax::parser::parse(source).unwrap_or_else(|(resource, _errors)| resource);
    resource
        .body
        .iter()
        .filter_map(|entry| match entry {
            ast::Entry::Message(message) => Some(message.id.name.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn every_message_key_exists_in_every_catalog() {
    let source = std::fs::read_to_string(repo_root().join(ERROR_SOURCE))
        .unwrap_or_else(|e| panic!("cannot read {ERROR_SOURCE}: {e}"));
    let keys = keys_in_message_key(&source);
    assert!(
        keys.len() >= MIN_KEYS,
        "only {} keys were picked up from `message_key` (lower bound {MIN_KEYS}); the extractor is suspected broken",
        keys.len()
    );

    for catalog in CATALOGS {
        let text = std::fs::read_to_string(repo_root().join(catalog))
            .unwrap_or_else(|e| panic!("cannot read {catalog}: {e}"));
        let ids = message_ids(&text);
        assert!(
            !ids.is_empty(),
            "{catalog}: not a single message ID could be picked up"
        );
        let missing: Vec<&String> = keys.iter().filter(|k| !ids.contains(*k)).collect();
        assert!(
            missing.is_empty(),
            "{catalog}: a key `AppError::message_key` returns is not in the catalog (a raw key \
             would be shown on screen at run time): {missing:#?}"
        );
    }
}

/// The whole `error-detail-*` names written in a source (#2972).
///
/// A literal of that shape anywhere counts, not only inside `ErrorDetail::key(…)`: a key is also
/// kept in a `const` and passed by name (`ENCRYPTED_LIBRARY_KEY` in Seafile). A prefix used to
/// test a resolved message (`"error-detail-"`) ends in a hyphen and is not a key.
///
/// A literal passed straight to `ErrorDetail::key` / `key_with` / `with_diagnostic` counts whatever
/// its name is (`file-verify-identity-unknown` in the job).
fn detail_keys_in(source: &str) -> Vec<String> {
    let lexed = common::lex(source);
    lexed
        .literals
        .iter()
        .filter(|literal| {
            // `start` is just after the opening quote.
            let before = lexed.masked[..literal.start.saturating_sub(1)].trim_end();
            let passed_as_a_key = [
                "ErrorDetail::key(",
                "ErrorDetail::key_with(",
                "ErrorDetail::with_diagnostic(",
            ]
            .iter()
            .any(|call| before.ends_with(call));
            let value = &literal.value;
            passed_as_a_key
                || (value.starts_with("error-detail-")
                    && !value.ends_with('-')
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
        })
        .map(|literal| literal.value.clone())
        .collect()
}

/// A misspelled `ErrorDetail::key` compiles and shows the raw key on screen only when that failure
/// actually happens, the same hole as `message_key` above.
#[test]
fn every_error_detail_key_written_in_the_source_exists_in_every_catalog() {
    let mut keys = BTreeSet::new();
    for path in common::rust_files() {
        // The integration tests hold made-up keys as scanner fixtures.
        if common::rel(&path).starts_with("tests/") {
            continue;
        }
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        keys.extend(detail_keys_in(&source));
    }
    assert!(
        keys.len() >= 20,
        "only {} `error-detail-*` keys were picked up; the extractor is suspected broken",
        keys.len()
    );

    for catalog in CATALOGS {
        let text = std::fs::read_to_string(repo_root().join(catalog))
            .unwrap_or_else(|e| panic!("cannot read {catalog}: {e}"));
        let ids = message_ids(&text);
        let missing: Vec<&String> = keys.iter().filter(|k| !ids.contains(*k)).collect();
        assert!(
            missing.is_empty(),
            "{catalog}: an `error-detail-*` key written in the source is not in the catalog (a raw \
             key would be shown on screen at run time): {missing:#?}"
        );
    }
}

#[test]
fn detail_key_extractor_takes_keys_and_leaves_prefixes() {
    let source = r#"
        const KEY: &str = "error-detail-from-a-const";
        // "error-detail-in-a-comment"
        ErrorDetail::key("error-detail-inline");
        assert!(!message.contains("error-detail-"));
        AppError::Unknown("error-detail-with a space".into());
        ErrorDetail::key(
            "a-key-with-another-prefix",
        );
    "#;
    assert_eq!(
        detail_keys_in(source),
        vec![
            "error-detail-from-a-const".to_string(),
            "error-detail-inline".to_string(),
            "a-key-with-another-prefix".to_string()
        ]
    );
}

#[test]
fn extractor_reads_keys_from_both_arm_shapes() {
    let fixture = r#"
        impl AppError {
            pub fn message_key(&self) -> &'static str {
                match self {
                    AppError::Unresolved(inner) => inner.message_key(),
                    AppError::Plain => "error-plain",
                    AppError::Blocky(_) => {
                        if true { "error-blocky-a" } else { "error-blocky-b" }
                    }
                }
            }
        }
    "#;
    let keys = keys_in_message_key(fixture);
    assert_eq!(
        keys,
        vec!["error-plain", "error-blocky-a", "error-blocky-b"]
    );
}

#[test]
fn extractor_ignores_other_functions() {
    let fixture = r#"
        impl AppError {
            pub fn message_key(&self) -> &'static str { "error-only-this" }
            pub fn other(&self) -> &'static str { "not-a-message-key" }
        }
    "#;
    assert_eq!(keys_in_message_key(fixture), vec!["error-only-this"]);
}
