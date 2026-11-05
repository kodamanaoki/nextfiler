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

/// The variables each message of an ftl uses (from the `fluent-syntax` AST, so spacing, line breaks
/// and the branches of a selector all count).
fn message_variables(source: &str) -> std::collections::BTreeMap<String, BTreeSet<String>> {
    use fluent_syntax::ast;

    fn in_pattern(pattern: &ast::Pattern<&str>, out: &mut BTreeSet<String>) {
        for element in &pattern.elements {
            if let ast::PatternElement::Placeable { expression } = element {
                in_expression(expression, out);
            }
        }
    }

    fn in_inline(inline: &ast::InlineExpression<&str>, out: &mut BTreeSet<String>) {
        match inline {
            ast::InlineExpression::VariableReference { id } => {
                out.insert(id.name.to_string());
            }
            ast::InlineExpression::Placeable { expression } => in_expression(expression, out),
            _ => {}
        }
    }

    fn in_expression(expression: &ast::Expression<&str>, out: &mut BTreeSet<String>) {
        match expression {
            ast::Expression::Inline(inline) => in_inline(inline, out),
            ast::Expression::Select { selector, variants } => {
                in_inline(selector, out);
                for variant in variants {
                    in_pattern(&variant.value, out);
                }
            }
        }
    }

    let resource =
        fluent_syntax::parser::parse(source).unwrap_or_else(|(resource, _errors)| resource);
    resource
        .body
        .iter()
        .filter_map(|entry| match entry {
            ast::Entry::Message(message) => {
                let mut variables = BTreeSet::new();
                if let Some(value) = &message.value {
                    in_pattern(value, &mut variables);
                }
                Some((message.id.name.to_string(), variables))
            }
            _ => None,
        })
        .collect()
}

/// `(key, argument names)` of each `ErrorDetail::key` / `key_with` / `with_diagnostic` of a source,
/// outside `#[cfg(test)]`. A `key_with` whose arguments are not a `vec![…]` written at the call is
/// left out, as is a call inside another macro: `syn` does not see into those.
fn detail_constructions(source: &str) -> Vec<(String, BTreeSet<String>)> {
    use syn::punctuated::Punctuated;
    use syn::visit::Visit;

    fn is_test_only(attrs: &[syn::Attribute]) -> bool {
        attrs.iter().any(|attr| match &attr.meta {
            syn::Meta::List(list) if list.path.is_ident("cfg") => {
                let tokens = list.tokens.to_string();
                tokens.starts_with("test") || tokens.starts_with("all (test")
            }
            _ => false,
        })
    }

    fn string_of(expr: &syn::Expr) -> Option<String> {
        match expr {
            syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) => Some(s.value()),
            _ => None,
        }
    }

    fn names_in_vec(expr: &syn::Expr) -> Option<BTreeSet<String>> {
        let syn::Expr::Macro(mac) = expr else {
            return None;
        };
        if !mac.mac.path.is_ident("vec") {
            return None;
        }
        let items = mac
            .mac
            .parse_body_with(Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated)
            .ok()?;
        items
            .iter()
            .map(|item| match item {
                syn::Expr::Tuple(tuple) => tuple.elems.first().and_then(string_of),
                _ => None,
            })
            .collect()
    }

    struct Calls(Vec<(String, BTreeSet<String>)>);
    impl<'ast> Visit<'ast> for Calls {
        fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
            if !is_test_only(&node.attrs) {
                syn::visit::visit_item_mod(self, node);
            }
        }
        fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
            if !is_test_only(&node.attrs) {
                syn::visit::visit_item_fn(self, node);
            }
        }
        fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
            syn::visit::visit_expr_call(self, node);
            let syn::Expr::Path(func) = &*node.func else {
                return;
            };
            let names: Vec<String> = func
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect();
            let [.., ty, constructor] = names.as_slice() else {
                return;
            };
            if ty != "ErrorDetail" {
                return;
            }
            let Some(key) = node.args.first().and_then(string_of) else {
                return;
            };
            let args = match constructor.as_str() {
                "key" => Some(BTreeSet::new()),
                "with_diagnostic" => Some(BTreeSet::from(["detail".to_string()])),
                "key_with" => node.args.iter().nth(1).and_then(names_in_vec),
                _ => None,
            };
            if let Some(args) = args {
                self.0.push((key, args));
            }
        }
    }

    let file = syn::parse_file(source).expect("a source file should parse as Rust");
    let mut calls = Calls(Vec::new());
    calls.visit_file(&file);
    calls.0
}

/// A misnamed argument compiles too, and shows `{$detail}` on screen only when that failure
/// actually happens (#2974).
#[test]
fn every_error_detail_construction_passes_the_arguments_its_text_uses() {
    let mut constructions = Vec::new();
    for path in common::rust_files() {
        let rel = common::rel(&path);
        if common::is_test_path(&rel) {
            continue;
        }
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        for (key, args) in detail_constructions(&source) {
            constructions.push((rel.clone(), key, args));
        }
    }
    assert!(
        constructions.len() >= 200,
        "only {} constructions were picked up; the extractor is suspected broken",
        constructions.len()
    );

    for catalog in CATALOGS {
        let text = std::fs::read_to_string(repo_root().join(catalog))
            .unwrap_or_else(|e| panic!("cannot read {catalog}: {e}"));
        let variables = message_variables(&text);
        for (rel, key, args) in &constructions {
            let Some(used) = variables.get(key) else {
                continue;
            };
            assert_eq!(
                used, args,
                "{catalog}: `{key}` uses these variables, but {rel} passes the other set"
            );
        }
    }
}

#[test]
fn the_construction_extractor_reads_each_constructor_and_skips_tests() {
    let source = r#"
        fn real() {
            ErrorDetail::key("a-b");
            ErrorDetail::with_diagnostic("c-d", token);
            ErrorDetail::key_with("e-f", vec![("name", x), ("path", y)]);
            ErrorDetail::key_with("g-h", args);
        }
        #[cfg(test)]
        mod tests {
            fn fixture() { ErrorDetail::key("i-j"); }
        }
        #[cfg(all(test, windows))]
        fn fixture() { ErrorDetail::key("k-l"); }
    "#;
    let set = |names: &[&str]| -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    };
    assert_eq!(
        detail_constructions(source),
        vec![
            ("a-b".to_string(), set(&[])),
            ("c-d".to_string(), set(&["detail"])),
            ("e-f".to_string(), set(&["name", "path"])),
        ]
    );
}

#[test]
fn variables_are_read_from_every_shape_of_a_message() {
    let source = "plain = Cannot {$name} ({ $detail })\n\
                  several = first { $a }\n    second { $b }\n\
                  selector = { $count ->\n    [one] one { $x }\n   *[other] { $y }\n  }\n";
    let variables = message_variables(source);
    let set = |names: &[&str]| -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    };
    assert_eq!(variables["plain"], set(&["detail", "name"]));
    assert_eq!(variables["several"], set(&["a", "b"]));
    assert_eq!(variables["selector"], set(&["count", "x", "y"]));
}
