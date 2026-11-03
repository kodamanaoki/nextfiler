//! Comments, messages and scripts are English (#2596).
//!
//! # Why a list that can only shrink
//!
//! The comments moved to English one unit at a time (D4-1 #2859 … D4-14 #2872), and the list has
//! been empty since. While that ran, the same two things went wrong silently as with the documents
//! (`tests/english_docs_test.rs`):
//!
//! - a **new** file is written with Japanese comments out of habit, and the work to translate grows
//!   behind the translators' backs;
//! - a file is translated but stays on the pending list, so later Japanese comments in it pass.
//!
//! The pending list ([`PENDING_LIST`]) is therefore checked in both directions: a file outside it
//! must have no Japanese, and a file on it must still have some. Translating a unit means removing
//! its section from the list in the same PR. See `docs/dev/development/english_policy.md` §3.4 and
//! §5.
//!
//! # What is checked
//!
//! - **Rust sources**: the comments, doc comments included. Inside a comment, Japanese quoted in a
//!   code span (`` `決算資料.xlsx` ``, also when it wraps across lines) or a code fence is test data
//!   and is allowed.
//! - **Log, panic and assertion messages** of the Rust sources (D4-14, #2872): only the message
//!   argument ([`messages`]), with the same code-span rule. The other string literals are not
//!   checked — Japanese test data is legitimate (policy §2), and it is told apart from a message by
//!   its position: `assert_eq!(name, "決算.xlsx")` compares data, its third argument is the message.
//! - **Every other tracked text file** (scripts, workflows, manifests, `Cargo.toml`, icons, …): the
//!   whole file. Markdown is left to `tests/english_docs_test.rs`, the catalogs stay translated
//!   (policy §2), and `tests/fixtures/` is test data.

mod common;

use std::collections::BTreeSet;
use std::fs;

use nextfiler::infrastructure::i18n::contains_japanese;

/// The files that may still contain Japanese, one section per D4 unit. Remove a unit's section when
/// the unit is translated. Never add a file — except one split out of a listed file, which goes
/// under the same unit.
const PENDING_LIST: &str = "tests/fixtures/english_comments_pending.txt";

/// Places that are Japanese on purpose, with the reason. A directory ends with `/`.
const JAPANESE_BY_DESIGN: &[(&str, &str)] = &[
    ("assets/i18n/", "the catalogs are translations (policy §2)"),
    ("tests/fixtures/", "test data (policy §2)"),
];

/// Lower bounds for what the listing must find; fewer means the listing broke and every check
/// below passes on nothing.
const MIN_RUST_FILES: usize = 900;
const MIN_OTHER_FILES: usize = 50;
/// Lower bound for the messages [`messages`] finds in the files outside the pending list.
const MIN_MESSAGES: usize = 15_000;

struct Pending {
    /// `(unit heading, path)` in file order.
    entries: Vec<(String, String)>,
}

fn pending() -> Pending {
    let path = common::repo_root().join(PENDING_LIST);
    let text =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {PENDING_LIST}: {e}"));
    let mut unit: Option<String> = None;
    let mut entries = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(heading) = line.strip_prefix("## ") {
            unit = Some(heading.to_string());
        } else if line.is_empty() || line.starts_with('#') {
            continue;
        } else {
            let unit = unit
                .clone()
                .unwrap_or_else(|| panic!("{line} is listed before any `## D4-…` unit heading"));
            entries.push((unit, line.to_string()));
        }
    }
    Pending { entries }
}

impl Pending {
    fn paths(&self) -> BTreeSet<&str> {
        self.entries.iter().map(|(_, p)| p.as_str()).collect()
    }
}

fn is_by_design(rel: &str) -> bool {
    JAPANESE_BY_DESIGN.iter().any(|(place, _)| {
        if place.ends_with('/') {
            rel.starts_with(place)
        } else {
            rel == *place
        }
    })
}

/// One comment as a reader sees it: a block comment, or a run of line comments on consecutive lines.
struct CommentBlock {
    first_line: usize,
    /// The comments' text, one source line per line.
    text: String,
}

/// Joins line comments on consecutive lines into one block. `lex` returns each `//` line on its
/// own, but a code span or a code fence in rustdoc often wraps across lines; counting backticks
/// line by line would hide the prose after a wrapped span and expose the data inside it.
fn comment_blocks(src: &str) -> Vec<CommentBlock> {
    let mut blocks: Vec<CommentBlock> = Vec::new();
    // End of the previous comment when it was a line comment.
    let mut prev_line_end: Option<usize> = None;
    for c in common::lex(src).comments {
        let is_line = c.text.starts_with("//");
        let continues = is_line
            && prev_line_end.is_some_and(|end| {
                let gap = &src[end..c.start];
                gap.matches('\n').count() == 1 && gap.trim().is_empty()
            });
        prev_line_end = is_line.then(|| c.start + c.text.len());
        match blocks.last_mut() {
            Some(block) if continues => {
                block.text.push('\n');
                block.text.push_str(&c.text);
            }
            _ => blocks.push(CommentBlock {
                first_line: common::line_of(src, c.start),
                text: c.text,
            }),
        }
    }
    blocks
}

/// The block with its code fences (```` ``` ````) and code spans (`` `…` ``) blanked, line for
/// line — where Japanese test data may be quoted. As in CommonMark, a run of N backticks opens a
/// span that only the next run of exactly N closes (so ``` `` a`b `` ``` is one span), and a run
/// without such a partner opens nothing, so a stray backtick cannot hide the rest of the block.
fn without_code(block: &str) -> String {
    // Lines inside a fence are dropped; the fence lines themselves too.
    let mut in_fence = false;
    let kept: Vec<&str> = block
        .split('\n')
        .map(|line| {
            let body = line
                .trim_start()
                .trim_start_matches(['/', '!', '*'])
                .trim_start();
            if body.starts_with("```") {
                in_fence = !in_fence;
                ""
            } else if in_fence {
                ""
            } else {
                line
            }
        })
        .collect();
    let chars: Vec<char> = kept.join("\n").chars().collect();
    let run_at = |i: usize| chars[i..].iter().take_while(|c| **c == '`').count();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '`' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let open = run_at(i);
        // The next run of the same length closes the span; shorter or longer runs are its content.
        let mut j = i + open;
        let close = loop {
            if j >= chars.len() {
                break None;
            }
            if chars[j] == '`' {
                let run = run_at(j);
                if run == open {
                    break Some(j + run);
                }
                j += run;
            } else {
                j += 1;
            }
        };
        match close {
            Some(end) => {
                // Blank the span but keep its line breaks, so that line numbers stay true.
                out.extend(chars[i..end].iter().filter(|c| **c == '\n'));
                i = end;
            }
            None => {
                out.extend(&chars[i..i + open]);
                i += open;
            }
        }
    }
    out
}

/// The source lines of the comments in `src` that contain Japanese outside code spans and fences.
fn japanese_comment_lines(src: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    for block in comment_blocks(src) {
        for (offset, line) in without_code(&block.text).split('\n').enumerate() {
            if contains_japanese(line) {
                lines.push(block.first_line + offset);
            }
        }
    }
    lines
}

/// The log macros, which take the message first (after an optional `target: …`). Bare names count
/// too: `use log::debug;` is how `src/domain/virtual_path/parser.rs` calls them.
const LOG_MACROS: &[&str] = &["error", "warn", "info", "debug", "trace"];

/// The other macros whose message is checked, with the index of the message argument.
const MESSAGE_MACROS: &[(&str, usize)] = &[
    ("panic", 0),
    ("unreachable", 0),
    ("todo", 0),
    ("unimplemented", 0),
    ("assert", 1),
    ("debug_assert", 1),
    ("assert_eq", 2),
    ("assert_ne", 2),
    ("debug_assert_eq", 2),
    ("debug_assert_ne", 2),
];

/// The methods whose first argument is a message.
const MESSAGE_METHODS: &[&str] = &["expect", "expect_err"];

/// One message found by [`messages`]: its line and its value.
struct Message {
    line: usize,
    value: String,
}

/// The messages of `src`: the first argument of a log macro (after `target: …`), of `panic!`,
/// `unreachable!`, `todo!`, `unimplemented!`, `.expect(…)` and `.expect_err(…)`, and the message
/// argument of `assert!` / `assert_eq!` / `assert_ne!` and their `debug_` forms — when that
/// argument starts with a string literal. The other arguments are not messages: in
/// `assert_eq!(name, "決算.xlsx", "…")` the second one is test data (policy §2).
///
/// The file is read as a token tree rather than an AST, so that a call inside another macro's
/// arguments (`vec![…]`, a `macro_rules!` body, `tokio::select!`) is found too; an AST keeps those
/// as unparsed tokens.
fn messages(src: &str) -> Vec<Message> {
    let tokens: proc_macro2::TokenStream = src
        .parse()
        .unwrap_or_else(|e| panic!("cannot tokenize the source: {e:?}"));
    let mut out = Vec::new();
    collect_messages(tokens, &mut out);
    out
}

fn collect_messages(tokens: proc_macro2::TokenStream, out: &mut Vec<Message>) {
    use proc_macro2::{Delimiter, TokenTree};

    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    let punct_at =
        |i: usize, c: char| matches!(trees.get(i), Some(TokenTree::Punct(p)) if p.as_char() == c);
    for (i, tree) in trees.iter().enumerate() {
        let TokenTree::Ident(ident) = tree else {
            if let TokenTree::Group(g) = tree {
                collect_messages(g.stream(), out);
            }
            continue;
        };
        let name = ident.to_string();
        // `name!(…)` / `name![…]` / `name!{…}`, or `.name(…)`.
        let (index, args) = if punct_at(i + 1, '!') {
            let Some(TokenTree::Group(g)) = trees.get(i + 2) else {
                continue;
            };
            let index = if LOG_MACROS.contains(&name.as_str()) {
                Some(0)
            } else {
                MESSAGE_MACROS
                    .iter()
                    .find(|(m, _)| *m == name)
                    .map(|(_, index)| *index)
            };
            (index, g.stream())
        } else if i > 0 && punct_at(i - 1, '.') && MESSAGE_METHODS.contains(&name.as_str()) {
            match trees.get(i + 1) {
                Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis => {
                    (Some(0), g.stream())
                }
                _ => continue,
            }
        } else {
            continue;
        };
        // The arguments themselves are visited by the `Group` arm when the loop reaches them.
        let Some(mut index) = index else {
            continue;
        };
        let args = split_arguments(args);
        if LOG_MACROS.contains(&name.as_str()) {
            let is_target = |arg: &[TokenTree]| {
                matches!(arg, [TokenTree::Ident(t), TokenTree::Punct(p), ..]
                    if t == "target" && p.as_char() == ':')
            };
            if args.first().is_some_and(|a| is_target(a)) {
                index += 1;
            }
        }
        let Some(lit) = args.get(index).and_then(|a| message_literal(a)) else {
            continue;
        };
        if let syn::Lit::Str(s) = syn::Lit::new(lit.clone()) {
            out.push(Message {
                line: lit.span().start().line,
                value: s.value(),
            });
        }
    }
}

/// The string literal an argument starts with: the literal itself, or the format string of a
/// `format!` / `format_args!` it starts with, behind an optional `&` (`.expect(&format!("…"))`).
fn message_literal(arg: &[proc_macro2::TokenTree]) -> Option<proc_macro2::Literal> {
    use proc_macro2::TokenTree;

    let arg = match arg {
        [TokenTree::Punct(p), rest @ ..] if p.as_char() == '&' => rest,
        _ => arg,
    };
    match arg {
        [TokenTree::Literal(lit), ..] => Some(lit.clone()),
        [
            TokenTree::Ident(name),
            TokenTree::Punct(bang),
            TokenTree::Group(g),
            ..,
        ] if (name == "format" || name == "format_args") && bang.as_char() == '!' => {
            match g.stream().into_iter().next() {
                Some(TokenTree::Literal(lit)) => Some(lit),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Splits a macro's or a call's arguments at the top-level commas. A comma between the angle
/// brackets of a turbofish (`f::<A, B>()`) separates generic arguments, not call arguments; the
/// other `<` and `>` (comparisons, `->`) are not brackets and are not counted.
fn split_arguments(tokens: proc_macro2::TokenStream) -> Vec<Vec<proc_macro2::TokenTree>> {
    use proc_macro2::TokenTree;

    let mut args: Vec<Vec<TokenTree>> = vec![Vec::new()];
    let mut angle_depth = 0usize;
    for tree in tokens {
        if let TokenTree::Punct(p) = &tree {
            let current = args.last().expect("starts with one");
            let after_path_separator = matches!(current.as_slice(),
                [.., TokenTree::Punct(a), TokenTree::Punct(b)] if a.as_char() == ':' && b.as_char() == ':');
            match p.as_char() {
                '<' if after_path_separator || angle_depth > 0 => angle_depth += 1,
                '>' if angle_depth > 0 => angle_depth -= 1,
                ',' if angle_depth == 0 => {
                    args.push(Vec::new());
                    continue;
                }
                _ => {}
            }
        }
        args.last_mut().expect("starts with one").push(tree);
    }
    args
}

/// The lines of the messages in `src` that contain Japanese outside code spans.
fn japanese_message_lines(src: &str) -> Vec<usize> {
    messages(src)
        .into_iter()
        .filter(|m| contains_japanese(&without_code(&m.value)))
        .map(|m| m.line)
        .collect()
}

/// What a file is checked for.
enum Kind {
    Rust,
    Other,
}

/// Every tracked text file this test is responsible for, with its kind and contents.
fn scanned_files() -> Vec<(String, Kind, String)> {
    let mut out = Vec::new();
    for path in common::tracked_files() {
        let rel = common::rel(&path);
        if rel.to_ascii_lowercase().ends_with(".md") || is_by_design(&rel) {
            continue;
        }
        // Binary files (images, the icon) are not text and carry no comments.
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let kind = if rel.ends_with(".rs") {
            Kind::Rust
        } else {
            Kind::Other
        };
        out.push((rel, kind, text));
    }
    let rust = out
        .iter()
        .filter(|(_, k, _)| matches!(k, Kind::Rust))
        .count();
    let other = out.len() - rust;
    assert!(
        rust >= MIN_RUST_FILES && other >= MIN_OTHER_FILES,
        "only {rust} Rust files and {other} other text files were found; the listing is broken"
    );
    out
}

/// The lines of a file that contain Japanese: comment lines in a Rust source, any line elsewhere.
fn japanese_in(kind: &Kind, text: &str) -> Vec<usize> {
    match kind {
        Kind::Rust => japanese_comment_lines(text),
        Kind::Other => text
            .lines()
            .enumerate()
            .filter(|(_, l)| contains_japanese(l))
            .map(|(i, _)| i + 1)
            .collect(),
    }
}

#[test]
fn files_outside_the_pending_list_are_english() {
    let pending = pending();
    let listed = pending.paths();
    let mut japanese = Vec::new();
    for (rel, kind, text) in scanned_files() {
        if listed.contains(rel.as_str()) {
            continue;
        }
        let lines = japanese_in(&kind, &text);
        if let Some(first) = lines.first() {
            japanese.push(format!("{rel}:{first} ({} lines)", lines.len()));
        }
    }
    assert!(
        japanese.is_empty(),
        "these files are not on {PENDING_LIST} but contain Japanese. New comments and scripts are \
         written in English (english_policy.md §3.4); a file split out of a listed file goes under \
         the same unit:\n{}",
        japanese.join("\n")
    );
}

#[test]
fn log_panic_and_assertion_messages_are_english() {
    let pending = pending();
    let listed = pending.paths();
    let mut scanned = 0;
    let mut japanese = Vec::new();
    for (rel, kind, text) in scanned_files() {
        if !matches!(kind, Kind::Rust) || listed.contains(rel.as_str()) {
            continue;
        }
        scanned += messages(&text).len();
        let lines = japanese_message_lines(&text);
        if let Some(first) = lines.first() {
            japanese.push(format!("{rel}:{first} ({} messages)", lines.len()));
        }
    }
    assert!(
        scanned >= MIN_MESSAGES,
        "only {scanned} messages were found; the scanner is broken"
    );
    assert!(
        japanese.is_empty(),
        "these log, panic or assertion messages contain Japanese. Write them in English, and put \
         Japanese test data quoted in a message in backticks (english_policy.md §2, §6.3):\n{}",
        japanese.join("\n")
    );
}

#[test]
fn the_message_scanner_finds_messages() {
    let src = r##"
fn f() {
    log::warn!("English {x}");
    debug!(target: "nextfiler", "English");
    assert!(ok, "matches `決算資料.xlsx`");
    assert_eq!(name, "決算.xlsx");
    assert_eq!(name, "決算.xlsx", "the name is `決算.xlsx`");
    let s = format!("日本語");
    let t = "日本語";
    v.unwrap_or_else(|| "日本語".to_string());
}
"##;
    assert!(
        japanese_message_lines(src).is_empty(),
        "Japanese outside a message, in a non-message argument, or inside backticks must not count"
    );
    assert_eq!(
        messages(src).len(),
        4,
        "the four string-literal messages of the sample must all be found"
    );

    for (src, line) in [
        ("log::warn!(\"日本語\");\n", 1),
        ("fn f() {\n    error!(\"日本語 {x}\");\n}\n", 2),
        ("info!(target: \"t\", \"日本語\");\n", 1),
        ("panic!(\"日本語\");\n", 1),
        ("unreachable!(\"日本語\");\n", 1),
        ("todo!(\"日本語\");\n", 1),
        ("x.expect(\"日本語\");\n", 1),
        ("x.expect_err(\"日本語\");\n", 1),
        ("x.expect(r#\"日本語\"#);\n", 1),
        ("x.expect(&format!(\"日本語 {e}\"));\n", 1),
        // A comma inside a turbofish does not shift the message argument.
        ("assert_eq!(f::<A, B>(), \"決算\", \"日本語\");\n", 1),
        ("assert!(ok, \"日本語\");\n", 1),
        ("debug_assert!(ok, \"日本語\");\n", 1),
        ("assert_eq!(a, b, \"日本語 {a}\");\n", 1),
        ("assert_ne!(a, b, \"日本語\");\n", 1),
        // Prose after a code span is prose again.
        ("assert!(ok, \"`決算` 日本語\");\n", 1),
        // Calls inside other macros and closures are found.
        ("let v = vec![x.expect(\"日本語\")];\n", 1),
        (
            "macro_rules! m {\n    () => {\n        panic!(\"日本語\")\n    };\n}\n",
            3,
        ),
        (
            "thread::spawn(move || {\n    assert!(ok, \"日本語\");\n});\n",
            2,
        ),
    ] {
        assert_eq!(
            japanese_message_lines(src),
            vec![line],
            "Japanese message not found in {src:?}"
        );
    }
}

#[test]
fn files_on_the_pending_list_still_contain_japanese() {
    let pending = pending();
    let listed = pending.paths();
    let mut english = Vec::new();
    let mut seen = BTreeSet::new();
    for (rel, kind, text) in scanned_files() {
        if !listed.contains(rel.as_str()) {
            continue;
        }
        seen.insert(rel.clone());
        if japanese_in(&kind, &text).is_empty() {
            english.push(rel);
        }
    }
    assert!(
        english.is_empty(),
        "these files are on {PENDING_LIST} but no longer contain Japanese; remove their lines:\n{}",
        english.join("\n")
    );
    let missing: Vec<&str> = listed
        .iter()
        .copied()
        .filter(|p| !seen.contains(*p))
        .collect();
    assert!(
        missing.is_empty(),
        "these entries of {PENDING_LIST} are not tracked text files (renamed or deleted?); fix or \
         remove them:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_pending_list_has_no_duplicates_and_names_d4_units() {
    let pending = pending();
    let mut seen = BTreeSet::new();
    let duplicates: Vec<&str> = pending
        .entries
        .iter()
        .map(|(_, p)| p.as_str())
        .filter(|p| !seen.insert(*p))
        .collect();
    assert!(
        duplicates.is_empty(),
        "listed more than once in {PENDING_LIST}:\n{}",
        duplicates.join("\n")
    );
    for (unit, _) in &pending.entries {
        assert!(
            unit.starts_with("D4-"),
            "unit heading `## {unit}` does not name a D4 unit"
        );
    }
}

#[test]
fn the_scanner_separates_comments_from_literals() {
    let src = r##"
fn f() {
    let url = "https://example.com/日本語";
    let raw = r#"// 日本語"#;
    let c = '/';
    // English only, with test data `決算資料.xlsx`
    /* English block */
    /// A span wrapped across lines: `C:/資料/
    /// 決算.xlsx` stays data.
    /// ```
    /// let p = "資料/決算.xlsx";
    /// ```
    /// Test input: ``決算資料.xlsx``, and ``a`資料`b`` with single backticks inside.
}
"##;
    assert!(
        japanese_comment_lines(src).is_empty(),
        "Japanese in string literals, raw strings, code spans (wrapped or not) and code fences \
         must not count as a comment"
    );

    for (src, line) in [
        ("fn f() {}\n// 日本語のコメント\n", 2),
        ("/// 日本語の doc コメント\nfn f() {}\n", 1),
        ("//! 日本語のモジュール doc\n", 1),
        ("fn f() {\n    /* 日本語 */\n}\n", 2),
        ("fn f() {\n    /* outer /* 入れ子 */ */\n}\n", 2),
        ("let s = \"//\"; // 末尾の日本語\n", 1),
        ("// `code` then 日本語 after it\n", 1),
        // The prose after a span that wraps across lines is prose again.
        ("/// see `foo\n/// bar` これは日本語\n", 2),
        // A stray backtick opens nothing.
        ("// it`s 日本語\n", 1),
        // Lines of a block comment are counted one by one.
        ("/* English\n   日本語 */\n", 2),
        // A run closes only on a run of the same length.
        ("// ``open` 日本語\n", 1),
        // A blank line ends a run of line comments, and with it any open span.
        ("// `open\n\n// 日本語`\n", 3),
    ] {
        assert_eq!(
            japanese_comment_lines(src),
            vec![line],
            "Japanese comment not found in {src:?}"
        );
    }
}
