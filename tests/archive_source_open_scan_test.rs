//! The side that reads archives does not go back to a plain `File::open` — only
//! `ArchiveSource::open` is the reader (#2122).
//!
//! # Why it is enforced by machine
//!
//! `ArchiveSource` (`src/infrastructure/local_filesystem/archive_source.rs`) is a reader that holds
//! in one place the resume after a transient NAS error, cancellation, and the identity check of a
//! reopened handle; the viewing-side provider, the creating-side compression source and the
//! extracting-side archive are all put on this one (#2074 / #2082 / #2088 / #2089). The rule is
//! written in "Reading archive files (ArchiveSource)" of
//! `docs/dev/development/archive_providers.md` (#2091), but **nothing happens when the rule is
//! broken**. Up to #2088 there were 14 places with a plain `File::open`, and the Issue counted 13,
//! missing one (`iso_provider/udf.rs`). A manual grep miscounts.
//!
//! The symptoms of breaking it are "a momentary NAS drop turns the listing into 'the archive is
//! broken'" and "detection of a disconnect does not resume", and neither turns an ordinary test
//! red. So the check is not "it is not written that way right now" but
//! **"there is no place where it could be written that way"**. The same type as
//! `tests/temp_file_ownership_test.rs` (#1708): block at the exit, not the entrance.
//!
//! # The shape of the constraint
//!
//! The scan targets are **derived, not enumerated** (to prevent a recurrence of the miscount in
//! #2088):
//!
//! - `*_provider.rs` directly under `src/infrastructure/`, and under its child module
//!   `*_provider/` (`iso_provider/udf.rs` is that form; it follows the split convention that does
//!   not use `mod.rs`)
//! - `src/infrastructure/local_filesystem/archive.rs` (creating side, extracting side) and under
//!   `archive/`
//! - `*_edit.rs` directly under `src/infrastructure/`, and under its child module `*_edit/` (an
//!   implementation of archive editing such as the ZIP editing synthesizer `zip_edit.rs`; adding
//!   `tar_edit.rs` or the like next also enters automatically. #2710). The name `*_edit` directly
//!   under `src/infrastructure/` is used for archive-editing implementations. Of the children, only
//!   `tests.rs` is excluded, and [`excluded_edit_test_modules_are_test_only`] separately checks
//!   that it is a test-only module declared after the parent's `#[cfg(test)]`
//!
//! In the **non-test lines** of each file (before the `#[cfg(test)]` at column 0), not a single
//! plain form that opens a file for reading is allowed. Forbidding only `File::open(` would let
//! the same thing be written as `OpenOptions::new().read(true).open(`, `fs::read(` or
//! `.map(File::open)`, so the paths of the functions that can build a reader by themselves are
//! blocked at identifier boundaries.
//!
//! # What it does not target
//!
//! - **The test-only region.** Reading a fixture with a plain `File` is outside the rule (after
//!   `#[cfg(test)]`).
//! - **`File::create(`.** It is the side that writes archives, not a reader.
//! - **`ArchiveSource::open(`.** It is the allowed side itself. `archive_source.rs` is the
//!   consolidation target, so it is not included; instead [`the_sanctioned_entry_is_alive`]
//!   separately checks that it is alive.
//! - **Comments and string literals.** They are blanked out by lexical analysis
//!   (`tests/common/mod.rs`). Without blanking, the forbidden forms could not be explained in
//!   prose.
//!
//! # What this scan does not guarantee
//!
//! It does not look outside the scan targets (`archive_filesystem.rs` / `extract_output.rs` /
//! `settings_archive.rs`, etc.). The targets are "files that implement an archive format", and
//! priority is given to a new format added there entering the scan automatically.

mod common;
use common::{lex, line_of, rel, rust_files};
use std::path::PathBuf;

/// The forbidden forms. All of them are paths of functions that "build a reader by themselves
/// from a path".
///
/// The opening parenthesis is not included. A form that **passes it as a function value**, such as
/// `.map(File::open)`, builds the same reader, so the boundary is taken at identifier characters:
/// if the preceding character is part of an identifier it passes as another type
/// (`TempFile::open`), and if the following character is part of an identifier it passes as
/// another function (`fs::read_dir`).
const BANNED: &[&str] = &[
    "File::open",
    "File::options",
    "OpenOptions::new",
    "fs::read",
    "fs::read_to_string",
];

/// The consolidation target. [`the_sanctioned_entry_is_alive`] separately checks that it has not
/// become a no-op.
const OWNER: &str = "src/infrastructure/local_filesystem/archive_source.rs";

/// The one that the manual count missed in #2088. If the derived set does not contain it, the glob
/// is broken.
const MISSED_ONCE: &str = "src/infrastructure/iso_provider/udf.rs";

/// Whether this is a scan target. Decided by the shape of the path alone, without enumerating file
/// names.
///
/// This repository does not use `mod.rs` and splits a module as `foo.rs` + `foo/`
/// (`iso_provider.rs` and `iso_provider/udf.rs` are that form). Therefore the `*_provider/`
/// directory paired with `*_provider.rs`, and the `local_filesystem/archive/` directory paired with
/// `local_filesystem/archive.rs`, are also included. Naming `iso_provider/` explicitly would let
/// the child modules of the next provider that gets split silently fall outside the scan.
fn is_target(rel: &str) -> bool {
    const INFRA: &str = "src/infrastructure/";
    let Some(under_infra) = rel.strip_prefix(INFRA) else {
        return false;
    };
    let (head, _) = under_infra.split_once('/').unwrap_or((under_infra, ""));
    let provider_at_top = under_infra.ends_with("_provider.rs") && !under_infra.contains('/');
    let provider_submodule = head.ends_with("_provider") && under_infra.contains('/');
    let edit_at_top = under_infra.ends_with("_edit.rs") && !under_infra.contains('/');
    let edit_submodule =
        head.ends_with("_edit") && under_infra.contains('/') && !is_edit_test_module(under_infra);
    provider_at_top
        || provider_submodule
        || edit_at_top
        || edit_submodule
        || under_infra == "local_filesystem/archive.rs"
        || under_infra.starts_with("local_filesystem/archive/")
}

/// Whether this is `*_edit/tests.rs` (relative to `src/infrastructure/`). Only this form is
/// excluded from the scan.
fn is_edit_test_module(under_infra: &str) -> bool {
    under_infra
        .split_once('/')
        .is_some_and(|(head, rest)| head.ends_with("_edit") && rest == "tests.rs")
}

fn target_files() -> Vec<PathBuf> {
    rust_files()
        .into_iter()
        .filter(|path| is_target(&rel(path)))
        .collect()
}

/// Cuts out only the non-test lines (before the `#[cfg(test)]` at column 0).
///
/// The cut depends on the current convention that "the test-only region is a single `mod tests` at
/// the end of the file". If the convention breaks and production code follows `#[cfg(test)]`,
/// that part falls outside the scan and **silently goes blind**, so the premise itself is made a
/// check: there is at most one `#[cfg(test)]` at column 0, the item it attaches to is a `mod`,
/// its closing `}` (a line with only `}` at column 0) exists, and nothing but blank lines comes
/// after it. For an external declaration `mod tests;` (one line ending in `;`) there is no
/// closing `}`, so it is accepted on the condition that nothing but blank lines comes after that
/// line (the form that moves the tests out to `zip_edit/tests.rs`, like `zip_edit.rs`). When it
/// breaks, widen this function to a region-based judgment (`classify_lines` in
/// `tests/architecture_dependency_doc_test.rs` is that form).
fn production_region<'a>(src: &'a str, name: &str) -> &'a str {
    let (cut, markers) = first_top_level_cfg_test(src);
    assert!(
        markers <= 1,
        "{name}: there are {markers} `#[cfg(test)]` at column 0. The scan looks only before the \
         first one, so production code between the second and later ones becomes a blind spot. \
         Gather the test-only region into a single `mod tests` at the end, or widen this scan to \
         a region-based judgment"
    );
    let Some(cut) = cut else {
        return src;
    };

    // The item it attaches to is a `mod`, and no production code follows after its closing `}`
    // (column 0). A form such as `#[cfg(test)] use …;` followed by one production function has
    // neither a second mark nor anything after a closing `}`, so it would pass silently unless the
    // kind of item is looked at.
    let tail = &src[cut..];
    let mut lines = tail.lines();
    lines.next(); // `#[cfg(test)]` itself
    let item = lines
        .clone()
        .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .unwrap_or("");
    assert!(
        item.starts_with("mod ")
            || item.starts_with("pub(crate) mod ")
            || item.starts_with("pub mod "),
        "{name}: the `#[cfg(test)]` at column 0 is attached to `{item}`. The scan does not look \
         past this, so gather the test-only region into a single `mod tests`"
    );
    // An external declaration (`mod tests;` / `pub(crate) mod tests;`): only blank lines may come
    // after the declaration line.
    if item.trim_end().ends_with(';') {
        let mut seen_item = false;
        for line in lines {
            if !seen_item {
                seen_item = line == item;
            } else {
                assert!(
                    line.trim().is_empty(),
                    "{name}: `{line}` follows the external declaration `{item}`. It falls outside \
                     the scan, so put production code before `#[cfg(test)]`"
                );
            }
        }
        return &src[..cut];
    }
    let mut closed = false;
    for line in lines {
        if closed {
            assert!(
                line.trim().is_empty(),
                "{name}: `{line}` follows after the `#[cfg(test)]` item is closed. It falls outside \
                 the scan, so put production code before `#[cfg(test)]`"
            );
        } else if line.trim_end() == "}" {
            closed = true;
        }
    }
    // A form whose closing is not found (a closing line such as `} // tests`) would pass the
    // follow-up check above without it looking at a single line, so the closing itself is made
    // mandatory (PR#2172 review P2).
    assert!(
        closed,
        "{name}: the closing `}}` of the `#[cfg(test)]` item (a line with only `}}` at column 0) \
         was not found. With a closing line such as `}} // …`, the scan cannot see the production \
         code after it. Make the test-only region `mod tests {{ … }}` or the external declaration \
         `mod tests;`"
    );
    &src[..cut]
}

/// The byte position of the first column-0 `#[cfg(test)]`, and the number of column-0
/// `#[cfg(test)]`.
fn first_top_level_cfg_test(src: &str) -> (Option<usize>, usize) {
    let mut cut = None;
    let mut markers = 0;
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        if line.trim_end() == "#[cfg(test)]" {
            markers += 1;
            cut.get_or_insert(offset);
        }
        offset += line.len();
    }
    (cut, markers)
}

fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Lexes the non-test lines, then returns the line numbers where a forbidden form appears.
fn offending_lines(src: &str, name: &str) -> Vec<(usize, &'static str)> {
    let region = production_region(src, name);
    let masked = lex(region).masked;
    let bytes = masked.as_bytes();
    let mut out = Vec::new();
    for needle in BANNED {
        for (at, _) in masked.match_indices(needle) {
            let end = at + needle.len();
            if at > 0 && is_ident_char(bytes[at - 1]) {
                continue;
            }
            if end < bytes.len() && is_ident_char(bytes[end]) {
                continue;
            }
            // Count line numbers in the original source. `lex` also blanks out line breaks inside
            // string literals and block comments, so counting in `masked` comes out smaller by
            // the amount of `format!` line continuations.
            out.push((line_of(region, at), *needle));
        }
    }
    out.sort();
    out
}

/// The non-test lines of the files that implement archives contain no form that builds a reader
/// by itself.
#[test]
fn archives_are_never_opened_with_a_raw_file_handle() {
    let mut offenders = Vec::new();
    for path in target_files() {
        let name = rel(&path);
        let src =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {name}: {e}"));
        for (line, needle) in offending_lines(&src, &name) {
            offenders.push(format!("  {name}:{line}  `{needle}`"));
        }
    }

    assert!(
        offenders.is_empty(),
        "archives are opened with a plain reader (#2122):\n{}\n\
         Open them with `ArchiveSource::open(archive_path, cancel)` (it is `Read + Seek`, so it can \
         be handed to a decoder just like a `File`). With a plain `File`, the resume after a \
         momentary NAS drop, cancellation and the identity check on reopen silently drop out. \
         See \"Reading archive files (ArchiveSource)\" in docs/dev/development/archive_providers.md.",
        offenders.join("\n")
    );
}

/// The derived set of targets has not become a no-op.
///
/// The check above says only "zero violations", so even if the set becomes empty through a moved
/// directory or a misspelled pattern, it still passes green. It anchors on 2 files — the
/// `iso_provider/udf.rs` that was missed in #2088 and the oldest provider — and also checks that
/// the non-test body of each file is not empty.
#[test]
fn the_scan_targets_are_derived_not_enumerated() {
    let targets: Vec<String> = target_files().iter().map(|p| rel(p)).collect();
    for anchor in [
        MISSED_ONCE,
        "src/infrastructure/zip_provider.rs",
        "src/infrastructure/zip_edit.rs",
    ] {
        assert!(
            targets.iter().any(|t| t == anchor),
            "{anchor} is not among the scan targets. If the file moved, make is_target follow it. Targets: {targets:?}"
        );
    }
    assert!(
        !targets.iter().any(|t| t == OWNER),
        "the consolidation target {OWNER} is among the scan targets (the consolidation target is the side that has the plain File::open)"
    );
    for path in target_files() {
        let name = rel(&path);
        let src = std::fs::read_to_string(&path).expect("cannot read the target");
        let code = lex(production_region(&src, &name)).masked;
        assert!(
            !code.trim().is_empty(),
            "{name}: the non-test body is empty. The cut is throwing away the production code too"
        );
    }
}

/// The `*_edit/tests.rs` excluded from the scan is really a test-only module (#2710).
///
/// The only grounds for excluding it is the file name, so if the non-test body of the parent
/// (`*_edit.rs`) declared `mod tests` — if `#[cfg(test)]` were removed and it became a production
/// module — nobody would ever look at its contents. If there is not a single match it would pass
/// green without looking at anything, so the count is checked too.
#[test]
fn excluded_edit_test_modules_are_test_only() {
    let mut seen = 0;
    for path in rust_files() {
        let name = rel(&path);
        let Some(under_infra) = name.strip_prefix("src/infrastructure/") else {
            continue;
        };
        if !is_edit_test_module(under_infra) {
            continue;
        }
        seen += 1;
        assert!(!is_target(&name), "{name} is among the scan targets");
        let (head, _) = under_infra.split_once('/').expect("child module");
        let parent = format!("src/infrastructure/{head}.rs");
        let src = std::fs::read_to_string(&parent)
            .unwrap_or_else(|e| panic!("cannot read {parent}, the parent of {name}: {e}"));
        let full = lex(&src).masked;
        let production = lex(production_region(&src, &parent)).masked;
        assert!(
            full.contains("mod tests;"),
            "{parent} does not declare `mod tests;` (it is not the parent of {name})"
        );
        assert!(
            !production.contains("mod tests"),
            "the non-test body of {parent} declares `mod tests`. {name} is a production module, so it cannot be excluded from the scan"
        );
    }
    assert!(
        seen >= 1,
        "there is not a single `*_edit/tests.rs` (if zip_edit/tests.rs moved, make this follow it)"
    );
}

/// The consolidation target is alive.
///
/// The judgment is made on the **body with comments blanked out**. Searching the plain body would
/// pass green even with the contents emptied, because the doc comment contains its own name.
#[test]
fn the_sanctioned_entry_is_alive() {
    let owner = rust_files()
        .into_iter()
        .find(|path| rel(path) == OWNER)
        .unwrap_or_else(|| panic!("{OWNER} is missing; if the target moved, update OWNER"));
    let src = std::fs::read_to_string(&owner).expect("cannot read the consolidation target");
    // The consolidation target has 2 test regions, `pub(crate) mod testing` and `mod tests`, so the
    // premise imposed on scan targets (at most one column-0 `#[cfg(test)]`) is not imposed; the
    // body is everything before the first one.
    let (cut, _) = first_top_level_cfg_test(&src);
    let code = lex(&src[..cut.unwrap_or(src.len())]).masked;
    for name in [
        "pub fn open(",
        "Read for ArchiveSource",
        "Seek for ArchiveSource",
    ] {
        assert!(
            code.contains(name),
            "`{name}` is not found in the implementation of {OWNER}. The consolidation target has become a no-op"
        );
    }
    // Only the consolidation target has a plain `File::open`. If there are 0 here, the reader is
    // opened by something else.
    assert!(
        BANNED.iter().any(|needle| code.contains(needle)),
        "the non-test body of {OWNER} has not a single forbidden form. If the reader's real implementation moved elsewhere, update OWNER"
    );
}

/// A test that pins the scanner.
///
/// The scan body only asserts "zero violations", so it passes green even if the way the marks are
/// built is broken (in #1662 a mutation of the word boundary actually passed the scan body
/// green). Both **detecting the forbidden forms** and **not detecting the allowed forms** are
/// pinned with constructed inputs.
#[test]
fn the_scanner_separates_the_banned_form_from_the_allowed_ones() {
    let cases: [(&str, &str, usize); 15] = [
        ("plain File::open", "let f = File::open(path)?;", 1),
        (
            "File::open passed as a function value",
            "paths.iter().map(File::open)",
            1,
        ),
        (
            "fs::read passed as a function value",
            "candidates.into_iter().find_map(|p| std::fs::read(p).ok())",
            1,
        ),
        ("other fn fs::read_dir", "for e in fs::read_dir(dir)? {}", 0),
        (
            "fully qualified File::open",
            "let f = std::fs::File::open(path)?;",
            1,
        ),
        (
            "File::open via fs::",
            "let f = fs::File::open(&path).map_err(AppError::Io)?;",
            1,
        ),
        (
            "OpenOptions",
            "let f = OpenOptions::new().read(true).open(path)?;",
            1,
        ),
        (
            "File::options",
            "let f = File::options().read(true).open(path)?;",
            1,
        ),
        ("fs::read", "let bytes = std::fs::read(path)?;", 1),
        (
            "ArchiveSource::open",
            "let s = ArchiveSource::open(path, cancel).map_err(AppError::Io)?;",
            0,
        ),
        (
            "File::create on the writing side",
            "let f = File::create(dest).map_err(AppError::Io)?;",
            0,
        ),
        ("open of another type", "let f = TempFile::open(path)?;", 0),
        ("mention in a line comment", "// File::open(path) unused", 0),
        (
            "mention in a doc comment",
            "/// not [`std::fs::File::open`](x) but `ArchiveSource::open(`",
            0,
        ),
        (
            "mention in a string literal",
            "let msg = \"File::open(path)\";",
            0,
        ),
    ];

    for (name, src, expected) in cases {
        assert_eq!(
            offending_lines(src, name).len(),
            expected,
            "{name}: the scan result differs from the expectation (input: {src})"
        );
    }

    // Anything after `#[cfg(test)]` is out of scope. Violations before it are all listed with line
    // numbers (the listing is not cut off at one). The line numbers are those of the original
    // source — counting after blanking the line break inside the string literal (the `"…\n…"`
    // spanning lines 2 to 3) would make `fs::read` look like line 3.
    let with_tests = "let a = File::open(a)?;\nlet m = \"two\nlines\";\nlet b = fs::read(b)?;\n#[cfg(test)]\nmod tests {\n    let c = File::open(c);\n}\n";
    assert_eq!(
        offending_lines(with_tests, "with_tests"),
        vec![(1, "File::open"), (4, "fs::read")]
    );
}

/// It does not stay silent when the premise of the cut breaks.
#[test]
#[should_panic(expected = "there are 2")]
fn a_second_top_level_cfg_test_is_rejected() {
    let src = "#[cfg(test)]\nuse x;\nfn prod() {}\n#[cfg(test)]\nmod tests {}\n";
    production_region(src, "two_markers");
}

#[test]
#[should_panic(expected = "is attached to")]
fn a_cfg_test_on_a_non_module_item_is_rejected() {
    let src = "fn prod() {}\n#[cfg(test)]\nuse x;\nfn late() {}\n";
    production_region(src, "use_item");
}

#[test]
#[should_panic(expected = "follows the external declaration")]
fn an_external_test_module_declaration_followed_by_production_code_is_rejected() {
    let src = "fn prod() {}\n#[cfg(test)]\nmod tests;\nfn late() {}\n";
    production_region(src, "external_mod");
}

#[test]
fn an_external_test_module_declaration_at_the_end_is_accepted() {
    for src in [
        "fn prod() {}\n#[cfg(test)]\nmod tests;\n",
        "fn prod() {}\n#[cfg(test)]\npub(crate) mod tests;\n\n",
    ] {
        assert_eq!(production_region(src, "external_ok"), "fn prod() {}\n");
    }
}

#[test]
#[should_panic(expected = "was not found")]
fn a_test_module_closed_with_a_trailing_comment_is_rejected() {
    let src = "fn prod() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n} // tests\nfn late() {}\n";
    production_region(src, "commented_close");
}

#[test]
#[should_panic(expected = "item is closed")]
fn production_code_after_the_test_module_is_rejected() {
    let src = "fn prod() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\nfn late() {}\n";
    production_region(src, "late_code");
}
