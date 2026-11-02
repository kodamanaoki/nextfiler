//! Source and documents contain no C0 control characters (#2388).
//!
//! # Why a machine enforces this
//!
//! When a file is written through Bash or JSON, `\a` `\b` `\f` `\t` inside a raw string can be
//! interpreted as escapes and get in as the single byte BEL(0x07), BS(0x08), FF(0x0C) or TAB.
//! These are **invisible** in a terminal (`r"C:\alpha.txt"` looks truncated to `r"C:lpha.txt"`),
//! and the tests do not look at the shape of the path, so they stay green. PR#2387 fixed 20
//! places in 8 files caused by this. The writer's attention cannot prevent it (it becomes
//! invisible the moment it garbles), so it is stopped at the exit.
//!
//! # The shape of the restriction
//!
//! - **C0 other than TAB, LF and CR (0x00–0x08, 0x0B, 0x0C, 0x0E–0x1F) is forbidden in all
//!   text.** There is no legitimate use, so there is no allowlist.
//! - **TAB is allowed only in the files of [`TAB_ALLOWED`].** In Rust, rustfmt aligns with spaces,
//!   and documents are also indented with spaces, so a raw TAB can be regarded as a garbled `\t`.
//!   If the TAB disappears from an allowed file, it turns red — so that an allowlist row does not
//!   remain vacuous.
//! - **CR is looked at only when it is not followed by LF.** `\r` is also garbled by JSON and
//!   `printf`, and it returns to the line start, so it is invisible in a terminal. On the other
//!   hand, line-ending normalization is the job of `eol=lf` in `.gitattributes` and
//!   `tests/source_reading_eol_test.rs` (#2039), and a working tree checked out before the
//!   declaration may still hold CRLF. Looking at the CR of CRLF too would turn red on that machine
//!   only.
//! - **A garbled `\n` cannot be caught.** It cannot be told apart from LF itself.
//!
//! # Not falling out of the scan
//!
//! The population is [`common::tracked_files`] (it also includes new files before `git add`). It
//! is not narrowed by extension; only files that could not be read as text are excluded, and the
//! test confirms that all of them are under [`common::BINARY_PLACES`] and that scanned count +
//! excluded count == total count (the same pattern as `tests/product_name_test.rs`). A file
//! containing NUL is treated as binary here, so if NUL gets mixed into a source it fails as
//! "there is a binary outside `BINARY_PLACES`".

mod common;

use std::fmt::Write as _;
use std::fs;

/// Files (repository-relative paths) that may contain a raw TAB, and the reason.
const TAB_ALLOWED: &[(&str, &str)] = &[
    (
        "docs/dev/development/migemo_dictionary.md",
        "explains the dictionary format (TSV); the TAB-separated example itself is the body",
    ),
    (
        "nextfiler.code-workspace",
        "JSON written out by VS Code; the indentation is TAB",
    ),
];

/// Abbreviations of C0. Used in failure messages to show invisible characters by name.
const C0_NAMES: [&str; 32] = [
    "NUL", "SOH", "STX", "ETX", "EOT", "ENQ", "ACK", "BEL", "BS", "TAB", "LF", "VT", "FF", "CR",
    "SO", "SI", "DLE", "DC1", "DC2", "DC3", "DC4", "NAK", "SYN", "ETB", "CAN", "EM", "SUB", "ESC",
    "FS", "GS", "RS", "US",
];

/// The escape suspected to be the original of the garbled character. `None` for other characters.
fn likely_escape(c: char) -> Option<&'static str> {
    match c {
        '\u{07}' => Some(r"\a"),
        '\u{08}' => Some(r"\b"),
        '\t' => Some(r"\t"),
        '\r' => Some(r"\r"),
        '\u{0B}' => Some(r"\v"),
        '\u{0C}' => Some(r"\f"),
        '\u{1B}' => Some(r"\e"),
        _ => None,
    }
}

/// One violation. `line` / `column` are 1-based, and `column` is counted in characters.
#[derive(Debug, PartialEq, Eq)]
struct Finding {
    line: usize,
    column: usize,
    ch: char,
}

/// Returns the positions of disallowed C0 characters in `text`. If `allow_tab` is false, TAB also
/// counts as a violation. CR passes when it is part of CRLF (at the end of a line) and counts as a
/// violation anywhere else.
fn control_chars(text: &str, allow_tab: bool) -> Vec<Finding> {
    let mut out = Vec::new();
    let final_line = text.matches('\n').count();
    for (i, line) in text.split('\n').enumerate() {
        let last = line.chars().count().saturating_sub(1);
        for (j, ch) in line.chars().enumerate() {
            let forbidden = match ch {
                // A CR at the end of a line is CRLF. But a CR on the last line (no LF after it) is
                // stray.
                '\r' => j != last || i == final_line,
                '\t' => !allow_tab,
                c => c.is_ascii_control() && (c as u32) < 0x20,
            };
            if forbidden {
                out.push(Finding {
                    line: i + 1,
                    column: j + 1,
                    ch,
                });
            }
        }
    }
    out
}

fn describe(f: &Finding) -> String {
    let code = f.ch as u32;
    let name = C0_NAMES[code as usize];
    match likely_escape(f.ch) {
        Some(esc) => format!("U+{code:04X} {name} (`{esc}` is suspected to be garbled)"),
        None => format!("U+{code:04X} {name}"),
    }
}

/// The text in the repository contains no disallowed C0 control characters.
#[test]
fn no_control_characters_in_text_files() {
    let files = common::tracked_files();
    let mut scanned = 0usize;
    let mut skipped = Vec::new();
    // Whether each allowed file actually contained a TAB.
    let mut tab_seen = vec![false; TAB_ALLOWED.len()];
    let mut report = String::new();

    for path in &files {
        let rel = common::rel(path);
        let bytes = fs::read(path).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        // UTF-8 containing NUL is an archive or a disk image. Tell them apart by content, not by
        // extension.
        let text = match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text,
            _ => {
                skipped.push(rel);
                continue;
            }
        };
        scanned += 1;

        let allowed = TAB_ALLOWED.iter().position(|(p, _)| *p == rel);
        if let Some(i) = allowed {
            tab_seen[i] |= text.contains('\t');
        }
        for f in control_chars(&text, allowed.is_some()) {
            let _ = writeln!(report, "  {rel}:{}:{}: {}", f.line, f.column, describe(&f));
        }
    }

    assert_eq!(
        scanned + skipped.len(),
        files.len(),
        "files dropped out of the scan were miscounted"
    );
    let stray: Vec<&String> = skipped
        .iter()
        .filter(|rel| !common::is_allowed_binary(rel))
        .collect();
    assert!(
        stray.is_empty(),
        "files that cannot be read as text (or contain NUL) are outside {:?}. \
         Check whether NUL got mixed into a source, or whether they need no scan:\n{stray:#?}",
        common::BINARY_PLACES
    );
    for (i, (rel, why)) in TAB_ALLOWED.iter().enumerate() {
        assert!(
            tab_seen[i],
            "`{rel}` ({why}) of TAB_ALLOWED has no TAB (or the file is missing). \
             If the use is gone, remove it from TAB_ALLOWED too"
        );
    }
    assert!(
        report.is_empty(),
        "control characters are mixed in. Most likely a write through Bash or JSON interpreted \
         `\\a` `\\b` `\\f` `\\r` `\\t` etc. inside a raw string as escapes (PR#2387). \
         If a raw TAB is legitimate in the file, add it to TAB_ALLOWED with a reason:\n{report}"
    );
}

/// A pinning test for the scanner. It pins both the forms that fail and the forms that pass — with
/// only the failing side, making the decision "always empty" would still be green.
#[test]
fn the_scan_finds_garbled_escapes_and_spares_line_breaks() {
    // The form where the `\a` of `r"C:\alpha.txt"` garbled into BEL. Positions are counted in
    // characters.
    let bel = "let p = r\"C:\u{07}lpha.txt\";";
    assert_eq!(
        control_chars(bel, false),
        vec![Finding {
            line: 1,
            column: 13,
            ch: '\u{07}'
        }]
    );

    // BS, FF, VT, ESC, and the line numbers from the second line on.
    let mixed = "a\n\u{08}\nb\u{0C}\n\u{0B}\u{1B}";
    let found: Vec<(usize, usize, char)> = control_chars(mixed, false)
        .into_iter()
        .map(|f| (f.line, f.column, f.ch))
        .collect();
    assert_eq!(
        found,
        vec![
            (2, 1, '\u{08}'),
            (3, 2, '\u{0C}'),
            (4, 1, '\u{0B}'),
            (4, 2, '\u{1B}')
        ]
    );

    // The column is in characters even after multi-byte characters.
    assert_eq!(control_chars("日本\u{07}", false)[0].column, 3);

    // TAB differs by whether it is allowed. Even in an allowed file, anything other than TAB fails.
    assert_eq!(control_chars("a\tb", false).len(), 1);
    assert!(control_chars("a\tb", true).is_empty());
    let in_allowed: Vec<char> = control_chars("a\t\u{07}", true)
        .into_iter()
        .map(|f| f.ch)
        .collect();
    assert_eq!(in_allowed, vec!['\u{07}']);

    // The form where the `\r` of `r"C:\repo"` garbled into CR (mid-line), and a trailing CR not
    // followed by LF, fail.
    let cr = control_chars("let p = r\"C:\repo\";\n", false);
    assert_eq!((cr.len(), cr[0].line, cr[0].column), (1, 1, 13));
    assert_eq!(control_chars("a\r", false).len(), 1);
    assert_eq!(control_chars("a\r\rb\r\n", false).len(), 2);

    // Line breaks (LF / CRLF) and the spelling of an escape itself (backslash + letter) pass.
    assert!(control_chars("a\nb\r\nc\n", false).is_empty());
    assert!(control_chars("a\r\n\r\n", false).is_empty());
    assert!(control_chars(r#"let s = "\t\x07";"#, false).is_empty());

    // DEL is not C0, so it is out of scope.
    assert!(control_chars("\u{7F}", false).is_empty());

    // The display of the name and the suspected escape.
    let f = &control_chars("\u{07}", false)[0];
    assert_eq!(describe(f), "U+0007 BEL (`\\a` is suspected to be garbled)");
}
