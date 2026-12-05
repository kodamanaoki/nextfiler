//! The bundled items of the release zip have not drifted from the actual state of the repository
//! (#1513).
//!
//! The zip is assembled by `packaging/package_release.ps1`, and it actually runs only at release
//! time. **If it fails for the first time there, the fix can come only after it has been
//! distributed.** Here no zip is made; instead, `packaging/contents.txt`, which decides "what goes
//! in", is read, and the material side is measured.
//!
//! # What is dangerous when it breaks
//!
//! - **The sources of bundled items move.** When `docs/` was reorganized wholesale in #1512, the
//!   spelling of links stayed stale in 7 + 6 places and passed looking like "0 broken links".
//!   Anything that copied a path has every copy go out of place.
//! - **A user document is added but does not go into the zip.** It happens just by adding 1 file
//!   to `docs/user/`. Nobody looks at the contents of the zip, so there is no chance to notice.
//! - **The distribution README points to a file that is not bundled.** That README has no Markdown
//!   links (it is assumed to be opened in Notepad inside the zip), so none of the existing link
//!   checks apply.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

/// One bundled item. One line of `packaging/contents.txt`.
struct Entry {
    /// The repository-relative source. Build artifacts and generated files are `(build)` /
    /// `(generated)`.
    from: String,
    /// The position inside the zip. Separated by `/`.
    to: String,
}

/// Sources that are correctly not in the repository.
const NOT_IN_REPO: &[&str] = &["(build)", "(generated)"];

/// Spellings of things that must not go into the distribution. Applied to **both the source and
/// the destination**.
///
/// `packaging/` is not put here — because the source of the distribution README is
/// `packaging/README.dist.md`. Instead, "the only one that may be packed from `packaging/` is that
/// one" is checked by name.
const DEVELOPER_ONLY: &[&str] = &[
    "docs/dev",
    ".claude",
    "CLAUDE.md",
    ".github",
    "src/",
    "tests/",
    ".rs",
    "Cargo.toml",
    "Cargo.lock",
];

/// The only file that may be bundled from `packaging/`. The rest are packaging tools, not
/// distribution material.
const PACKAGING_PAYLOAD: &str = "packaging/README.dist.md";

/// Files the distribution README may name even though they do not go into the zip.
///
/// This is an **allowlist of one entry**, so growth shows up in the diff. `config.toml` is created
/// by the app on first launch, and not bundling it is correct (bundling it would overwrite the
/// user's settings).
const CREATED_AT_RUNTIME: &[&str] = &["config.toml"];

fn manifest_path() -> PathBuf {
    common::repo_root().join("packaging").join("contents.txt")
}

/// Reads `packaging/contents.txt`. The same rules as `packaging/package_release.ps1`.
fn manifest() -> Vec<Entry> {
    let text = fs::read_to_string(manifest_path()).expect("cannot read packaging/contents.txt");
    let mut entries = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (from, to) = line
            .split_once(" -> ")
            .unwrap_or_else(|| panic!("cannot read a line of contents.txt: {raw}"));
        entries.push(Entry {
            from: from.trim().to_string(),
            to: to.trim().to_string(),
        });
    }
    assert!(
        !entries.is_empty(),
        "contents.txt lists not a single bundled item. The scan has become a no-op"
    );
    entries
}

/// The contents of the zip (relative to the root inside the zip, separated by `/`). Returns them
/// in landing order **without folding**.
///
/// Looking at a set would fold two sources landing in the same place into one and miss it. Some
/// checks want to see the duplication itself, so folding is left to the caller.
fn zip_destinations() -> Vec<String> {
    let mut destinations = Vec::new();
    for entry in manifest() {
        if entry.from.ends_with('/') {
            let source = common::repo_root().join(entry.from.trim_end_matches('/'));
            let prefix = entry.to.trim_end_matches('/');
            for file in files_under(&source) {
                destinations.push(format!("{prefix}/{file}"));
            }
        } else {
            destinations.push(entry.to.clone());
        }
    }
    destinations
}

/// The contents of the zip (relative to the root inside the zip, separated by `/`).
fn zip_layout() -> BTreeSet<String> {
    zip_destinations().into_iter().collect()
}

/// Landing points that appear 2 or more times. Returned in name order, without duplicates.
fn collisions(destinations: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut twice = BTreeSet::new();
    for path in destinations {
        if !seen.insert(path.clone()) {
            twice.insert(path.clone());
        }
    }
    twice.into_iter().collect()
}

/// Collects the files under a directory, relative to that directory (separated by `/`).
fn files_under(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    let entries =
        fs::read_dir(dir).unwrap_or_else(|why| panic!("cannot read {}: {why}", dir.display()));
    for entry in entries {
        let path = entry.expect("cannot read the directory entry").path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("cannot read the file name")
            .to_string();
        if path.is_dir() {
            for child in files_under(&path) {
                out.push(format!("{name}/{child}"));
            }
        } else {
            out.push(name);
        }
    }
    out.sort();
    out
}

/// The sources of bundled items exist.
#[test]
fn every_source_in_the_manifest_exists() {
    for entry in manifest() {
        if NOT_IN_REPO.contains(&entry.from.as_str()) {
            continue;
        }
        let source = common::repo_root().join(entry.from.trim_end_matches('/'));
        if entry.from.ends_with('/') {
            assert!(
                source.is_dir(),
                "the directory to bundle is missing: {} (contents.txt)",
                entry.from
            );
            assert!(
                !files_under(&source).is_empty(),
                "{} is empty. Bundling it would put nothing in",
                entry.from
            );
        } else {
            assert!(
                source.is_file(),
                "the file to bundle is missing: {} (contents.txt)",
                entry.from
            );
        }
    }
}

/// No two sources land in the same place in the zip.
///
/// When landings collide, **the one packed later overwrites the earlier one**. Even so, the
/// matching in the packaging script is done by inclusion (even with the same string twice it is
/// "included") and passes, and [`zip_layout`] is also a set, so it folds and passes — **a bundled
/// item declared in contents.txt silently vanishes from the release** (PR#1851 review P2).
#[test]
fn no_two_sources_land_on_the_same_path() {
    let destinations = zip_destinations();
    let found = collisions(&destinations);
    assert!(
        found.is_empty(),
        "2 or more sources land in the same place in the zip: {found:?} (contents.txt)"
    );
    assert!(
        destinations.len() > 5,
        "there are only {} landing points. The scan has become a no-op",
        destinations.len()
    );
}

/// The detection of collisions itself works.
///
/// The check above says only "there is no collision", so it stays green even if the detector
/// breaks.
#[test]
fn collisions_are_actually_detected() {
    let same = vec![
        "LICENSE".to_string(),
        "docs/README.md".to_string(),
        "LICENSE".to_string(),
    ];
    assert_eq!(collisions(&same), vec!["LICENSE".to_string()]);
    assert!(collisions(&["a".to_string(), "b".to_string()]).is_empty());
    // Even if it appears 3 times it is listed as 1 (the same name is not repeated).
    let thrice = vec!["x".to_string(), "x".to_string(), "x".to_string()];
    assert_eq!(collisions(&thrice), vec!["x".to_string()]);
}

/// Developer-facing material cannot be made a bundled item **on the source side**.
///
/// # Why looking only at the destination is not enough
///
/// At first this check was written with only the position inside the zip (the destination). A
/// mutation that added `docs/dev/ -> docs-dev/` to contents.txt **passed straight through** — by
/// changing the spelling of the destination, 56 developer documents go into the distribution as
/// they are. **What must not get mixed in is the contents, and the contents are decided by the
/// source.**
#[test]
fn no_developer_material_can_be_named_as_a_source() {
    let mut checked = 0usize;
    for entry in manifest() {
        if NOT_IN_REPO.contains(&entry.from.as_str()) {
            continue;
        }
        checked += 1;
        // Only user-facing material may be packed from `docs/`.
        if entry.from.starts_with("docs/") {
            assert!(
                entry.from.starts_with("docs/user/"),
                "`{}` is not user-facing. Only docs/user/ may go into the zip",
                entry.from
            );
        }
        if entry.from.starts_with("packaging/") {
            assert_eq!(
                entry.from, PACKAGING_PAYLOAD,
                "`{}` is a packaging tool, not distribution material",
                entry.from
            );
        }
        for forbidden in DEVELOPER_ONLY {
            assert!(
                !entry.from.contains(forbidden),
                "trying to bundle developer-facing material: {} (`{forbidden}`)",
                entry.from
            );
        }
    }
    assert!(
        checked > 0,
        "there is not a single source inside the repository. The scan has become a no-op"
    );
}

/// Every user document goes in without exception, and the shape of the zip is not broken.
///
/// It checks both the equality (every file of `docs/user/` is in the layout) and the negation (no
/// developer-facing spelling in the destinations; no folder other than `docs/` has been made).
/// With equality alone, extra additions go unnoticed, and with negation alone, the whole
/// user-facing set dropping out goes unnoticed.
#[test]
fn the_zip_holds_every_user_doc_and_keeps_its_shape() {
    let layout = zip_layout();

    let user_docs = files_under(&common::repo_root().join("docs").join("user"));
    assert!(
        user_docs.len() >= 5,
        "there are only {} files in docs/user/. The scan has become a no-op",
        user_docs.len()
    );
    for doc in &user_docs {
        assert!(
            layout.contains(&format!("docs/{doc}")),
            "docs/user/{doc} does not go into the zip"
        );
    }
    let in_zip = layout.iter().filter(|p| p.starts_with("docs/")).count();
    assert_eq!(
        in_zip,
        user_docs.len(),
        "docs/ in the zip has {in_zip} files, but docs/user/ has {}; they disagree",
        user_docs.len()
    );

    for path in &layout {
        // The only folder inside the zip is `docs/`. Even if a different destination name is used
        // to pack from some other place, the shape breaks here.
        if let Some((folder, _)) = path.split_once('/') {
            assert_eq!(
                folder, "docs",
                "a folder other than `docs/` is made in the zip: {path}"
            );
        }
        for forbidden in DEVELOPER_ONLY {
            assert!(
                !path.contains(forbidden),
                "developer-facing material goes into the zip: {path} (`{forbidden}`)"
            );
        }
    }
}

/// The files the distribution README names really go into the zip.
///
/// That README has no Markdown links (it is assumed to be opened from Notepad inside the zip, so
/// the relative position of a link has no meaning), so the link resolution of
/// `tests/user_docs_test.rs` does not apply at all. Code spans are looked at instead.
///
/// **Every code span is put into exactly one category, and the total is confirmed to match** —
/// if only "what looks like a path" were looked at, the moment a spelling is wrong it would fall
/// to the "does not look like a path" side and pass silently.
#[test]
fn the_distributed_readme_names_files_that_ship() {
    let layout = zip_layout();
    let readme = fs::read_to_string(common::repo_root().join("packaging").join("README.dist.md"))
        .expect("cannot read packaging/README.dist.md");

    let spans = code_spans(&readme);
    assert!(
        spans.len() > 5,
        "there are only {} code spans. The scan has become a no-op",
        spans.len()
    );

    let (mut shipped, mut runtime, mut outside, mut not_a_path) = (0, 0, 0, 0);
    let mut missing = Vec::new();
    for span in &spans {
        let normalized = span.replace('\\', "/");
        if !looks_like_a_path(span) {
            not_a_path += 1;
        } else if span.len() > 1 && span.as_bytes()[1] == b':' {
            // An absolute path such as `C:\Program Files`. Not about the inside of the zip.
            outside += 1;
        } else if CREATED_AT_RUNTIME.contains(&normalized.as_str()) {
            runtime += 1;
        } else if layout.contains(&normalized) {
            shipped += 1;
        } else {
            missing.push(span.clone());
        }
    }

    assert!(
        missing.is_empty(),
        "the distribution README points to files that do not go into the zip: {missing:?}\n\
         The list of bundled items is packaging/contents.txt"
    );
    assert_eq!(
        shipped + runtime + outside + not_a_path,
        spans.len(),
        "there are code spans left out of the categories"
    );
    assert!(
        shipped >= 5,
        "there are only {shipped} code spans pointing to bundled items. The README has stopped giving guidance"
    );
}

/// A hand-written table of the zip contents in a document: the file names are code spans in its
/// first column.
struct ZipTable {
    /// The document, relative to the repository.
    doc: &'static str,
    /// The heading of the section the table is in; the table is the first one with `header` in
    /// that section. A document can have another table with the same header (installation.md
    /// lists the files created next to the executable under `| File | Contents |` too), so the
    /// header alone does not find it. A heading, unlike the prose around the table, does not move
    /// when a paragraph is rewrapped (#3321).
    section: &'static str,
    /// The header row of the table.
    header: &'static str,
}

/// The table in the user guide (#3312).
const INSTALLATION_TABLE: ZipTable = ZipTable {
    doc: "docs/user/installation.md",
    section: "## Getting NextFiler",
    header: "| File | Contents |",
};

/// The table in the release procedure (#3319).
const RELEASE_PROCEDURE_TABLE: ZipTable = ZipTable {
    doc: "docs/dev/development/release.md",
    section: "### Contents of the distribution (#1513)",
    header: "| Bundled item (inside `nextfiler-<tag>-x64/`) | Source |",
};

/// Both zip contents tables.
const ZIP_TABLES: [&ZipTable; 2] = [&INSTALLATION_TABLE, &RELEASE_PROCEDURE_TABLE];

/// Whether `line` (trimmed) is a Markdown heading. Lines inside code fences are not passed here.
fn is_heading(line: &str) -> bool {
    let hashes = line.len() - line.trim_start_matches('#').len();
    (1..=6).contains(&hashes) && line[hashes..].starts_with(' ')
}

/// The separator row both tables have.
const ZIP_TABLE_SEPARATOR: &str = "| --- | --- |";

/// The top-level entries of the zip as `contents.txt` names them: a directory line (`docs/`) is
/// one entry, not the files inside it.
fn manifest_destinations() -> BTreeSet<String> {
    manifest().into_iter().map(|entry| entry.to).collect()
}

/// The file names in the first column of `table` within `text`, with `\` written as `/`. A cell
/// may name several (`LICENSE / ...`).
fn zip_table_names(table: &ZipTable, text: &str) -> Vec<String> {
    let doc = table.doc;
    let mut lines = text.lines().map(str::trim);
    lines
        .by_ref()
        .find(|line| *line == table.section)
        .unwrap_or_else(|| {
            panic!(
                "{doc} no longer has the section `{}` with the zip contents table",
                table.section
            )
        });
    // The table is the first one with its header before the next heading. A `#` line inside a
    // code fence is not a heading.
    let mut in_fence = false;
    lines
        .by_ref()
        .find(|line| {
            if line.starts_with("```") {
                in_fence = !in_fence;
            } else if !in_fence && is_heading(line) {
                panic!(
                    "the section `{}` of {doc} no longer has the zip contents table",
                    table.section
                );
            }
            !in_fence && *line == table.header
        })
        .unwrap_or_else(|| {
            panic!(
                "the section `{}` of {doc} no longer has the zip contents table",
                table.section
            )
        });
    // The header and the separator have to be the two-column ones: with a separator of another
    // width, GitHub does not render the rows as a table at all, and the names below would still
    // read the same (PR#3318 review). A header row with other columns is not found above.
    assert_eq!(
        lines.next(),
        Some(ZIP_TABLE_SEPARATOR),
        "the zip contents table of {doc} no longer has its two-column separator row"
    );
    let mut names = Vec::new();
    // GitHub keeps a table going until a blank line, so a row written without the leading pipe
    // is still rendered as a row; stopping at the first such line would leave it out of the
    // comparison (PR#3320 review). Read up to the blank line and reject that form.
    for row in lines.take_while(|line| !line.is_empty()) {
        assert!(
            row.starts_with('|'),
            "a row of the zip contents table of {doc} does not start with `|`: {row}"
        );
        let first = row.trim_start_matches('|').split('|').next().unwrap_or("");
        let spans = code_spans(first);
        // A row whose names are not code would drop out of the comparison and pass, however wrong
        // it is (PR#3318 review).
        assert!(
            !spans.is_empty(),
            "a row of the zip contents table of {doc} names no file in code: {row}"
        );
        names.extend(spans.iter().map(|span| span.replace('\\', "/")));
    }
    names
}

/// The text of the document `table` is in.
fn zip_table_doc(table: &ZipTable) -> String {
    let doc = table.doc;
    fs::read_to_string(common::repo_root().join(doc))
        .unwrap_or_else(|e| panic!("cannot read {doc}: {e}"))
}

/// The table names each entry of `contents.txt` once, and nothing else.
fn assert_zip_table_matches_manifest(table: &ZipTable) {
    assert_zip_table_text_matches_manifest(table, &zip_table_doc(table));
}

/// [`assert_zip_table_matches_manifest`] on `text` in place of the document.
fn assert_zip_table_text_matches_manifest(table: &ZipTable, text: &str) {
    let doc = table.doc;
    let listed = zip_table_names(table, text);
    assert!(
        listed.len() >= 5,
        "only {} names were read from the contents table of {doc}. The scan has become a no-op",
        listed.len()
    );
    let names: BTreeSet<String> = listed.iter().cloned().collect();
    assert_eq!(
        names.len(),
        listed.len(),
        "the contents table of {doc} names an entry twice: {listed:?}"
    );
    let packed = manifest_destinations();
    let not_in_table: Vec<_> = packed.difference(&names).collect();
    let not_packed: Vec<_> = names.difference(&packed).collect();
    assert!(
        not_in_table.is_empty() && not_packed.is_empty(),
        "the contents table of {doc} disagrees with packaging/contents.txt\n\
         in the zip but not in the table: {not_in_table:?}\n\
         in the table but not in the zip: {not_packed:?}"
    );
}

/// The contents table of `docs/user/installation.md` lists exactly what `contents.txt` packs
/// (#3312).
///
/// The table is a second, hand-written list of the zip, and it went stale once: `CHANGELOG.md`
/// and `SBOM.cdx.json` were in the zip but not in the table (#3307).
#[test]
fn the_installation_guide_lists_every_zip_entry() {
    assert_zip_table_matches_manifest(&INSTALLATION_TABLE);
}

/// The contents table of `docs/dev/development/release.md` lists exactly what `contents.txt`
/// packs (#3319): the third hand-written list of the zip.
#[test]
fn the_release_procedure_lists_every_zip_entry() {
    assert_zip_table_matches_manifest(&RELEASE_PROCEDURE_TABLE);
}

/// `text` with the prose of `table`'s section (the lines between its heading and the table)
/// rewrapped: `one_line` joins each paragraph into one line, otherwise every word gets a line. The
/// blank lines after the heading and before the table stay. Also returns whether the prose
/// changed: prose already in one line per paragraph is unchanged by `one_line`.
fn rewrap_zip_table_prose(table: &ZipTable, text: &str, one_line: bool) -> (String, bool) {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.trim() == table.section)
        .expect("the section heading is in the document")
        + 1;
    let end = start
        + lines[start..]
            .iter()
            .position(|line| line.trim() == table.header)
            .expect("the table is in its section");
    // Only the lines from the first to the last non-blank one are rewrapped.
    let blank = |line: &&str| line.trim().is_empty();
    let first = start
        + lines[start..end]
            .iter()
            .position(|line| !blank(line))
            .expect("the section has prose before the table");
    let last = end
        - lines[start..end]
            .iter()
            .rev()
            .position(|line| !blank(line))
            .expect("the section has prose before the table");
    let prose = lines[first..last].join("\n");
    let rewrapped = prose
        .split("\n\n")
        .map(|paragraph| {
            let words: Vec<&str> = paragraph.split_whitespace().collect();
            words.join(if one_line { " " } else { "\n" })
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let changed = rewrapped != prose;
    let mut out: Vec<String> = lines[..first].iter().map(|s| s.to_string()).collect();
    out.push(rewrapped);
    out.extend(lines[last..].iter().map(|s| s.to_string()));
    (out.join("\n"), changed)
}

/// Rewrapping the paragraphs above either table does not lose it (#3321): the table used to be
/// found by the exact text of the line before it, the second line of a wrapped sentence in
/// release.md.
#[test]
fn zip_tables_survive_rewrapping() {
    for table in ZIP_TABLES {
        let text = zip_table_doc(table);
        let names = zip_table_names(table, &text);
        // Either form may leave the prose as it is (one line per paragraph already is the first
        // form), but not both, or the document would only be compared with itself (PR#3322
        // review).
        let mut any_changed = false;
        for one_line in [true, false] {
            let (rewrapped, changed) = rewrap_zip_table_prose(table, &text, one_line);
            any_changed |= changed;
            assert_eq!(
                zip_table_names(table, &rewrapped),
                names,
                "rewrapping the prose above the zip contents table of {} changed what is read",
                table.doc
            );
        }
        assert!(
            any_changed,
            "no rewrap changed the prose above the zip contents table of {}",
            table.doc
        );
    }
}

/// A row removed from either table still fails the comparison (#3321).
#[test]
fn a_missing_zip_table_row_is_caught() {
    for table in ZIP_TABLES {
        let text = zip_table_doc(table);
        let row = "| `nextfiler.exe` |";
        // The first such row after the section heading; release.md has the executable in another
        // table too.
        let section = text
            .find(table.section)
            .unwrap_or_else(|| panic!("{} has no section `{}`", table.doc, table.section));
        let at = section
            + text[section..]
                .find(&format!("\n{row}"))
                .unwrap_or_else(|| panic!("{} has no `nextfiler.exe` row", table.doc))
            + 1;
        let row_end = text[at..]
            .find('\n')
            .map_or(text.len(), |offset| at + offset + 1);
        let without = format!("{}{}", &text[..at], &text[row_end..]);
        let result = std::panic::catch_unwind(|| {
            assert_zip_table_text_matches_manifest(table, &without);
        });
        assert!(
            result.is_err(),
            "the zip contents table of {} passed without its `nextfiler.exe` row",
            table.doc
        );
    }
}

/// With the zip contents table gone from its section, the table with the same header in a later
/// section of installation.md (the files created next to the executable) is not read in its
/// place (#3321).
#[test]
#[should_panic(expected = "no longer has the zip contents table")]
fn a_zip_table_is_not_taken_from_another_section() {
    let text = zip_table_doc(&INSTALLATION_TABLE);
    let first = text
        .find(INSTALLATION_TABLE.header)
        .expect("installation.md has the header");
    assert!(
        text[first + 1..].contains(INSTALLATION_TABLE.header),
        "installation.md no longer has a second table with the same header; this test checks nothing"
    );
    // Drop the first table: its header and every row up to the blank line after it.
    let end = text[first..]
        .find("\n\n")
        .map_or(text.len(), |offset| first + offset);
    let without = format!("{}{}", &text[..first], &text[end..]);
    zip_table_names(&INSTALLATION_TABLE, &without);
}

/// The parts enclosed in backticks.
fn code_spans(text: &str) -> Vec<String> {
    let mut spans = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('`') else {
            break;
        };
        spans.push(after[..close].to_string());
        rest = &after[close + 1..];
    }
    spans
}

/// Whether the spelling seems to point to the location of a file.
///
/// One that contains a separator or ends in an extension that appears among the bundled items.
/// `F1` and `Esc` drop out here.
fn looks_like_a_path(span: &str) -> bool {
    span.contains('\\')
        || span.contains('/')
        || [".exe", ".md", ".toml", ".example"]
            .iter()
            .any(|extension| span.ends_with(extension))
}

/// The packaging script stops the release on a dependency advisory (#3203), with the one
/// version of the tool that the script pins (#3264).
///
/// The gate lives in the script that makes the artifact, so no release goes around it. If it were dropped from the script, or if `deny.toml` were removed (cargo-deny would then fall back
/// to its defaults, which accept unsound transitive crates), releases would ship known
/// vulnerabilities without anything turning red.
#[test]
fn the_packaging_script_runs_the_supply_chain_gate() {
    let root = common::repo_root();
    let script = fs::read_to_string(root.join("packaging/package_release.ps1"))
        .expect("cannot read package_release.ps1");
    let policy = fs::read_to_string(root.join("deny.toml")).expect("cannot read deny.toml");

    // Only the invocation itself counts (a line that calls cargo with the call operator `&`,
    // possibly capturing its output): the same words in the help block or in a commented-out
    // line must not pass.
    let invocation = |needles: &[&str]| {
        script.lines().position(|line| {
            let line = line.trim_start();
            !line.starts_with('#')
                && line.contains("& cargo")
                && needles.iter().all(|needle| line.contains(needle))
        })
    };
    let gate = invocation(&["cargo deny", "check advisories bans sources"]).expect(
        "package_release.ps1 no longer runs `cargo deny ... check advisories bans sources`",
    );
    // The gate has to come before anything is packed; a check after `Compress-Archive` would
    // leave the zip behind for whoever uploads it by hand.
    let pack = script
        .lines()
        .position(|line| line.trim_start().starts_with("Compress-Archive"))
        .expect("package_release.ps1 no longer packs with Compress-Archive");
    assert!(
        gate < pack,
        "the supply-chain gate runs after the zip is made"
    );
    // What is packed must be built from the lock the gate checked, by the script itself (PR#3210
    // review). An exe left in target/release by an older build, or one passed in from elsewhere,
    // would ship the dependencies the gate never saw.
    let build = invocation(&["cargo build", "--release", "--locked"])
        .expect("package_release.ps1 no longer builds the release itself with --locked");
    assert!(
        gate < build && build < pack,
        "package_release.ps1 must run the gate, then build, then pack"
    );
    assert!(
        !script.contains("[string]$ExePath") && !script.contains("[string]$GeneratorPath"),
        "package_release.ps1 accepts an executable from outside its own build again"
    );
    // The artifact paths come from Cargo's report of that build: with CARGO_TARGET_DIR,
    // build.target-dir or build.target the output is elsewhere, and a guessed target\release path
    // would find the previous build's exe (second PR#3210 review).
    assert!(
        invocation(&["cargo build", "--message-format=json"]).is_some(),
        "package_release.ps1 no longer reads the artifact paths from Cargo's build messages"
    );
    assert!(
        !script.contains(r"target\release\nextfiler.exe")
            && !script.contains(r"target\release\gen_third_party_licenses.exe"),
        "package_release.ps1 guesses where Cargo put the executables again"
    );
    // The pin: one exact version, compared before the gate runs, with no skip.
    let pinned = script
        .lines()
        .find_map(|line| {
            line.strip_prefix("$CargoDenyVersion = '")?
                .strip_suffix('\'')
        })
        .expect("package_release.ps1 no longer pins cargo-deny in $CargoDenyVersion");
    assert!(
        pinned.split('.').count() == 3 && pinned.split('.').all(|n| n.parse::<u32>().is_ok()),
        "the pinned cargo-deny version is not an exact one: {pinned}"
    );
    let compare = script
        .lines()
        .position(|line| line.contains("-cne \"cargo-deny $CargoDenyVersion\""))
        .expect("package_release.ps1 no longer refuses another version of cargo-deny");
    assert!(
        compare < gate,
        "the version of cargo-deny is compared after the gate ran"
    );
    assert!(
        script.contains("cargo install --locked cargo-deny --version $CargoDenyVersion"),
        "package_release.ps1 no longer says how to install the pinned cargo-deny"
    );
    for doc in ["release.md", "supply_chain.md"] {
        let text = fs::read_to_string(root.join("docs/dev/development").join(doc))
            .unwrap_or_else(|e| panic!("cannot read {doc}: {e}"));
        assert!(
            !text.contains(pinned) && !text.contains("cargo-deny --version"),
            "{doc} repeats the cargo-deny version; package_release.ps1 is the one place"
        );
    }

    // The search for personal values (#3266): before the build, in every release, and stopping
    // it. The lines are adjacent so that nothing can come between the run and its exit code.
    let search = invocation(&[
        "cargo test",
        "--locked",
        "--test publishing_test -- --include-ignored | Out-Host",
    ])
    .expect("package_release.ps1 no longer searches for personal values");
    let lines: Vec<&str> = script.lines().map(str::trim).collect();
    assert_eq!(lines[search - 1], "if (-not $trial) {");
    assert_eq!(lines[search + 1], "if ($LASTEXITCODE -ne 0) {");
    assert!(lines[search + 2].starts_with("throw "));
    assert!(gate < search && search < build);
    // Without the scan itself the command would pass on the other tests of the file.
    let test = fs::read_to_string(root.join("tests/publishing_test.rs"))
        .expect("cannot read publishing_test.rs")
        .replace("\r\n", "\n");
    let (before, scan) = test
        .split_once("\nfn no_personal_identifiers_remain_in_the_tree() {")
        .expect("the search for personal values is gone");
    assert!(before[before.len() - 400..].contains("\n#[test]\n#[ignore = "));
    let body = scan.split_once("\n}").expect("the end of the test").0;
    assert!(body.contains("load(&path, EXPECTED_ENTRIES)") && body.contains("check(&entries"));

    let policy: toml::Table = toml::from_str(&policy).expect("deny.toml is not valid TOML");
    for (table, key, expected) in [
        ("advisories", "unsound", "all"),
        ("advisories", "unmaintained", "all"),
        ("advisories", "yanked", "deny"),
        ("sources", "unknown-git", "deny"),
        ("sources", "unknown-registry", "deny"),
    ] {
        let value = policy
            .get(table)
            .and_then(|t| t.get(key))
            .and_then(|v| v.as_str());
        assert_eq!(
            value,
            Some(expected),
            "deny.toml no longer sets `[{table}] {key} = \"{expected}\"`; \
             the gate would let that class of problem through"
        );
    }
}

/// The packaging script remaps the build machine's paths out of the executable (#3239).
///
/// Without the remap, panic locations carry `<CARGO_HOME>\registry\src\...` and
/// `<sysroot>\lib\rustlib\src\rust\...`, which publish the releaser's user name (492 places in
/// v0.1.1). The script has the executable checked for those paths (and %USERPROFILE%, #3242), and
/// this test is the only thing that runs on every PR: dropping the `--config` from the build, or
/// moving the flags into `RUSTFLAGS` (which replaces the rustflags of .cargo/config.toml, CFG and
/// CET included), would otherwise surface only at release time.
#[test]
fn the_packaging_script_remaps_the_build_machine_paths() {
    let root = common::repo_root();
    let script = fs::read_to_string(root.join("packaging/package_release.ps1"))
        .expect("cannot read package_release.ps1");
    let code: Vec<&str> = script
        .lines()
        .map(str::trim_start)
        .filter(|line| !line.starts_with('#'))
        .collect();
    let has = |needles: &[&str]| {
        code.iter()
            .any(|line| needles.iter().all(|needle| line.contains(needle)))
    };

    assert!(
        has(&["& cargo build", "--release", "--config $remapConfig"]),
        "the release build of package_release.ps1 no longer passes the path remap through --config"
    );
    assert!(
        has(&["$remapToml =", "[target.'cfg(windows)']", "rustflags = ["]),
        "the remap no longer goes into a target rustflags table, which Cargo joins with \
         .cargo/config.toml"
    );
    assert!(
        has(&["--remap-path-prefix=$cargoHome=/cargo"]),
        "package_release.ps1 no longer remaps CARGO_HOME"
    );
    assert!(
        has(&[
            "--remap-path-prefix=",
            r"lib\rustlib\src\rust",
            "=/rustc/$commitHash"
        ]),
        "package_release.ps1 no longer remaps the sysroot's rust-src"
    );
    assert!(
        !has(&["$env:RUSTFLAGS"]) && !has(&["$env:CARGO_ENCODED_RUSTFLAGS"]),
        "package_release.ps1 sets RUSTFLAGS, which replaces the rustflags of .cargo/config.toml"
    );
    // An inherited RUSTFLAGS makes Cargo ignore the remap, and one that carries `+crt-static`
    // passes the CRT check (PR#3253 review), so the script has to refuse it before building.
    assert!(
        has(&["foreach ($name in @('RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS'))"])
            && has(&["Test-Path -LiteralPath \"Env:$name\""]),
        "package_release.ps1 no longer stops when RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS is set"
    );
    // rustc's remap does not reach C: a C `assert` embeds `__FILE__` under CARGO_HOME as UTF-16
    // unless MSVC trims it (xz in the former lzma-sys did; liblzma-sys builds with NDEBUG, #3208).
    assert!(
        has(&["$trimFlags = @($trimPrefixes", "\"/d1trimfile:$_\\\""])
            && has(&["$trimPrefixes = @($cargoHome)"])
            && has(&["$env:CFLAGS =", "$trimFlag"])
            && has(&["$env:CXXFLAGS =", "$trimFlag"]),
        "package_release.ps1 no longer trims CARGO_HOME from __FILE__ in the C/C++ dependencies"
    );
    // aws-lc-sys compiles its sources by their 8.3 short path, which the long prefix does not
    // match (#3353): the short form of CARGO_HOME is trimmed too.
    assert!(
        has(&["GetFolder($cargoHome).ShortPath"]) && has(&["$trimPrefixes =", "$cargoHomeShort"]),
        "package_release.ps1 no longer trims the 8.3 short form of CARGO_HOME"
    );
    // Every element of a short path is shortened, so a long user name escapes the long forms the
    // gate looks for: the short forms are looked for too.
    assert!(
        has(&[
            "check_release_exe.ps1",
            "-ForbiddenPath",
            "$cargoHomeShort",
            "$userProfileShort"
        ]),
        "package_release.ps1 no longer checks the executable for the 8.3 short build-machine paths"
    );
    // A compiler other than the one whose sysroot was remapped (`build.rustc`) leaves rust-src
    // paths behind, and a path under the profile can be neither CARGO_HOME nor the sysroot, so the
    // script hands all of them to the executable gate (check_release_exe.ps1 does the scan).
    assert!(
        has(&[
            "check_release_exe.ps1",
            "-ForbiddenPath",
            "$cargoHome",
            "$sysroot",
            r"lib\rustlib\src\rust",
            "$env:USERPROFILE"
        ]),
        "package_release.ps1 no longer checks the executable for unremapped build-machine paths"
    );
}

/// The packaging script runs the executable gate after the build and before packing (#3242).
///
/// The gate refuses an exe without the exploit mitigations, with a wrong DependentLoadFlags, with
/// a manifest that does not declare `asInvoker`, or that still holds a build-machine path. After
/// `Compress-Archive` it would leave the zip behind for whoever uploads by hand; before the build
/// it would check the previous build's exe. tests/release_exe_gate_test.rs proves that each check
/// fails on a broken input; this proves the script actually calls them.
#[test]
fn the_packaging_script_gates_the_executable_before_packing() {
    let root = common::repo_root();
    let script = fs::read_to_string(root.join("packaging/package_release.ps1"))
        .expect("cannot read package_release.ps1");
    let position = |needle: &str| {
        script.lines().position(|line| {
            let line = line.trim_start();
            !line.starts_with('#') && line.contains(needle)
        })
    };
    let gate = position("& (Join-Path $PSScriptRoot 'check_release_exe.ps1')")
        .expect("package_release.ps1 no longer calls check_release_exe.ps1");
    let build = position("& cargo build").expect("package_release.ps1 no longer builds");
    let pack = position("Compress-Archive").expect("package_release.ps1 no longer packs");
    assert!(
        build < gate && gate < pack,
        "package_release.ps1 must build, then run the executable gate, then pack"
    );
    assert!(
        script
            .lines()
            .nth(gate)
            .is_some_and(|line| line.contains("-ExePath $ExePath")),
        "the executable gate is not run on the exe of this build"
    );
}

/// The packaging script prints the SHA-256 of both assets (#3242), so the releaser can compare
/// them with what was uploaded (publish_release.ps1).
#[test]
fn the_packaging_script_prints_the_sha256_of_both_assets() {
    let root = common::repo_root();
    let script = fs::read_to_string(root.join("packaging/package_release.ps1"))
        .expect("cannot read package_release.ps1");
    let code: Vec<&str> = script
        .lines()
        .map(str::trim_start)
        .filter(|line| !line.starts_with('#'))
        .collect();
    assert!(
        code.iter()
            .any(|line| line.contains("Get-FileHash") && line.contains("SHA256")),
        "package_release.ps1 no longer computes a SHA-256"
    );
    assert!(
        code.iter()
            .any(|line| line.contains("$zipPath") && line.contains("$standaloneExe")),
        "package_release.ps1 does not print the SHA-256 of both the zip and the standalone exe"
    );
}

/// The packaging script refuses an executable that is not x64 (PR#3210 review).
///
/// It packs the exe at the path Cargo reports, so a `build.target` in the releasing machine's
/// Cargo config could hand it an ARM64 build, which the PE32+ and CRT checks accept. The zip is
/// named `-x64`, so the COFF `Machine` field has to be AMD64.
#[test]
fn the_packaging_script_requires_an_x64_executable() {
    let root = common::repo_root();
    let script = fs::read_to_string(root.join("packaging/package_release.ps1"))
        .expect("cannot read package_release.ps1");
    let gate = fs::read_to_string(root.join("packaging/check_release_exe.ps1"))
        .expect("cannot read check_release_exe.ps1");
    let is_code = |line: &&str| !line.trim_start().starts_with('#');
    assert!(
        gate.lines()
            .filter(is_code)
            .any(|line| line.contains("$machine -ne 0x8664")),
        "check_release_exe.ps1 no longer checks that the executable is x64 (COFF Machine 0x8664)"
    );
    assert!(
        script
            .lines()
            .filter(is_code)
            .any(|line| line.contains("check_release_exe.ps1")),
        "package_release.ps1 no longer runs the executable gate, which holds the x64 check"
    );
}

/// The release procedure goes through the two scripts, and they agree on the names (#3264).
///
/// What publish_release.ps1 does with the assets is run in tests/release_publish_test.rs. Here: the
/// document tells the releaser to run those scripts, in order and with the tag, and gives no
/// command that uploads or publishes around them. Only the commands in code blocks count.
#[test]
fn the_release_procedure_and_the_scripts_agree() {
    let root = common::repo_root();
    let read = |path: &str| {
        fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("cannot read {path}: {e}"))
    };
    let procedure = read("docs/dev/development/release.md");
    let package = read("packaging/package_release.ps1");
    let publish = read("packaging/publish_release.ps1");

    let mut in_block = false;
    let mut commands: Vec<&str> = Vec::new();
    for line in procedure.lines().map(str::trim) {
        if line.starts_with("```") {
            in_block = !in_block;
        } else if in_block {
            commands.push(line);
        }
    }
    let position = |needles: &[&str]| {
        commands
            .iter()
            .position(|line| needles.iter().all(|needle| line.contains(needle)))
            .unwrap_or_else(|| panic!("release.md has no command with {needles:?}"))
    };
    let steps = [
        position(&["git push origin v"]),
        position(&["git worktree add --detach"]),
        position(&["pwsh packaging/package_release.ps1 -Version v"]),
        position(&[
            "pwsh packaging/publish_release.ps1 -Version v",
            "-NotesFile",
        ]),
        position(&["pwsh packaging/publish_release.ps1 -Version v", "-Publish"]),
    ];
    assert!(
        steps.is_sorted(),
        "the release steps are out of order in release.md: {steps:?}"
    );
    // The same words outside code blocks would be followed just as well.
    for direct in ["gh release create", "gh release upload", "gh release edit"] {
        assert!(
            !procedure.contains(direct),
            "release.md tells the releaser to run `{direct}` directly, around the verification"
        );
    }

    assert!(
        package.contains("\"nextfiler-$Version-x64\"")
            && publish.contains("$zipName = \"nextfiler-$Version-x64.zip\""),
        "package_release.ps1 and publish_release.ps1 disagree on the name of the zip"
    );
    assert!(
        package.contains("Join-Path $OutDir 'nextfiler.exe'")
            && publish.contains("$exeName = 'nextfiler.exe'"),
        "the exe is no longer attached alone. \
         Existing users operate by swapping the exe (docs/user/installation.md)"
    );
    assert!(
        package.contains("\"$stageName.sha256\"")
            && publish.contains("\"nextfiler-$Version-x64.sha256\""),
        "package_release.ps1 and publish_release.ps1 disagree on the name of the digest record"
    );
    let folder = r"'target\release\package'";
    assert!(
        package.contains(folder) && publish.contains(folder),
        "package_release.ps1 and publish_release.ps1 disagree on the output folder"
    );
    assert!(
        package.contains("contents.txt"),
        "package_release.ps1 does not read contents.txt. \
         The list of bundled items is split into 2 places"
    );
    // A workflow in .github/workflows would be a second route (decision of #3264).
    assert!(
        !root.join(".github/workflows").exists(),
        "a GitHub Actions workflow is back"
    );
}

/// A release build checks its checkout before building and again before recording the digests, and
/// a trial cannot be mistaken for a release (#3264).
#[test]
fn the_packaging_script_checks_the_source_of_a_release() {
    let script = fs::read_to_string(common::repo_root().join("packaging/package_release.ps1"))
        .expect("cannot read package_release.ps1");
    let lines: Vec<&str> = script.lines().map(str::trim_start).collect();
    let at = |needle: &str| {
        lines
            .iter()
            .position(|line| !line.starts_with('#') && line.contains(needle))
            .unwrap_or_else(|| panic!("package_release.ps1 has no `{needle}`"))
    };
    let first = at("$commit = & (Join-Path $PSScriptRoot 'check_release_source.ps1')");
    let second = at("$commitAfter = & (Join-Path $PSScriptRoot 'check_release_source.ps1')");
    assert!(first < at("& cargo build"), "the checkout is checked late");
    assert_eq!(lines[first - 1], "if (-not $trial) {");
    assert!(
        at("Compress-Archive") < second && second < at("Set-Content -LiteralPath $digestRecord"),
        "the checkout is not checked again before the digests are recorded"
    );
    at("$trial = -not $Version");
    at("+ '-trial'");
    at("$trial ? 'target\\release\\package-trial'");
}
