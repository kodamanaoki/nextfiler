//! Verifies that the list in `docs/dev/architecture.md`, "Exceptions to Principle 2 (Intended
//! Dependencies)", matches the actual `crate::infrastructure` references of `src/application/`
//! (#1544).
//!
//! This list **silently drifts** every time a module is added to the Application layer. The 3
//! discrepancies found at #1523 (the omission of `navigator/item_location.rs`, the S3 connection
//! holder not being reflected, and the count in the note about excluding doc comments) were all
//! noticed by hand as a by-product of other work. If they are matched here as sets, `cargo test`
//! will fail and tell us about the next drift.
//!
//! Similar patterns of "binding the consistency between a file in the repository and the
//! implementation with a test" are the `config.toml.example` check of
//! `src/infrastructure/config_repository.rs` and the i18n catalog check of
//! `src/domain/overlay_state.rs`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The mark of a reference from the Application layer to the Infrastructure layer.
const NEEDLE: &str = "crate::infrastructure";

/// The heading of the section where the list is placed.
const SECTION_HEADING: &str = "#### Exceptions to Principle 2 (Intended Dependencies)";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

// ---------------------------------------------------------------------------
// The measured side
// ---------------------------------------------------------------------------

/// The classification obtained by scanning under `src/application/`. Paths are relative to
/// `src/application/`, with separators normalized to `/` (to match the document's notation).
#[derive(Default)]
struct Measured {
    /// Files that reference `crate::infrastructure` from production code. The set checked against
    /// the table.
    real: BTreeSet<String>,
    /// Files with no production reference that appear as doc comment links.
    doc_only: BTreeSet<String>,
    /// Files with no production reference that appear under `#[cfg(test)]`. **Currently empty**,
    /// and the document side has no slot for them either (see `test_only_references_are_absent`).
    ///
    /// This is **not exclusive** with `doc_only`. If a test-only reference is added to a file that
    /// already has doc comments, an exclusive classification would absorb it into the `doc_only`
    /// side and it would slip past detection (the finding of PR#1549).
    test_only: BTreeSet<String>,
    /// Paths containing `*_test*` (under `job_manager_test/`). They are test code, so they are not
    /// counted as dependencies.
    test_code: BTreeSet<String>,
    /// Files other than `*_test*` where `crate::infrastructure` appeared. Used for checking the
    /// counts. The 3 above can overlap, so the number is counted here.
    non_test_files: BTreeSet<String>,
}

impl Measured {
    /// The total number of files where `crate::infrastructure` appeared even once.
    /// It corresponds to "`grep -rl` returns N files" on the document side.
    fn total(&self) -> usize {
        self.non_test() + self.test_code.len()
    }

    /// The number of files excluding those under `job_manager_test/`.
    fn non_test(&self) -> usize {
        self.non_test_files.len()
    }
}

fn measure() -> Measured {
    let app_dir = repo_root().join("src").join("application");
    let mut files = Vec::new();
    collect_rs_files(&app_dir, &mut files);
    assert!(
        files.len() > 20,
        "the scan of `src/application/` found only {} files; the scan may have failed",
        files.len()
    );

    let mut measured = Measured::default();
    for path in files {
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        if !text.contains(NEEDLE) {
            continue;
        }
        let rel = relative_to(&app_dir, &path);

        // A path containing `*_test*` is test code: under `job_manager_test/` and
        // `job_manager_test.rs`.
        if rel.contains("_test") {
            measured.test_code.insert(rel);
            continue;
        }

        measured.non_test_files.insert(rel.clone());

        let kinds = classify_lines(&text);
        // A reference on a line that fell out of the classification would slip through without
        // entering any set. Check per file that the counts match, so that this leak cannot occur
        // structurally (the finding of PR#1549 was exactly this shape: an item line ending in `;`
        // was dropped and the reference of a `use` vanished).
        assert_eq!(
            kinds.production.len() + kinds.comment.len() + kinds.test_region.len(),
            text.lines().count(),
            "`{rel}` has a leak in the classification of lines. Check that classify_lines puts \
             every line into one of production / comment / test_region"
        );

        let hit = |lines: &[&str]| lines.iter().any(|l| l.contains(NEEDLE));
        if hit(&kinds.production) {
            measured.real.insert(rel);
            continue;
        }

        // For a file with no production reference, doc comments and the test-only region are
        // recorded **independently**. With elimination (doc if it appears in a comment, test if
        // not), a test-only reference added to a file that already has doc comments would be
        // absorbed into the doc side, and the document's statement "only doc comment links" would
        // silently become a lie.
        if hit(&kinds.comment) {
            measured.doc_only.insert(rel.clone());
        }
        if hit(&kinds.test_region) {
            measured.test_only.insert(rel);
        }
    }
    measured
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("failed to get a directory entry").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn relative_to(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// The result of sorting each line of a file into 3 kinds. **Every line goes into exactly one of
/// them** (a reference on a line that fell out of the classification would slip through without
/// being caught by any test).
#[derive(Default)]
struct LineKinds<'a> {
    /// Production code. The `crate::infrastructure` here is a real dependency.
    production: Vec<&'a str>,
    /// Lines that start with `//` (excluding indentation). Doc comment links and ordinary
    /// comments.
    comment: Vec<&'a str>,
    /// Non-comment lines in the body of an item carrying a column-0 `#[cfg(test)]`.
    test_region: Vec<&'a str>,
}

/// Sorts lines into production / comment / test-only region.
///
/// - **Comment lines** — doc comment links of `//!` / `///`, and ordinary comments. A place that
///   merely points at a type of `crate::infrastructure` with a doc link does not become a
///   dependency after compilation, so it is not counted as a real dependency.
/// - **Test-only region** — the body of an item carrying a column-0 `#[cfg(test)]` (such as
///   `mod tests { … }`).
///
/// The judgment of the test-only region is a **heuristic**, and depends on the following 2
/// current conventions.
///
/// - The closing `}` of a top-level item carrying `#[cfg(test)]` is at column 0 (rustfmt formats
///   it that way)
/// - No production code is mixed into a test-only region
///
/// What happens when a convention is broken depends on the **column** of the `#[cfg(test)]`.
///
/// - **When it is at column 0** (`mod tests` / `impl` / `fn`): the whole region is skipped, so a
///   production code reference inside it would be overlooked (= the dangerous side). But what is
///   under `#[cfg(test)]` is test-only by definition, so this oversight does no real harm.
/// - **When it is inside column 0** (a struct field or a method): the end of the region cannot be
///   decided from the indentation, so it is **not skipped**. A reference inside is counted as a
///   real dependency, and if it is not in the table the test fails (= a false positive on the
///   safe side).
///
/// The simple rule "throw away everything from the first `#[cfg(test)]` on" **cannot be adopted**.
/// In `navigator/filesystem_router.rs` a `#[cfg(test)]` is attached to a struct field on line 20,
/// and cutting off there would make a body of nearly 1100 lines vanish from sight and permanently
/// overlook real dependencies added later.
fn classify_lines(text: &str) -> LineKinds<'_> {
    let lines: Vec<&str> = text.lines().collect();
    let mut kinds = LineKinds::default();
    let is_comment = |l: &str| l.trim_start().starts_with("//");
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];

        if line.trim_end() == "#[cfg(test)]" {
            // Attributes may be stacked (`#[cfg(test)] #[path = "…"] mod tests;`).
            let mut item = i + 1;
            while item < lines.len() && lines[item].starts_with('#') {
                item += 1;
            }
            let stop = if item >= lines.len() {
                lines.len()
            } else if lines[item].trim_end().ends_with(';') {
                // An item with no body (`use` / `type` / `#[path = "…"] mod tests;` and the like).
                // Only that one line is test-only. `mod …;` is not treated specially — a
                // declaration line never contains `crate::infrastructure`, so sorting it
                // together does no harm.
                item + 1
            } else {
                // Up to the closing `}` at column 0 is the test-only region. If not found, up to
                // the end of the file.
                let mut end = item + 1;
                while end < lines.len() && lines[end].trim_end() != "}" {
                    end += 1;
                }
                (end + 1).min(lines.len())
            };
            // Sort everything from the `#[cfg(test)]`, attribute lines included, to the end of the
            // region without leaks. A line left out of the range would enter no set, and a
            // reference written there would silently slip through (the finding of PR#1549).
            for &l in &lines[i..stop] {
                // Even within the region, comments are counted as comments. This is so that a
                // doc comment link attached to a test function is not mistakenly reported as a
                // "real test-only reference".
                if is_comment(l) {
                    kinds.comment.push(l);
                } else {
                    kinds.test_region.push(l);
                }
            }
            i = stop;
            continue;
        }

        if is_comment(line) {
            kinds.comment.push(line);
        } else {
            kinds.production.push(line);
        }
        i += 1;
    }
    kinds
}

// ---------------------------------------------------------------------------
// The document side
// ---------------------------------------------------------------------------

/// The list read from `docs/dev/architecture.md`.
struct Documented {
    /// The files listed in the "Dependent" column of the table.
    real: BTreeSet<String>,
    /// The files noted as being only doc comment links.
    doc_only: BTreeSet<String>,
    /// The body of the section. Used for checking the counts.
    section: String,
}

fn read_document() -> Documented {
    let doc_path = repo_root().join("docs").join("dev").join("architecture.md");
    let text = fs::read_to_string(&doc_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", doc_path.display()));

    let start = text.find(SECTION_HEADING).unwrap_or_else(|| {
        panic!("docs/dev/architecture.md has no heading `{SECTION_HEADING}`");
    });
    let body = &text[start + SECTION_HEADING.len()..];
    let end = body.find("\n---").unwrap_or(body.len());
    let section = body[..end].to_string();

    // The "Dependent" column of the table (the first cell of each row). Some rows have 2 files in
    // one cell.
    let mut real = BTreeSet::new();
    for line in section.lines() {
        let line = line.trim();
        if !line.starts_with('|') {
            continue;
        }
        let first_cell = line.trim_start_matches('|').split('|').next().unwrap_or("");
        // The separator row (`| ---- |`) and the heading row have no backticks, so they naturally
        // drop out.
        real.extend(backticked(first_cell));
    }
    assert!(
        !real.is_empty(),
        "could not read a single row from the \"Intended Dependencies\" table of \
         docs/dev/architecture.md. Check that the table format has not changed"
    );

    // The files noted as doc comments only (inside the parentheses of
    // `**N files** (`a.rs` / `b.rs` …)`).
    let doc_only = backticked(between(&section, " files** (", ")").unwrap_or_else(|| {
        panic!(
            "docs/dev/architecture.md has no `**N files** (…)` listing the files that have doc \
             comments only"
        )
    }));

    Documented {
        real,
        doc_only,
        section,
    }
}

/// Extracts every string enclosed in backticks.
fn backticked(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('`') else { break };
        let span = after[..close].trim();
        if !span.is_empty() {
            out.insert(span.to_string());
        }
        rest = &after[close + 1..];
    }
    out
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let len = text[start..].find(close)?;
    Some(&text[start..start + len])
}

/// Reads the decimal number sandwiched between `prefix` and `suffix` from the body of the section.
///
/// `prefix` takes the one **right before** `suffix` (there are words such as ` files**` that appear
/// several times in the section, so searching from the front would grab a different place).
fn number_between(section: &str, prefix: &str, suffix: &str) -> usize {
    let missing = || -> ! {
        panic!(
            "the \"Intended Dependencies\" section of docs/dev/architecture.md has no count of the form `{prefix}…{suffix}`. \
             If the wording was changed, make tests/architecture_dependency_doc_test.rs follow"
        )
    };
    let Some(suffix_at) = section.find(suffix) else {
        missing()
    };
    let head = &section[..suffix_at];
    let Some(prefix_at) = head.rfind(prefix) else {
        missing()
    };
    let span = head[prefix_at + prefix.len()..].trim();
    span.parse().unwrap_or_else(|_| {
        panic!("`{span}` in `{prefix}{span}{suffix}` cannot be read as a number");
    })
}

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

/// Formats the difference of the sets into a form that shows "what to add to which side". `None`
/// if empty.
fn describe_diff(
    measured: &BTreeSet<String>,
    documented: &BTreeSet<String>,
    doc_hint: &str,
) -> Option<String> {
    let missing_in_doc: Vec<_> = measured.difference(documented).cloned().collect();
    let missing_in_code: Vec<_> = documented.difference(measured).cloned().collect();
    if missing_in_doc.is_empty() && missing_in_code.is_empty() {
        return None;
    }

    let mut msg = String::new();
    if !missing_in_doc.is_empty() {
        msg.push_str(&format!(
            "\n[a real reference but not in the document] Add to {doc_hint} in the \"Intended Dependencies\" section of docs/dev/architecture.md:\n"
        ));
        for f in &missing_in_doc {
            msg.push_str(&format!("  + `{f}`\n"));
        }
    }
    if !missing_in_code.is_empty() {
        msg.push_str(&format!(
            "\n[in the document but no real reference] Remove from {doc_hint} in the \"Intended Dependencies\" section of docs/dev/architecture.md \
             (or check that the reference on the `src/application/` side has not disappeared):\n"
        ));
        for f in &missing_in_code {
            msg.push_str(&format!("  - `{f}`\n"));
        }
    }
    Some(msg)
}

/// The "Dependent" column of the table matches the real references of `src/application/`.
#[test]
fn intended_dependency_table_matches_source() {
    let measured = measure();
    let documented = read_document();

    if let Some(diff) = describe_diff(&measured.real, &documented.real, "the table") {
        panic!(
            "The \"Intended Dependencies\" list of docs/dev/architecture.md has drifted from the reality of `src/application/`. \
             \n(Write paths relative to `src/application/`)\n{diff}"
        );
    }
}

/// The list of files noted as being only doc comment links matches the reality.
///
/// Unlike the table, it is an enumeration without any statement of reasons, so this one can follow
/// mechanically.
#[test]
fn doc_comment_only_list_matches_source() {
    let measured = measure();
    let documented = read_document();

    if let Some(diff) = describe_diff(
        &measured.doc_only,
        &documented.doc_only,
        "the \"doc comment links only\" enumeration",
    ) {
        panic!(
            "The \"doc comment links only\" list of docs/dev/architecture.md has drifted from the reality.\n{diff}"
        );
    }
}

/// There is no file that references `crate::infrastructure` under `#[cfg(test)]` while having no
/// production reference.
///
/// The document side has only 2 classifications, "doc comment links only" and "real dependency",
/// and the breakdown `19 = 3 + 6 + 10` also presupposes them. A test-only reference is neither, so
/// when one appears the document's classification itself has to be reviewed. The test fails in
/// order to hand that judgment back to a person.
///
/// Files that already have doc comments are included too. If it were made exclusive with
/// `doc_only`, it would be absorbed there and the document's statement "doc comment links only"
/// would silently become a lie (the finding of PR#1549).
#[test]
fn test_only_references_are_absent() {
    let measured = measure();
    assert!(
        measured.test_only.is_empty(),
        "The following files reference `{NEEDLE}` under `#[cfg(test)]` without referencing it from \
         production code: {:?}\n\
         The \"Intended Dependencies\" section of docs/dev/architecture.md has no such classification. \
         Put them neither in the table of real dependencies nor in the doc comment enumeration; add a \
         category of test-only references to the breakdown of the section (the form `19 = 3 + 6 + 10`), \
         and make this test follow too",
        measured.test_only
    );
}

/// The counts written in the prose of the section match the values derived from the measurement.
///
/// If the sets match, the counts are determined automatically, so this catches numbers in the
/// document that were left unrewritten.
#[test]
fn dependency_counts_match_source() {
    let measured = measure();
    let section = read_document().section;

    let expected: [(&str, &str, usize, &str); 6] = [
        (
            "**all ",
            " modules**",
            measured.real.len(),
            "the number of real-dependency modules",
        ),
        (
            "returns **",
            " files**",
            measured.total(),
            "the total number of files where `crate::infrastructure` appears",
        ),
        (
            "Of these, ",
            " are test code",
            measured.test_code.len(),
            "the test code under `job_manager_test/`",
        ),
        (
            "of the remaining ",
            " files, **",
            measured.non_test(),
            "the number of files excluding test code",
        ),
        (
            "files, **",
            " files** (",
            measured.doc_only.len(),
            "the number of files with doc comment links only",
        ),
        (
            "exactly the ",
            " modules in the table",
            measured.real.len(),
            "the number of real-dependency modules (restated in the conclusion)",
        ),
    ];

    for (prefix, suffix, actual, what) in expected {
        let written = number_between(&section, prefix, suffix);
        assert_eq!(
            written, actual,
            "`{prefix}{written}{suffix}` in docs/dev/architecture.md does not match the reality. \
             {what} is {actual}, so fix this number to {actual}"
        );
    }
}

/// The paths listed in the table exist.
///
/// A misspelling or a forgotten prefix (such as a missing `navigator/`) shows up in the set
/// comparison as 2 items, "a real reference but not in the document" plus "in the document but no
/// real reference", and the cause is hard to read. Stamp them out here first.
#[test]
fn documented_paths_exist() {
    let app_dir = repo_root().join("src").join("application");
    let documented = read_document();

    for rel in documented.real.iter().chain(documented.doc_only.iter()) {
        let path = app_dir.join(rel);
        assert!(
            path.is_file(),
            "docs/dev/architecture.md lists `{rel}` but `src/application/{rel}` does not exist. \
             Write a path relative to `src/application/` (e.g. `navigator/scheme_registry.rs`, not \
             `scheme_registry.rs`)"
        );
    }
}
