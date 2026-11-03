//! A test that uses `fl!` / `tr` in its body calls `init_i18n()` before it (a sequel to #2652).
//!
//! # Why it is checked by machine
//!
//! An uninitialized `fl!` returns the message key as it is, and `i18n::LOADER` is one per process.
//! `tests/i18n_key_expectation_test.rs` (#1663) lets comparisons between `fl!`s pass on the
//! grounds that "if the expected value is built with `fl!`, both sides are keys when uninitialized
//! and both sides are translated text when initialized". But **the moments at which the two sides
//! are resolved differ**. If a parallel test completes the initialization after the product code
//! has built the wording inside the test and before the expected `fl!` is evaluated, the left side
//! is a key and the right side is translated text, and it fails. Run alone, both sides are keys and
//! match, so it stays green (verifying nothing).
//!
//! In fact
//! `command_handler::tests::lift_contents_confirms_regardless_of_settings_and_submits_a_move`
//! occasionally failed in a full `--lib` run with `left: "confirm-lift-title" right: "引き上げの確認"`.
//! Counting the same shape across the whole of src gave 90 tests (one of which got in through a
//! parallel merge on the very day it was fixed), and merely writing down a convention would let it
//! come back at the same rate, so the way of writing is what gets restricted.
//!
//! # Shape of the restriction
//!
//! In the body of a `#[test]` / `#[tokio::test]` function in `src/` and `tests/`, one of the
//! following must appear **before** the first resolving call (`fl!(`, and `tr(` / `tr_args(`
//! whether qualified or not).
//!
//! - A call of `init_i18n(` (integration tests use `nextfiler::tests::i18n::init_i18n()`; #2656)
//! - A call of a function in the same file that has the initialization in its body (such as the
//!   `setup()` of each module). A function that calls an initialization function is also regarded
//!   as an initialization function, followed transitively (the 2 steps of
//!   `setup_window_state` → `setup_window_state_with_notifier` → `init_i18n` in
//!   `tests/window_state_test.rs`)
//!
//! # Integration tests that take the locale for themselves
//!
//! A file in `tests/` that calls `change_language(` is excluded from the order check. There,
//! starting from uninitialized and switching the language are themselves the object of the check
//! (`i18n_resolved_like_test.rs` looks at the `None → Some` transition), and calling `init_i18n`
//! first would make the check not hold. Instead it requires **exactly one `#[test]`**. Integration
//! tests are separate processes per file, so with one test there is no parallel party even when the
//! language is switched. Adding a second would change, from under it, the language read by a party
//! running in parallel in the same process (as of #2656, all 3 files have one).
//!
//! The body includes nested functions and closures (if a nested function such as `keys_of` that
//! draws the expected value is inside the body, its `tr(` is counted too). Comments and string
//! literals are read masked out (`lex` of `tests/common/mod.rs`). The carving out of functions is a
//! separate system from `tests/common/fn_scan.rs`, which reads only the product code of
//! `src/presentation` (not tests), so it is not shared.
//!
//! # Where this check alone is not enough
//!
//! - **Via a helper outside the body.** A shape where a helper function of the test module calls
//!   `fl!` and the test body only calls it is not seen. The only instance counted at introduction
//!   was one that merely passes the wording in as an input and does not compare it
//!   (`timestamp_target` in `file_ops_properties.rs`).
//! - **A shape that writes the expected value as a literal** (`"引き上げの確認"`). That fails when
//!   run alone, so it is found.
//! - **Matching by name only.** Initialization functions are followed by function name within the
//!   same file, and a different function of the same name (the `setup` of another module) or a
//!   call of `path::name(` is not told apart. Since it follows transitively, a mix-up can occur at
//!   each step of the chain (it falls to the side that lets things through).

mod common;
use common::{lex, line_of, rel, rust_files};

/// The resolving calls. `tr(` / `tr_args(` count with or without `i18n::` (an unqualified call
/// after `use … i18n::tr;` actually exists). A function named `tr` / `tr_args` exists only in
/// i18n.
const RESOLVER_MACRO: &str = "fl!(";
const RESOLVER_FNS: [&str; 2] = ["tr", "tr_args"];

/// The function name of the initialization.
const INIT: &str = "init_i18n";

/// The function name that switches the locale. An integration test file that calls it takes the
/// loader for itself.
const SWITCH: &str = "change_language";

/// The marks of a test attribute. `#[tokio::test(flavor = …)]` is also picked up by prefix match.
const TEST_ATTRS: [&str; 2] = ["#[test]", "#[tokio::test"];

/// One function in the masked source.
struct Func<'a> {
    /// The position of `fn` (in bytes).
    at: usize,
    name: String,
    /// The body (from `{` up to just before the matching `}`).
    body: &'a str,
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Picks up the `fn`s of `masked` in positional order. Declarations only (where a `;` comes
/// before a `{` outside parentheses) are skipped. The `;` of `[u8; 4]` in a signature is inside
/// brackets, so it is not treated as a declaration.
fn functions(masked: &str) -> Vec<Func<'_>> {
    let mut out = Vec::new();
    for (fn_at, _) in masked.match_indices("fn ") {
        // Part of an identifier (such as `async_fn `) is not a function declaration.
        if masked[..fn_at].chars().next_back().is_some_and(is_ident) {
            continue;
        }
        let name: String = masked[fn_at + 3..]
            .trim_start()
            .chars()
            .take_while(|c| is_ident(*c))
            .collect();
        if name.is_empty() {
            // Something like `fn $name()` inside `macro_rules!`. Calls cannot be matched by name.
            continue;
        }
        let mut depth = 0i32;
        let mut open = None;
        for (i, b) in masked.bytes().enumerate().skip(fn_at) {
            match b {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b';' if depth == 0 => break,
                b'{' if depth == 0 => {
                    open = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(open) = open else {
            continue;
        };
        let mut depth = 0usize;
        let mut close = masked.len();
        for (i, b) in masked.bytes().enumerate().skip(open) {
            match b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = i;
                        break;
                    }
                }
                _ => {}
            }
        }
        out.push(Func {
            at: fn_at,
            name,
            body: &masked[open..close],
        });
    }
    out
}

/// The first position in `body` that calls the function `name`. A suffix match of `other_name(`
/// and a method call (`.name(`) are excluded. `path::name(` counts as a function call.
fn first_call(body: &str, name: &str) -> Option<usize> {
    let needle = format!("{name}(");
    body.match_indices(&needle).map(|(at, _)| at).find(|&at| {
        !body[..at]
            .chars()
            .next_back()
            .is_some_and(|c| is_ident(c) || c == '.')
    })
}

/// The first position in the body that resolves wording.
fn first_resolve(body: &str) -> Option<usize> {
    let macro_at = body
        .find(RESOLVER_MACRO)
        .filter(|&at| !body[..at].chars().next_back().is_some_and(is_ident));
    RESOLVER_FNS
        .iter()
        .filter_map(|n| first_call(body, n))
        .chain(macro_at)
        .min()
}

/// The function names regarded as initialization. To `init_i18n`, the functions of the same file
/// that call an initialization function in their body are added until a fixed point (it follows
/// however many steps the helpers are wrapped in).
fn initializers<'a>(funcs: &'a [Func<'a>]) -> Vec<&'a str> {
    let mut names = vec![INIT];
    loop {
        let before = names.len();
        for f in funcs {
            if !names.contains(&f.name.as_str())
                && names.iter().any(|n| first_call(f.body, n).is_some())
            {
                names.push(f.name.as_str());
            }
        }
        if names.len() == before {
            return names;
        }
    }
}

/// The positions within `funcs` of the functions right after a test attribute (ascending, without
/// duplicates; stacking attributes still counts as one).
fn test_indices(masked: &str, funcs: &[Func<'_>]) -> Vec<usize> {
    let mut tests: Vec<usize> = TEST_ATTRS
        .iter()
        .flat_map(|a| masked.match_indices(a).map(|(at, _)| at))
        .filter_map(|at| funcs.iter().position(|f| f.at > at))
        .collect();
    tests.sort_unstable();
    tests.dedup();
    tests
}

/// The `(line number, function name)` of the test functions in `src` that do not initialize
/// before resolving wording.
fn offenders(src: &str) -> Vec<(usize, String)> {
    let masked = lex(src).masked;
    let funcs = functions(&masked);
    let initializers = initializers(&funcs);

    test_indices(&masked, &funcs)
        .into_iter()
        .map(|i| &funcs[i])
        .filter(|f| {
            let Some(resolve) = first_resolve(f.body) else {
                return false;
            };
            let init = initializers
                .iter()
                .filter_map(|n| first_call(f.body, n))
                .min();
            !init.is_some_and(|at| at < resolve)
        })
        .map(|f| (line_of(src, f.at), f.name.clone()))
        .collect()
}

/// For a file that switches the locale (calls `change_language(`), the `(line number, function
/// name)` of its test functions. `None` for a file that does not switch.
fn locale_owner_tests(src: &str) -> Option<Vec<(usize, String)>> {
    let masked = lex(src).masked;
    first_call(&masked, SWITCH)?;
    let funcs = functions(&masked);
    Some(
        test_indices(&masked, &funcs)
            .into_iter()
            .map(|i| (line_of(src, funcs[i].at), funcs[i].name.clone()))
            .collect(),
    )
}

/// The `(repository-relative path, text)` to scan. Lib tests (`src/`) and integration tests
/// (`tests/`).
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
fn tests_that_resolve_messages_initialize_i18n_first() {
    let mut report = Vec::new();
    for (r, text) in scanned_files() {
        if r.starts_with("tests/") && locale_owner_tests(&text).is_some() {
            // A file that takes the locale for itself. The number of tests is checked below.
            continue;
        }
        for (line, name) in offenders(&text) {
            report.push(format!("  {r}:{line} {name}"));
        }
    }
    assert!(
        report.is_empty(),
        "there are tests that use fl! / tr without initializing i18n before it (they fail depending on the execution order):\n{}\n\
         Call `crate::tests::i18n::init_i18n();` at the start of the body (integration tests: \
         `nextfiler::tests::i18n::init_i18n();`).",
        report.join("\n")
    );
}

#[test]
fn a_test_file_that_switches_the_locale_has_a_single_test() {
    let mut owners = 0;
    let mut report = Vec::new();
    for (r, text) in scanned_files() {
        if !r.starts_with("tests/") {
            continue;
        }
        let Some(tests) = locale_owner_tests(&text) else {
            continue;
        };
        owners += 1;
        if tests.len() != 1 {
            let names: Vec<String> = tests
                .iter()
                .map(|(l, n)| format!("{n} (line {l})"))
                .collect();
            report.push(format!(
                "  {r}: {} tests [{}]",
                tests.len(),
                names.join(", ")
            ));
        }
    }
    // The scan is not vacuous (3 files at introduction).
    assert!(
        owners > 0,
        "no integration test that calls change_language was found"
    );
    assert!(
        report.is_empty(),
        "there are integration test files that call change_language and do not have exactly one #[test]:\n{}\n\
         It changes, from under them, the language read by other tests running in parallel in the same process. Merge them into one or split into separate files.",
        report.join("\n")
    );
}

#[test]
fn passes_a_test_that_initializes_through_a_wrapped_helper() {
    // The chain `outer` → `middle` → `inner` → `init_i18n` (the shape of the setup in
    // window_state_test.rs) is let through. The caller is defined first, so stopping after one
    // scan would fail to pick up `outer`. A wrapping of helpers that does not reach the
    // initialization (`plain` → `nothing`) is not let through.
    let src = "fn outer() { middle(); }\nfn middle() { inner(); }\n\
               fn inner() { nextfiler::tests::i18n::init_i18n(); }\n\
               fn plain() { nothing(); }\nfn nothing() {}\n\
               #[test]\nfn a() { outer(); let _ = nextfiler::fl!(\"k\"); }\n\
               #[test]\nfn b() { plain(); let _ = nextfiler::fl!(\"k\"); }\n";
    assert_eq!(offenders(src), vec![(9, "b".to_string())]);
}

#[test]
fn a_file_that_switches_the_locale_lists_its_tests() {
    let one = "#[test]\nfn a() { i18n::change_language(Some(\"en\".into())); }\nfn helper() {}\n";
    assert_eq!(locale_owner_tests(one), Some(vec![(2, "a".to_string())]));
    let two = "#[test]\nfn a() { i18n::change_language(None); }\n\
               #[test]\n#[ignore]\nfn b() {}\n";
    assert_eq!(
        locale_owner_tests(two),
        Some(vec![(2, "a".to_string()), (5, "b".to_string())])
    );
    // A name inside a comment or a string, and a method call, are not regarded as a switch.
    let none = "// change_language(\n#[test]\nfn a() { let _ = \"change_language(\"; x.change_language(); }\n";
    assert_eq!(locale_owner_tests(none), None);
}

#[test]
fn detects_a_test_that_resolves_without_init() {
    let src = "#[test]\nfn a() {\n    assert_eq!(x(), crate::fl!(\"k\"));\n}\n";
    assert_eq!(offenders(src), vec![(2, "a".to_string())]);
}

#[test]
fn passes_a_test_that_initializes() {
    let src = "#[test]\nfn a() {\n    crate::tests::i18n::init_i18n();\n    assert_eq!(x(), crate::fl!(\"k\"));\n}\n";
    assert!(offenders(src).is_empty());
}

#[test]
fn an_init_after_the_first_resolve_does_not_count() {
    // Initializing after the expected value has been drawn still leaves the race.
    let src = "#[test]\nfn a() {\n    let e = crate::fl!(\"k\");\n    crate::tests::i18n::init_i18n();\n}\n";
    assert_eq!(offenders(src), vec![(2, "a".to_string())]);
}

#[test]
fn passes_a_test_that_initializes_through_a_local_setup_helper() {
    // `setup()` has the initialization, so it passes. A suffix match of the name (`my_setup(`) and
    // a method call (`x.setup(`) do not let it pass.
    let src = "fn setup() { crate::tests::i18n::init_i18n(); }\nfn my_setup() {}\n\
               #[test]\nfn a() { setup(); let _ = crate::fl!(\"k\"); }\n\
               #[test]\nfn b() { my_setup(); let _ = crate::fl!(\"k\"); }\n\
               #[test]\nfn c() { x.setup(); let _ = crate::fl!(\"k\"); }\n";
    assert_eq!(
        offenders(src),
        vec![(6, "b".to_string()), (8, "c".to_string())]
    );
}

#[test]
fn sees_unqualified_tr_inside_a_nested_fn() {
    // An unqualified `tr(` after `use … i18n::tr;`. A shape that draws the expected value in a
    // nested function (`keys_of` in cheat_sheet.rs) is also counted as part of the body. A `.tr(`
    // method and `str(` are not counted.
    let src = "#[test]\nfn a() {\n    fn keys_of(l: &str) -> String { tr(l) }\n    keys_of(\"k\");\n}\n\
               #[test]\nfn b() { let _ = x.tr(\"k\"); let _ = to_str(\"k\"); }\n";
    assert_eq!(offenders(src), vec![(2, "a".to_string())]);
}

#[test]
fn sees_tokio_tests_qualified_tr_and_stacked_attributes() {
    let src = "#[tokio::test(flavor = \"multi_thread\")]\n#[ignore]\nasync fn a() {\n    let _ = i18n::tr(\"k\");\n}\n\
               #[test]\nfn b() { let _ = crate::infrastructure::i18n::tr_args(\"k\", &[]); }\n";
    assert_eq!(
        offenders(src),
        vec![(3, "a".to_string()), (7, "b".to_string())]
    );
}

#[test]
fn a_semicolon_in_the_signature_does_not_shift_the_test_to_the_next_fn() {
    // Reading the `;` of `-> [u8; 4]` as the end of a declaration would shift the attribute to the
    // next function and mix them up.
    let src = "#[test]\nfn a() -> [u8; 4] {\n    let _ = crate::fl!(\"k\");\n    [0; 4]\n}\n\
               fn b() { crate::tests::i18n::init_i18n(); }\n";
    assert_eq!(offenders(src), vec![(2, "a".to_string())]);
}

#[test]
fn ignores_non_tests_comments_strings_and_the_next_function() {
    // A `fl!(` inside a non-test function, a comment, or a string is not counted. The range of the
    // body closes at the matching `}`, and the `fl!` of a following function is not counted into
    // the previous test (a `}` inside a string is ignored too).
    let src = "fn helper() -> String { crate::fl!(\"k\") }\n\
               #[test]\nfn a() {\n    // crate::fl!(\"k\")\n    let _ = \"}} crate::fl!(\";\n}\n\
               fn after() { crate::fl!(\"k\"); }\n";
    assert!(offenders(src).is_empty());
}
