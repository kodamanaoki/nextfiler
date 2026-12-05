//! Keeps `reqwest::Client` from being assembled anywhere but `http_client`, by writing its name
//! (#1692).
//!
//! # Why hold it down mechanically
//!
//! [`nextfiler::infrastructure::http_client`] was originally an entrance only for "register the
//! crypto provider of rustls (aws-lc-rs) and then create". With #1692 the **retry policy of the connection
//! stage** was put on it, so calling `reqwest::Client::builder()` directly without going through
//! the entrance makes **both the registration of the provider and the retry silently drop out**.
//!
//! What shows up when they drop out looks like "1 in 20 to 30 runs, some HTTP test turns red", and
//! moreover the test that fails changes every time. In the investigation of #1692, just pinning
//! down the cause took over 70 full runs and a stress of 400,000 connections. **Adding a single
//! line brings back the same probability**, so the way of writing is what gets pinned down.
//!
//! # The form of the pin
//!
//! Banning spellings one by one is endless (block `Client::builder()` and there is
//! `ClientBuilder::new()`, block that and there is `<reqwest::Client as Default>::default()`, an
//! alias of `::reqwest::Client`… it can be rewritten without end). **What is decided is "the
//! contexts in which the target type may appear"**.
//!
//! - **`reqwest::Client` / `reqwest::ClientBuilder` are allowed only when written as a type.**
//!   Every form where `::` or `as` follows directly is listed. `::new()`, `::default()` and
//!   `<… as Default>::default()` all fit into this one form. Go through `builder()` /
//!   `new_client()` of [`nextfiler::infrastructure::http_client`], which carries the common
//!   settings (an individual timeout or redirect policy can be added to the returned builder).
//!
//! - **Do not import `reqwest::Client` / `reqwest::ClientBuilder` by name.** A string scan sees
//!   only the spelling of the type name, so it cannot follow once an alias is interposed. And an
//!   alias **can be made in two steps** (`use reqwest::Client;` + `type HttpClient = Client;`,
//!   `use reqwest as http;` + `use http::Client as HttpClient;`), so banning only the declarations
//!   with `as` does not close it. If **bringing it in by name itself** is banned, the material for
//!   an alias is not available in the first place. When you want to write it as a type, just fully
//!   qualify it as `reqwest::Client` (every place does so in fact).
//! - **Do not give the crate itself an alias.** `use reqwest as X;` / `use reqwest::{self as X};` /
//!   `extern crate reqwest as X;`. Each of them becomes the first step of the two steps above.
//!   `extern crate` has no reason to be written in the 2024 edition, so the form itself is banned
//!   (looking only at `use` would be bypassed entirely).
//! - **The RHS of a type alias is judged as "a path that ends in `reqwest::Client`".** The prefix
//!   is endless — `::` / `self::` / via a re-export — so rather than crushing them one by one, the
//!   last 2 segments are what hold it down.
//! - **A binding, function or closure that declares the target type returns what went through the
//!   entrance.** A form in which no spelling of the target type is in the initializer or the body
//!   (`let c: reqwest::Client = Default::default();`,
//!   `fn make() -> reqwest::Client { Default::default() }`) is not caught by counting the spellings
//!   on the creating side. **Taking as the clue that the receiving side declares it**, the content
//!   is made allowlist-based. The judgment for functions and closures is made not on the whole body
//!   but on the **expressions actually returned** (the X of `return X;` and the tail expression).
//!   If it passed whenever there is a `.clone()` somewhere in the body, inserting a single line of
//!   `config.clone()` would get past it.
//!
//! # What is not targeted
//!
//! - **Another type such as `S3Client::new(`.** If what comes right before `Client` is part of an
//!   identifier, it passes as something else. An alias to the `Client` of another crate (`use
//!   crate::foo::Client as DomainClient;`) also passes, since the scan anchors on the reqwest
//!   branch.
//! - **Writing the type fully qualified.** A field or return type such as `http: reqwest::Client`
//!   does not construct and is no material for an alias either, so it passes.
//! - **Tracking the construction itself.** The resolution of "follow the alias and list
//!   `HttpClient::new()`" is not adopted (a string scan cannot follow the import graph, and doing
//!   it correctly requires parsing). If bringing in the material is blocked at the first step, that
//!   spelling cannot exist in the first place, so as a contract it is equivalent.
//! - **Comments and string literals.** `lex` blanks them out, so an example written in an
//!   explanation is not a violation.
//!
//! # What this scan does not guarantee
//!
//! **It cannot guarantee that "no `reqwest::Client` is created outside the common entrance".** What
//! it guarantees is only that "a construction, an aliasing or a type-annotated binding **that
//! writes the target type by name** goes through the entrance". Creation routes that do not show up
//! in a string scan remain.
//!
//! - **Type inference.** If `fn make<T: Default>() -> T { T::default() }` is called as
//!   `make::<reqwest::Client>()` or through inference in the return position, no spelling of the
//!   target type appears on the creating side. Only the form with a type annotation
//!   (`let c: reqwest::Client = make();`) is picked up, by making the initializer allowlist-based.
//! - **Code generated by a macro.** The tokens after expansion do not show up in the scan.
//! - **Indirect creation via a trait.** For example, handing out and calling a
//!   `Box<dyn Fn() -> reqwest::Client>`.
//! - **A body whose returned expression is a block of `if` / `match`.** The scan cannot follow into
//!   each arm, so what it cannot follow is listed as a violation (turn it red rather than let it
//!   slip by green). If it goes through the entrance, writing it with `return` passes.
//!
//! Blocking this far requires a lint with type information (`dylint` or the like). The current aim
//! is to block every form that is "written by accident", not a mechanism to stop a deliberate
//! bypass.

mod common;
use common::{lex, line_of, rel, rust_files};

/// The only exception of the scan. Only here may assemble a `reqwest::Client`.
const OWNER: &str = "src/infrastructure/http_client.rs";

/// The forms of calls that create a `Client`. Picked up whether or not `reqwest::` is prefixed.
///
/// Blocking only `Client::builder()` would still let `ClientBuilder::new()` return the same thing,
/// so **all the spellings that give the same result are lined up**. The `Default` implementation
/// also delegates to `new()`.
const NEEDLES: &[&str] = &[
    "Client::new(",
    "Client::builder(",
    "Client::default(",
    "ClientBuilder::new(",
    "ClientBuilder::default(",
];

/// The types that can no longer be followed by spelling once they are given an alias.
const ALIASABLE: &[&str] = &["Client", "ClientBuilder"];

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `ident` starts at `at` as exactly one identifier (or path).
fn ident_starts_at(s: &str, at: usize, ident: &str) -> bool {
    s[at..].starts_with(ident)
        && s[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ident_char(c))
        && s[at + ident.len()..]
            .chars()
            .next()
            .is_none_or(|c| !is_ident_char(c))
}

/// The position of the `}` that matches the `{` at `s[open]`.
fn matching_brace(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Returns the range of only **the branch hanging off `reqwest::`** in a `use` item.
///
/// `at` is the start position of `reqwest`. If a `{` follows directly, it is the inside of the
/// matching `}`; otherwise it is up to the `,` at the same depth or the end of the branch. This is
/// needed so that a mix of different roots, such as `use {crate::foo::Client as D,
/// reqwest::Method};`, is not dragged in without looking at the path relation.
fn reqwest_branch(item: &str, at: usize) -> Option<(usize, usize)> {
    let mut p = at + "reqwest".len();
    if !item[p..].starts_with("::") {
        return None;
    }
    p += 2;
    p += item[p..].len() - item[p..].trim_start().len();
    if item[p..].starts_with('{') {
        return matching_brace(item, p).map(|close| (p + 1, close));
    }
    let mut depth = 0usize;
    for (i, c) in item[p..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return Some((p, p + i)),
            '}' => depth -= 1,
            ',' if depth == 0 => return Some((p, p + i)),
            _ => {}
        }
    }
    Some((p, item.len()))
}

/// The RHS of a `type` item (from `=` to `;`). The `=` takes only the first outer one, avoiding the
/// ones inside generic arguments (`<T = u8>`, `<Item = u8>`) and `->`.
fn type_alias_rhs(item: &str) -> Option<&str> {
    let mut angle = 0usize;
    let bytes: Vec<char> = item.chars().collect();
    let mut byte_at = 0usize;
    for (idx, c) in bytes.iter().enumerate() {
        match c {
            '<' => angle += 1,
            '>' => {
                // The `>` of `->` is not the closing of a generic
                if idx == 0 || bytes[idx - 1] != '-' {
                    angle = angle.saturating_sub(1);
                }
            }
            '=' if angle == 0 => {
                let prev = if idx == 0 { ' ' } else { bytes[idx - 1] };
                let next = *bytes.get(idx + 1).unwrap_or(&' ');
                if !matches!(prev, '!' | '<' | '>' | '=') && !matches!(next, '=' | '>') {
                    return Some(&item[byte_at + c.len_utf8()..]);
                }
            }
            _ => {}
        }
        byte_at += c.len_utf8();
    }
    None
}

/// Whether the RHS is the target type **as a whole**. Strips parentheses and whitespace and looks
/// at the **last 2 segments**.
///
/// The prefix is not crushed one by one (`::reqwest::Client`, `self::reqwest::Client`,
/// `crate::x::reqwest::Client` via a re-export — the ways of writing can grow without end). It is
/// held down at once with the form "a path that ends in `reqwest::Client`".
///
/// A wrapped form such as `Option<reqwest::Client>` is not targeted. It cannot be constructed with
/// `X::new()` through an alias, and it is consistent with the policy of allowing a fully qualified
/// type description.
fn rhs_is_constructor_type(rhs: &str) -> bool {
    let mut s: String = rhs.chars().filter(|c| !c.is_whitespace()).collect();
    while s.starts_with('(') && s.ends_with(')') {
        s = s[1..s.len() - 1].to_string();
    }
    ALIASABLE.iter().any(|name| {
        let path = format!("reqwest::{name}");
        s == path || s.ends_with(&format!("::{path}"))
    })
}

/// The positions where the target type is **used to construct or to qualify**.
///
/// Merely writing the name as a type (`client: reqwest::Client,`) passes, and only the forms where
/// `::` or `as` follows directly are listed. This saves adding spellings one by one —
/// `reqwest::Client::new()`, `reqwest::Client::default()` and `<reqwest::Client as
/// Default>::default()` all fit into the one form "`::` or `as` right after `reqwest::Client`".
fn qualified_constructor_paths(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for name in ALIASABLE {
        let path = format!("reqwest::{name}");
        let mut from = 0usize;
        while let Some(hit) = masked[from..].find(&path) {
            let at = from + hit;
            from = at + path.len();
            if !ident_starts_at(masked, at, &path) {
                continue;
            }
            let tail = masked[at + path.len()..].trim_start();
            if tail.starts_with("::") || tail.starts_with("as ") || tail.starts_with("as\n") {
                out.push(at);
            }
        }
    }
    out.sort_unstable();
    out
}

/// The positions of bindings type-annotated with the target type that **do not go through the
/// common entrance**.
///
/// For `let client: reqwest::Client = Default::default();`, what follows the target type is `=`, so
/// it gets past [`qualified_constructor_paths`], and there is no spelling of the target type on the
/// initializer side. Counting spellings here too is endless — `<_ as Default>::default()`, a
/// generic factory… — so **the initializer side is made allowlist-based**: a binding that declares
/// the target type must go through `http_client::`.
fn annotated_bindings_bypassing_the_entry(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for name in ALIASABLE {
        let path = format!("reqwest::{name}");
        let mut from = 0usize;
        while let Some(hit) = masked[from..].find(&path) {
            let at = from + hit;
            from = at + path.len();
            if !ident_starts_at(masked, at, &path) {
                continue;
            }
            let tail = masked[at + path.len()..].trim_start();
            let Some(init) = tail.strip_prefix('=') else {
                continue;
            };
            // `==` is not a type annotation
            if init.starts_with('=') {
                continue;
            }
            let init = &init[..init.find(';').unwrap_or(init.len())];
            if !init.contains("http_client::") {
                out.push(at);
            }
        }
    }
    out.sort_unstable();
    out
}

/// Extracts the candidates for "returned expressions" from the body: the X of `return X;` and the
/// tail expression.
///
/// `;` is counted only outside the nesting (a `;` inside `{}` / `()` / `[]` is not a separator of
/// the body).
fn returned_expressions(body: &str) -> Vec<&str> {
    let mut out = Vec::new();

    // `return X;`
    let mut from = 0usize;
    while let Some(hit) = body[from..].find("return") {
        let at = from + hit;
        from = at + "return".len();
        if !ident_starts_at(body, at, "return") {
            continue;
        }
        let rest = &body[at + "return".len()..];
        let end = rest.find(';').unwrap_or(rest.len());
        out.push(rest[..end].trim());
    }

    // The tail expression (after the separator of the last outer statement). The separator includes
    // not only `;` but also a **`}` closed at depth 0** — in the form where a tail expression
    // follows an `if x { … }` written as a statement, the `;` is only inside the nesting.
    let mut depth = 0usize;
    let mut boundary = None;
    for (i, c) in body.char_indices() {
        match c {
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && c == '}' {
                    boundary = Some(i);
                }
            }
            ';' if depth == 0 => boundary = Some(i),
            _ => {}
        }
    }
    let tail = match boundary {
        Some(i) => body[i + 1..].trim(),
        None => body.trim(),
    };
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// Whether the returned expression goes through the common entrance (a clone of an existing client
/// is also fine).
///
/// **A block expression (`if` / `match` / `{ … }`) is uniformly false.** If one with a `{` inside
/// were allowed by `contains("http_client::")`, a form like
/// `if x { http_client::new_client() } else { Default::default() }`, where **only one arm goes
/// through the entrance**, would pass. If the policy is not to follow each arm, a form that cannot
/// be followed is not treated as an allowed expression.
fn expression_uses_the_entry(expr: &str) -> bool {
    let e = expr.trim();
    if e.contains('{') {
        return false;
    }
    e.contains("http_client::") || e.ends_with(".clone()")
}

/// The positions of functions and closures that write the target type as the return type whose body
/// **does not go through the common entrance**.
///
/// For `fn make() -> reqwest::Client { Default::default() }`, what follows the target type is `{`,
/// so it gets past [`qualified_constructor_paths`], and since the body has no spelling of the
/// target type, [`annotated_bindings_bypassing_the_entry`] does not catch it either. On the same
/// thinking as for bindings, **the body side is made allowlist-based**. `|| -> reqwest::Client { …
/// }` is included too, since the form of `->` is the same.
///
/// The judgment is tied not to the whole body but to the **expressions actually returned**. If it
/// passed whenever there is a `.clone()` somewhere in the body, `let _copy = config.clone();
/// Default::default()` would get through (it merely clones a config value, and what it returns is a
/// new Client). The returned expressions are taken as the X of `return X;` and the tail expression,
/// and every one of them is required to go through `http_client::` or to be a clone of an existing
/// one.
///
/// If the tail expression is a block such as `if` / `match`, this scan cannot follow each arm
/// inside. **What cannot be followed is listed** (rather than let it slip by green, the choice is
/// to turn it red and have a person look).
fn return_types_bypassing_the_entry(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for name in ALIASABLE {
        let path = format!("reqwest::{name}");
        let mut from = 0usize;
        while let Some(hit) = masked[from..].find(&path) {
            let at = from + hit;
            from = at + path.len();
            if !ident_starts_at(masked, at, &path) {
                continue;
            }
            // Look only at the return position (such as inside `Box<reqwest::Client>` is out of
            // scope).
            if !masked[..at].trim_end().ends_with("->") {
                continue;
            }
            let rest = &masked[at + path.len()..];
            let Some(brace) = rest.find('{') else {
                continue;
            };
            // If a `;` comes first, it is only a signature with no body.
            if rest.find(';').is_some_and(|semi| semi < brace) {
                continue;
            }
            let open = at + path.len() + brace;
            let Some(close) = matching_brace(masked, open) else {
                continue;
            };
            let body = &masked[open + 1..close];
            let returned = returned_expressions(body);
            if returned.is_empty() || !returned.iter().all(|e| expression_uses_the_entry(e)) {
                out.push(at);
            }
        }
    }
    out.sort_unstable();
    out
}

/// The positions of `extern crate reqwest …;`. With `as` it becomes an alias of the crate itself,
/// and can bypass entirely a scan that looks only at `use`. It has no reason to be written in the
/// 2024 edition, so the form itself is banned.
fn extern_crate_reqwest(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(hit) = masked[from..].find("extern") {
        let at = from + hit;
        from = at + "extern".len();
        if !ident_starts_at(masked, at, "extern") {
            continue;
        }
        let rest = masked[at + "extern".len()..].trim_start();
        let Some(rest) = rest.strip_prefix("crate") else {
            continue;
        };
        if rest.trim_start().starts_with("reqwest") {
            out.push(at);
        }
    }
    out
}

/// The positions of aliases of the form `type X = reqwest::Client;` (returned as the position of
/// `type`).
fn constructor_type_aliases(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(hit) = masked[from..].find("type") {
        let at = from + hit;
        from = at + "type".len();
        if !ident_starts_at(masked, at, "type") {
            continue;
        }
        let end = masked[at..]
            .find(';')
            .map(|i| at + i)
            .unwrap_or(masked.len());
        if let Some(rhs) = type_alias_rhs(&masked[at..end])
            && rhs_is_constructor_type(rhs)
        {
            out.push(at);
        }
    }
    out
}

/// The positions of declarations that bring in the material for construction by name.
///
/// Three are picked up. All of them **anchor on reqwest**, so the `Client` of another crate is not
/// dragged in.
///
/// 1. `Client` / `ClientBuilder` inside a reqwest branch (whether or not there is an `as`)
/// 2. `use reqwest as X;` / `use reqwest::{self as X};` (an alias of the crate itself)
/// 3. `type X = reqwest::Client;` (if `::` follows directly it is a construction, so it is the
///    job of [`client_constructions`])
///
/// A `use` item is taken as one unit up to the `;`, so a brace list wrapped over several lines is
/// also picked up.
fn reqwest_constructor_imports(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();

    let mut from = 0usize;
    while let Some(hit) = masked[from..].find("use") {
        let at = from + hit;
        from = at + 3;
        if !ident_starts_at(masked, at, "use") {
            continue;
        }
        let end = masked[at..]
            .find(';')
            .map(|i| at + i)
            .unwrap_or(masked.len());
        let item = &masked[at..end];

        let mut scan = 0usize;
        while let Some(hit) = item[scan..].find("reqwest") {
            let root = scan + hit;
            scan = root + "reqwest".len();
            if !ident_starts_at(item, root, "reqwest") {
                continue;
            }
            // `use reqwest as http;` — an alias of the crate itself
            if item[root + "reqwest".len()..]
                .trim_start()
                .starts_with("as ")
            {
                out.push(at + root);
                continue;
            }
            let Some((start, stop)) = reqwest_branch(item, root) else {
                continue;
            };
            let branch = &item[start..stop];
            // `use reqwest::{self as http};` is also an alias of the crate itself
            for name in ALIASABLE.iter().chain(std::iter::once(&"self")) {
                for i in 0..branch.len() {
                    if !ident_starts_at(branch, i, name) {
                        continue;
                    }
                    // `self` becomes material only when it is given an alias (`use
                    // reqwest::{self, Method}` does not add a spelling of reqwest). The types are
                    // material from the moment they are imported.
                    if *name == "self" && !branch[i + name.len()..].trim_start().starts_with("as ")
                    {
                        continue;
                    }
                    out.push(at + start + i);
                }
            }
        }
    }

    // `type X = reqwest::Client;` (an alias of the type itself, not a construction)
    out.extend(constructor_type_aliases(masked));
    out.extend(extern_crate_reqwest(masked));

    out.sort_unstable();
    out.dedup();
    out
}

/// Enumerates the violation positions from `masked`. If what comes right before `Client` is part of
/// an identifier, it is regarded as a different type.
fn client_constructions(masked: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for needle in NEEDLES {
        let mut from = 0usize;
        while let Some(hit) = masked[from..].find(needle) {
            let at = from + hit;
            let preceded_by_ident = masked[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
            if !preceded_by_ident {
                out.push(at);
            }
            from = at + needle.len();
        }
    }
    out.sort_unstable();
    out
}

/// A construction, an aliasing or a type-annotated binding **that writes the target type by name**
/// goes through the common entrance.
///
/// Creation that does not appear by name (type inference, macros, via a trait) is not guaranteed.
/// See "What this scan does not guarantee" in the module documentation.
#[test]
fn named_reqwest_client_construction_goes_through_http_client() {
    let mut violations = Vec::new();
    let mut owner_seen = false;
    for path in rust_files() {
        let relative = rel(&path);
        let src = std::fs::read_to_string(&path).expect("cannot read the Rust source");
        let masked = lex(&src).masked;
        let mut built = client_constructions(&masked);
        built.extend(qualified_constructor_paths(&masked));
        built.extend(annotated_bindings_bypassing_the_entry(&masked));
        built.extend(return_types_bypassing_the_entry(&masked));
        built.sort_unstable();
        built.dedup();
        if relative == OWNER {
            owner_seen = !built.is_empty();
            continue;
        }
        for at in built {
            violations.push(format!(
                "{}:{} — constructed directly",
                relative,
                line_of(&src, at)
            ));
        }
        for at in reqwest_constructor_imports(&masked) {
            violations.push(format!(
                "{}:{} — imported by name",
                relative,
                line_of(&src, at)
            ));
        }
    }
    // The side named as the exception really does assemble. If this becomes empty through a move or
    // a rename, the scan keeps printing "zero violations" while guarding nothing.
    assert!(
        owner_seen,
        "{OWNER} does not assemble a `reqwest::Client`. The premise of the scan is broken"
    );
    assert!(
        violations.is_empty(),
        "`reqwest::Client` is written by name and assembled outside the common entrance, or its \
         material is brought in (the registration of the crypto provider and the retry of the \
         connection drop out). Go through `infrastructure::http_client::builder()`. If you only \
         want to write it as a type, fully qualify it as `reqwest::Client` (for the range the scan \
         guarantees, see \"What this scan does not guarantee\" in the module documentation):\n  {}",
        violations.join("\n  ")
    );
}

/// A pinning test of the import scan. It holds down **both the forms it lists and the forms it
/// passes**.
#[test]
fn the_scan_rejects_named_imports_of_the_reqwest_constructor_types() {
    for bad in [
        // With an alias
        "use reqwest::Client as HttpClient;",
        "use reqwest::ClientBuilder as B;",
        "use reqwest::{Client as HttpClient, Method};",
        "use reqwest::{\n    Client as HttpClient,\n    Method,\n};",
        // Even without an alias it is listed, since it "brings in the material by name". If this
        // passed, it could be bypassed in the 2 steps of `type HttpClient = Client;`.
        "use reqwest::Client;",
        "use reqwest::{Client, Method};",
        "use reqwest::ClientBuilder;",
        "use reqwest::blocking::Client;",
        // An alias of the crate itself. It becomes the first step of `use http::Client as
        // HttpClient;`.
        "use reqwest as http;",
        "use reqwest::{self as http};",
        "extern crate reqwest as http;",
        "extern crate reqwest;",
        // Type aliases. Looking only at what follows the `=` can be evaded just by changing the
        // notation with an absolute path or parentheses.
        "type HttpClient = reqwest::Client;",
        "type B = reqwest::ClientBuilder;",
        "type HttpClient = ::reqwest::Client;",
        "type HttpClient = (reqwest::Client);",
        "type B = ((::reqwest::ClientBuilder));",
        "type HttpClient =\n    reqwest::Client;",
        "pub type HttpClient = ::reqwest::Client;",
        // Via the binding that `use reqwest::{self, Method};` makes. The prefix is not crushed one
        // by one but held down with "a path that ends in `reqwest::Client`".
        "type HttpClient = self::reqwest::Client;",
        "type HttpClient = crate::re::reqwest::ClientBuilder;",
        // Even mixed with another root, it is listed if it is a reqwest branch
        "use {crate::foo::Bar, reqwest::Client as HttpClient};",
        // Also listed inside a nested branch
        "use reqwest::{header::HeaderMap, Client as HttpClient};",
    ] {
        assert!(
            !reqwest_constructor_imports(&lex(bad).masked).is_empty(),
            "missed an import that should be listed: {bad}"
        );
    }

    for good in [
        // Imports that are no material for construction
        "use reqwest::{Method, RequestBuilder, StatusCode};",
        "use reqwest::Method as M;",
        "use reqwest::{self, Method};",
        "use reqwest::header::HeaderMap;",
        // Merely written as a fully qualified type (no construction)
        "pub struct S3Client {\n    http: reqwest::Client,\n}",
        "fn b() -> reqwest::ClientBuilder { http_client::builder() }",
        // Construction is the job of client_constructions. The import scan does not list it.
        "let c = reqwest::Client::new();",
        // Another crate, another type
        "use crate::infrastructure::webdav_filesystem::client::WebDavClient as Dav;",
        "use {crate::foo::Client as DomainClient, reqwest::Method};",
        "use {reqwest::Method, crate::foo::ClientBuilder as DomainBuilder};",
        "type Dav = crate::infrastructure::webdav_filesystem::client::WebDavClient;",
        // A wrapped form cannot be constructed through an alias (`MaybeClient::new()` does not
        // create a Client)
        "type MaybeClient = Option<reqwest::Client>;",
        "type Pair = (reqwest::Client, reqwest::Method);",
        "type R = std::result::Result<reqwest::Response, AppError>;",
        // The cutting out of the RHS is not mistaken even with a generic default or `->`
        "type Boxed<T = u8> = Box<dyn Iterator<Item = T>>;",
        "type F = fn(u8) -> reqwest::Method;",
        // A different module that merely has reqwest in its name
        "use crate::reqwest_helpers::Client as C;",
    ] {
        assert!(
            reqwest_constructor_imports(&lex(good).masked).is_empty(),
            "a form that should pass was listed as a violation: {good}"
        );
    }
}

/// Some part of the scan must catch the **two-step bypass** raised in the review (#1692 / PR#1702).
///
/// The point is to catch it at the first step (bringing in the material). Looking only at the
/// spelling of the construction, `HttpClient::new()` would pass because what comes right before
/// `Client` is an identifier.
#[test]
fn the_scan_closes_two_step_aliases() {
    for bypass in [
        "use reqwest::Client;\ntype HttpClient = Client;\nlet c = HttpClient::new();",
        "use reqwest as http;\nuse http::Client as HttpClient;\nlet c = HttpClient::new();",
        // A form that makes the material with a type alias alone, without an import
        "type HttpClient = ::reqwest::Client;\nlet c = HttpClient::new();",
        "type HttpClient = (reqwest::Client);\nlet c = HttpClient::new();",
        // A form via the binding that `use reqwest::{self, Method};` makes
        "use reqwest::{self, Method};\ntype HttpClient = self::reqwest::Client;\nlet c = HttpClient::new();",
        // A crate alias that does not go through `use`
        "extern crate reqwest as http;\nuse http::Client as HttpClient;\nlet c = HttpClient::new();",
    ] {
        let masked = lex(bypass).masked;
        assert!(
            !reqwest_constructor_imports(&masked).is_empty(),
            "missed the first of the two steps: {bypass}"
        );
    }
}

/// A pinning test of the scan itself. It holds down **both the forms it lists and the forms it
/// passes** — with only the listing side, it would stay green even if the judgment were made
/// "always empty".
#[test]
fn the_scan_distinguishes_client_construction_from_look_alikes() {
    for bad in [
        "let c = reqwest::Client::new();",
        "let c = reqwest::Client::builder().build();",
        "use reqwest::Client;\nlet c = Client::builder().build();",
        // Spellings that return the same thing as `Client::builder()`
        "let c = reqwest::ClientBuilder::new().build();",
        "let c = reqwest::ClientBuilder::default().build();",
        "let c = reqwest::Client::default();",
        // Qualified paths. Picked up not by adding spellings but by "`::` or `as` right after".
        "let c = <reqwest::Client as Default>::default();",
        "let c = <reqwest::ClientBuilder as Default>::default().build();",
        // Forms that rely on the type annotation alone and show no spelling of the target type in
        // the initializer.
        "let client: reqwest::Client = Default::default();",
        "let b: reqwest::ClientBuilder = Default::default();",
        "let client: reqwest::Client = make();",
        "static C: reqwest::Client = Default::default();",
        // Forms that declare it with the return type and show no spelling of the target type in the
        // body.
        "fn make() -> reqwest::Client { Default::default() }",
        "fn make() -> reqwest::ClientBuilder { Default::default() }",
        "let f = || -> reqwest::Client { Default::default() };",
        // It does not pass just because a `.clone()` / `http_client::` is somewhere in the body.
        // What is returned is a new Client, and what is cloned is a config value.
        "fn make(config: &Config) -> reqwest::Client {\n    let _copy = config.clone();\n    Default::default()\n}",
        "fn make() -> reqwest::Client {\n    let _warm = http_client::new_client();\n    Default::default()\n}",
        // The side returned with `return` is looked at too
        "fn make() -> reqwest::Client {\n    if x {\n        return Default::default();\n    }\n    http_client::new_client()\n}",
        // A block expression of `if` / `match` at the tail. A form where only one arm goes through
        // the entrance is not passed.
        "fn make(u: bool) -> reqwest::Client {\n    if u {\n        http_client::new_client()\n    } else {\n        Default::default()\n    }\n}",
        "fn make(u: bool) -> reqwest::Client {\n    return if u {\n        http_client::new_client()\n    } else {\n        Default::default()\n    };\n}",
        "fn make(u: u8) -> reqwest::Client {\n    match u {\n        0 => http_client::new_client(),\n        _ => Default::default(),\n    }\n}",
    ] {
        let masked = lex(bad).masked;
        let mut hits = client_constructions(&masked);
        hits.extend(qualified_constructor_paths(&masked));
        hits.extend(annotated_bindings_bypassing_the_entry(&masked));
        hits.extend(return_types_bypassing_the_entry(&masked));
        assert!(
            !hits.is_empty(),
            "missed a form that should be listed: {bad}"
        );
    }

    for good in [
        // Merely writing the name as a type. All existing code is in this form.
        "pub struct S { client: reqwest::Client }",
        "fn f(client: &reqwest::Client) {}",
        // Even with a type annotation or a return type, it passes if it goes through the common
        // entrance (the form of the existing helpers).
        "fn b() -> reqwest::ClientBuilder { http_client::builder() }",
        "fn client() -> reqwest::Client {\n    crate::infrastructure::http_client::new_client()\n}",
        "let c: reqwest::Client = http_client::new_client();",
        "let b: reqwest::ClientBuilder = http_client::builder().timeout(t);",
        // A body that merely hands out an existing client again
        "fn share(&self) -> reqwest::Client { self.http.clone() }",
        // Even with other processing before it, it passes if the returned expression goes through
        // the entrance
        "fn client() -> reqwest::Client {\n    let _ = warm_up();\n    http_client::new_client()\n}",
        "fn client() -> reqwest::Client {\n    if x {\n        return http_client::new_client();\n    }\n    self.http.clone()\n}",
        // A signature with no body
        "trait T {\n    fn client(&self) -> reqwest::Client;\n}",
    ] {
        let masked = lex(good).masked;
        let mut hits = qualified_constructor_paths(&masked);
        hits.extend(annotated_bindings_bypassing_the_entry(&masked));
        hits.extend(return_types_bypassing_the_entry(&masked));
        assert!(
            hits.is_empty(),
            "a form that should pass was listed: {good}"
        );
    }

    for good in [
        // A form that goes through the entrance
        "let c = http_client::new_client();",
        "let c = http_client::builder().build();",
        // Another type. What comes right before `Client` is part of an identifier.
        "let c = S3Client::new(endpoint, credentials);",
        "let c = WebDavClient::builder();",
        "let c = GraphClientBuilder::new();",
        // An example written in a comment as an explanation (`lex` blanks it out)
        "// do not call reqwest::Client::new() directly",
        "let msg = \"reqwest::Client::builder()\";",
    ] {
        assert!(
            client_constructions(&lex(good).masked).is_empty(),
            "a form that should pass was listed as a violation: {good}"
        );
    }
}
