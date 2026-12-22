//! Pins that the cloud file systems turn a `reqwest::Error` into text only through
//! `http_client::error_text`, which drops the URL of the request (#3486).
//!
//! The `Display` of `reqwest::Error` ends with ` for url (…)`, and some of those URLs need no
//! sign-in (upload sessions, signed download links). The text of an error reaches the screen and
//! the operation log. There are more than a hundred such conversions, each a one-line closure, and
//! a new one written as `e.to_string()` compiles and passes every other test.
//!
//! # What is checked, in the production code under `src/infrastructure`
//!
//! 1. The argument of `map_err` / `unwrap_or_else` directly after a request (`.send()`, `.json()`,
//!    `.text()`, `.bytes()` or `.chunk()`, awaited) names one of [`CLEANERS`].
//! 2. A `match` arm that binds an error (`Err(e)`) and builds a message from it (see
//!    [`WRAPPERS`]) names one too. This is the form of the retry loops, where the request and the
//!    arm are apart, so it is looked for only in the files that name `reqwest`.
//! 3. A function called `map_reqwest_error` names `error_text` or `without_url`.
//!
//! A new file system is covered without being listed. A string scan cannot follow a result that is
//! stored in a variable and converted with `map_err` later.
//!
//! # What is not targeted
//!
//! [`EXEMPT`]: these were left out of #3486 (a proposal for the clouds and Seafile only).

use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

const SRC_DIR: &str = "src/infrastructure";

const EXEMPT: &[&str] = &[
    "src/infrastructure/auth/",
    "src/infrastructure/github_release_source.rs",
    "src/infrastructure/s3_filesystem/",
    "src/infrastructure/webdav_filesystem/",
];

const CLEANERS: &[&str] = &["error_text", "map_reqwest_error"];

/// What an `Err(e)` arm calls when it turns `e` into an error of ours: `io::Error::other(…)`, and
/// `to_string` / `format!` for the payload of an `AppError`.
const WRAPPERS: &[&str] = &["other", "to_string", "format"];

/// Calls whose `Err` is not an HTTP error when a `match` is made directly on them: building a Tokio
/// runtime, and receiving from a channel.
const NOT_REQUESTS: &[&str] = &["build", "recv"];

const REQUEST_METHODS: &[&str] = &["send", "json", "text", "bytes", "chunk"];

/// **Fails when**: an HTTP error of a cloud file system is formatted without `error_text`.
#[test]
fn cloud_http_errors_are_formatted_without_their_url() {
    let mut checked = 0;
    let mut violations = Vec::new();
    for path in rust_sources(Path::new(SRC_DIR)) {
        let file = path.display().to_string().replace('\\', "/");
        if EXEMPT.iter().any(|exempt| file.starts_with(exempt)) {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {file}: {e}"));
        let scan = scan(&text, &file);
        checked += scan.checked;
        violations.extend(scan.violations);
    }
    assert!(
        checked > 100,
        "only {checked} conversions were found. The scan is broken"
    );
    assert!(
        violations.is_empty(),
        "these HTTP errors reach a message with the URL of the request, which can be a \
         pre-authorized link. Use `http_client::error_text(&e)`:\n{}",
        violations.join("\n")
    );
}

/// Positive control: each form is found, and the clean ones pass.
#[test]
fn the_scan_finds_each_form() {
    const SAMPLE: &str = r#"
        async fn to_string() { r.send().await.map_err(|e| E::A(e.to_string().into()))?; }
        async fn point_free() { r.send().await.map_err(io::Error::other)?; }
        async fn fallback() { r.text().await.unwrap_or_else(|e| format!("({e})")); }
        async fn generic() { r.json::<T>().await.map_err(|e| failed(format!("{e}")))?; }
        async fn arm() { match resp { Err(e) => Err(io::Error::other(e)), Ok(r) => Ok(()) } }
        async fn nested_arm() { match x { Ok(Err(e)) => Err(Error::other(format!("{e}"))), _ => a } }
        async fn app_error_arm() { match r { Err(e) => Err(E::A(e.to_string().into())), _ => a } }
        async fn format_arm() { match r { Err(e) => Err(E::A(format!("x: {e}"))), _ => a } }
        fn map_reqwest_error(e: reqwest::Error) -> E { E::A(e.to_string()) }
        impl P { fn map_reqwest_error(e: reqwest::Error) -> E { E::A(e.to_string()) } }

        async fn clean() { r.send().await.map_err(|e| E::A(error_text(&e).into()))?; }
        async fn mapped() { r.send().await.map_err(|e| map_reqwest_error(e, "x"))?; }
        async fn clean_arm() { match r { Err(e) => Err(io::Error::other(error_text(&e))), _ => a } }
        async fn defaulted() { r.text().await.unwrap_or_default(); }
        fn runtime() { match b.build() { Err(e) => Err(E::A(format!("{e}"))), _ => a } }
        fn not_a_request() { block_on(x).map_err(io::Error::other)?; }

        #[cfg(test)]
        mod tests { async fn t() { r.send().await.map_err(|e| e.to_string())?; } }
    "#;
    let scan = scan(SAMPLE, "sample.rs");
    let found: Vec<&str> = scan
        .violations
        .iter()
        .map(|v| v.rsplit(' ').next().unwrap())
        .collect();
    assert_eq!(
        found,
        [
            "to_string",
            "point_free",
            "fallback",
            "generic",
            "arm",
            "nested_arm",
            "app_error_arm",
            "format_arm",
            "map_reqwest_error",
            "map_reqwest_error"
        ]
    );
}

#[derive(Default)]
struct Scan {
    file: String,
    /// Whether the file names `reqwest`: elsewhere an `Err(e)` arm holds some other error.
    names_reqwest: bool,
    function: Vec<String>,
    checked: usize,
    /// `file:line in function`.
    violations: Vec<String>,
}

fn scan(text: &str, file: &str) -> Scan {
    let syntax = syn::parse_file(text).unwrap_or_else(|e| panic!("cannot parse {file}: {e}"));
    let mut scan = Scan {
        file: file.to_string(),
        names_reqwest: text.contains("reqwest"),
        ..Scan::default()
    };
    scan.visit_file(&syntax);
    scan
}

/// Looks for one of `names` as an identifier, also inside macros such as `format!`.
struct NameSearch<'a> {
    names: &'a [&'a str],
    found: bool,
}

impl NameSearch<'_> {
    fn look_at(&mut self, ident: &proc_macro2::Ident) {
        self.found |= self.names.iter().any(|name| ident == name);
    }

    fn walk(&mut self, tokens: proc_macro2::TokenStream) {
        for token in tokens {
            match token {
                proc_macro2::TokenTree::Ident(ident) => self.look_at(&ident),
                proc_macro2::TokenTree::Group(group) => self.walk(group.stream()),
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for NameSearch<'_> {
    fn visit_ident(&mut self, ident: &'ast proc_macro2::Ident) {
        self.look_at(ident);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        syn::visit::visit_path(self, &node.path);
        self.walk(node.tokens.clone());
    }
}

fn names_any(names: &[&str], visit: impl FnOnce(&mut NameSearch<'_>)) -> bool {
    let mut search = NameSearch {
        names,
        found: false,
    };
    visit(&mut search);
    search.found
}

/// Whether `expr` is an awaited request call.
fn is_awaited_request(expr: &syn::Expr) -> bool {
    let syn::Expr::Await(awaited) = expr else {
        return false;
    };
    matches!(awaited.base.as_ref(), syn::Expr::MethodCall(call)
        if call.args.is_empty() && REQUEST_METHODS.iter().any(|m| call.method == m))
}

/// Whether `pat` is `Err(e)`, also inside `Ok(…)`.
fn binds_an_error(pat: &syn::Pat) -> bool {
    let syn::Pat::TupleStruct(outer) = pat else {
        return false;
    };
    let Some(inner) = outer.elems.first() else {
        return false;
    };
    if outer.path.is_ident("Err") {
        matches!(inner, syn::Pat::Ident(_))
    } else {
        binds_an_error(inner)
    }
}

impl Scan {
    fn check(&mut self, clean: bool, at: proc_macro2::Span) {
        self.checked += 1;
        if !clean {
            let function = self.function.last().cloned().unwrap_or_default();
            let line = at.start().line;
            self.violations
                .push(format!("{}:{line} in {function}", self.file));
        }
    }

    fn check_mapper(&mut self, sig: &syn::Signature, body: &syn::Block) {
        if sig.ident == "map_reqwest_error" {
            let clean = names_any(&["error_text", "without_url"], |s| s.visit_block(body));
            self.check(clean, sig.ident.span());
        }
    }
}

impl<'ast> Visit<'ast> for Scan {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.function.push(node.sig.ident.to_string());
        self.check_mapper(&node.sig, &node.block);
        syn::visit::visit_item_fn(self, node);
        self.function.pop();
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.function.push(node.sig.ident.to_string());
        self.check_mapper(&node.sig, &node.block);
        syn::visit::visit_impl_item_fn(self, node);
        self.function.pop();
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if !node.attrs.iter().any(is_cfg_test) {
            syn::visit::visit_item_mod(self, node);
        }
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        if (node.method == "map_err" || node.method == "unwrap_or_else")
            && is_awaited_request(&node.receiver)
        {
            let clean = names_any(CLEANERS, |s| node.args.iter().for_each(|a| s.visit_expr(a)));
            self.check(clean, node.method.span());
        }
        syn::visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_match(&mut self, node: &'ast syn::ExprMatch) {
        let local = matches!(node.expr.as_ref(), syn::Expr::MethodCall(call)
            if NOT_REQUESTS.iter().any(|m| call.method == m));
        if self.names_reqwest && !local {
            for arm in &node.arms {
                if binds_an_error(&arm.pat) && names_any(WRAPPERS, |s| s.visit_expr(&arm.body)) {
                    let clean = names_any(CLEANERS, |s| s.visit_expr(&arm.body));
                    self.check(clean, arm.fat_arrow_token.spans[0]);
                }
            }
        }
        syn::visit::visit_expr_match(self, node);
    }
}

fn is_cfg_test(attr: &syn::Attribute) -> bool {
    if !attr.path().is_ident("cfg") {
        return false;
    }
    let mut found = false;
    let _ = attr.parse_nested_meta(|meta| {
        found |= meta.path.is_ident("test");
        Ok(())
    });
    found
}

/// The `.rs` files of production code under `dir`.
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if path.is_dir() {
            if !(name.ends_with("_test") || name.ends_with("_tests")) {
                out.extend(rust_sources(&path));
            }
        } else if path.extension().is_some_and(|e| e == "rs")
            && !(name == "tests.rs" || name.ends_with("_tests.rs") || name.ends_with("_test.rs"))
        {
            out.push(path);
        }
    }
    out
}
