//! Invariants in preparation for publishing (#1511).
//!
//! There are 3 things to guard. All of them are properties of the kind "a person writes it and a
//! person makes it stale", so they are guarded by machine.
//!
//! 1. **The license spelling exists in only one place** — the `license` of `Cargo.toml`, the
//!    heading of `LICENSE`, and the license section of `README.md` write the same single fact 3
//!    ways. When #1511 was filed all 3 were empty (`README.md` was still `[Your License]`,
//!    `LICENSE` was absent, and `Cargo.toml` had no `license` field), and as a ripple effect
//!    **the About dialog (#1838) and bundling the migemo dictionary (#864) could not be decided**.
//!    If only one of them is rewritten after they were once aligned, the same kind of ripple
//!    silently returns.
//! 2. **No value that points to an individual developer is in the tree** (#1511, #3266) — when
//!    such values were first removed, the Issue listed only 11 of 20 places; the rest were copies
//!    in other files. As long as they are recounted by eye the same miss occurs, so the values
//!    themselves are given to the check, **from a file outside the repository**.
//! 3. **The runtime dependencies can be satisfied with permissive licenses alone** (#1837) — the
//!    GPL-3.0 `noalloc` sat **2 levels below** `hadris-iso` → `hadris-common`, and was
//!    incompatible with a binary distributed under MIT. It is at a position that does not show up
//!    by looking only at direct dependencies, so the whole transitive reachable set is counted.
//!    The judgment uses the **allowlist** [`PERMISSIVE_LICENSES`], and an identifier not in the
//!    table falls to the failing side (the same logic as "Why there are no exclusions" below).
//!    It also checks that the number of crates declared by [`THIRD-PARTY-NOTICES.md`] matches the
//!    actual number — that table goes stale every time a dependency is added, and nobody can see
//!    that it has gone stale.
//!
//! [`THIRD-PARTY-NOTICES.md`]: ../THIRD-PARTY-NOTICES.md
//!
//! # Why the values are not here
//!
//! This repository is public: a value written here in any form (split or hashed included) would
//! publish what the check exists to keep out. [`common::personal_values`] reads them from a local
//! file, and this file knows only how many there are ([`EXPECTED_ENTRIES`]). It also means that no
//! file has to be excluded from the scan.
//!
//! The scan is `#[ignore]`d: without the values it could only fail or silently pass. `cargo test`
//! shows it as ignored, and the required step before a push and before a release is
//!
//! ```text
//! cargo test --test publishing_test -- --include-ignored
//! ```
//!
//! which **fails when the values are missing, unreadable, empty or malformed, or when an entry is
//! missing**. It names no test, so that a rename cannot make it run nothing. The logic is covered
//! with made-up values by ordinary tests. See `docs/dev/development/publishing.md`.
//!
//! # Why only "the files that go into the repository" are looked at
//!
//! The population of the scan is [`common::tracked_files`] (`git ls-files --cached --others
//! --exclude-standard`), and it **does not walk the disk naively**. What is `.gitignore`d is not
//! published, and `config.toml` (each user's real data) and `.agent/` **legitimately hold personal
//! values**, so mixing them in would turn the check red on a "correct state".
//!
//! It is not narrowed to tracked files only, so as not to drop a new file before `git add`.

mod common;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;

use common::personal_values::{self, check, load, parse, values_path};
use nextfiler::third_party_licenses::{PERMISSIVE_LICENSES, read_license, runtime_dependencies};

/// The `license` of `Cargo.toml`. It is baked in at build time, so this is the single source.
const LICENSE_ID: &str = env!("CARGO_PKG_LICENSE");

/// The number of entries the values file must hold. Raise it together with adding an entry: the
/// count is what turns a lost entry red.
const EXPECTED_ENTRIES: usize = 3;

/// No value that points to an individual developer remains in the tree.
#[test]
#[ignore = "needs the values file outside the repository; run `cargo test --test publishing_test -- --include-ignored` (docs/dev/development/publishing.md)"]
fn no_personal_identifiers_remain_in_the_tree() {
    let result = values_path(
        std::env::var_os(personal_values::PATH_VARIABLE),
        std::env::var_os("USERPROFILE"),
    )
    .and_then(|path| load(&path, EXPECTED_ENTRIES));
    let entries = match result {
        Ok(entries) => entries,
        Err(why) => panic!(
            "the personal values could not be checked: {why}. \
             See \"Personal values\" in docs/dev/development/publishing.md"
        ),
    };
    let files: Vec<String> = common::tracked_files()
        .iter()
        .map(|path| common::rel(path))
        .collect();
    let root = common::repo_root();
    if let Err(report) = check(&entries, &files, |rel| fs::read(root.join(rel))) {
        panic!("a personal value is in the tree, or the scan is incomplete:\n{report}");
    }
}

// The logic of the scan, with made-up values ("quuxel" etc. point to nobody).

const MADE_UP: &str = r#"
[[entry]]
id = 1
value = "QuuxEl"
allowed_within = ["quuxelberg-public", "quuxelberg"]

[[entry]]
id = 2
value = "zorbington"
allowed_within = []
"#;

/// Runs the scan of [`MADE_UP`] over in-memory files.
fn scan(files: &[(&str, &[u8])]) -> Result<(), String> {
    let entries = parse(MADE_UP, 2)?;
    let names: Vec<String> = files.iter().map(|(name, _)| name.to_string()).collect();
    check(&entries, &names, |rel| {
        files
            .iter()
            .find(|(name, _)| *name == rel)
            .map(|(_, bytes)| bytes.to_vec())
            .ok_or_else(|| std::io::ErrorKind::NotFound.into())
    })
}

/// A use of both permitted words, which the scan requires.
const PERMITTED: (&str, &[u8]) = ("notice.md", b"Quuxelberg and quuxelberg-PUBLIC");

/// No part of `message` is a made-up value.
fn assert_discloses_nothing(message: &str) {
    let lowered = message.to_ascii_lowercase();
    for value in ["quux", "zorb"] {
        assert!(!lowered.contains(value), "a value is in the message");
    }
}

fn parse_error(text: &str, expected: usize) -> String {
    let message = parse(text, expected).err().expect("must be refused");
    assert_discloses_nothing(&message);
    message
}

/// Every entry is found regardless of case, and reported by place and number only.
#[test]
fn the_scan_finds_each_value_and_does_not_print_it() {
    scan(&[PERMITTED]).expect("permitted words alone are no violation");
    for (text, expected) in [
        ("a\nuser quuxel", "a.rs:2: entry 1\n"),
        ("QUUXEL", "a.rs:1: entry 1\n"),
        ("x\n\nZorBington.example", "a.rs:3: entry 2\n"),
        // Next to a permitted word, and as the start of a different longer word.
        ("quuxelberg quuxel", "a.rs:1: entry 1\n"),
        ("quuxelb", "a.rs:1: entry 1\n"),
    ] {
        let report = scan(&[PERMITTED, ("a.rs", text.as_bytes())]).expect_err(expected);
        assert_eq!(report.trim_start(), expected);
        assert_discloses_nothing(&report);
    }
    // A path is published too. It is masked in the report.
    let report = scan(&[PERMITTED, ("dir/Zorbington.txt", b"")]).expect_err("the path");
    assert!(report.contains("dir/**********.txt: entry 2 (in the path)"));
    assert_discloses_nothing(&report);
}

/// Values that overlap are masked as a whole, whatever their order.
#[test]
fn overlapping_values_in_a_path_are_masked_as_a_whole() {
    let entry = |id: usize, value: &str| {
        format!("[[entry]]\nid = {id}\nvalue = \"{value}\"\nallowed_within = []\n")
    };
    for (first, second, path, masked) in [
        ("quux", "quuxel", "d/QuuxEl.txt", "d/******.txt"),
        ("quuxel", "quux", "d/QuuxEl.txt", "d/******.txt"),
        ("quuxel", "elzorb", "quuxelzorb", "**********"),
        // Overlapping itself.
        ("zozo", "quux", "zozozo", "******"),
    ] {
        let entries =
            parse(&(entry(1, first) + &entry(2, second)), 2).unwrap_or_else(|why| panic!("{why}"));
        let report = check(&entries, &[path.to_string()], |_| Ok(Vec::new())).expect_err(path);
        assert!(report.contains(&format!("{masked}: entry 1")), "{masked}");
        assert_discloses_nothing(&report);
    }
}

/// The permitted words are erased from the longer one first, and each has to be in use.
#[test]
fn a_permitted_word_must_occur_in_the_tree() {
    let report = scan(&[("a.md", b"quuxelberg")]).expect_err("the longer word is unused");
    assert!(report.contains("entry 1: permitted word 1 is not in the tree"));
    assert_discloses_nothing(&report);
    // Its use inside the longer one does not count: the longer one is erased first.
    let report = scan(&[("a.md", b"quuxelberg-public")]).expect_err("the shorter word is unused");
    assert!(report.contains("entry 1: permitted word 2 is not in the tree"));
    // Nor does a use in a path alone.
    assert!(scan(&[("quuxelberg/quuxelberg-public", b"")]).is_err());
}

/// What cannot be scanned is not passed over.
#[test]
fn an_unreadable_file_does_not_pass() {
    for bytes in [&b"PK\0"[..], &b"\xff\xfe"[..]] {
        let report = scan(&[PERMITTED, ("src/a.bin", bytes)]).expect_err("an unexpected binary");
        assert!(report.contains("src/a.bin: cannot be read as text"));
        scan(&[PERMITTED, ("tests/fixtures/a.zip", bytes)]).expect("an expected binary");
    }
    let entries = parse(MADE_UP, 2).unwrap_or_else(|why| panic!("{why}"));
    let denied = |_: &str| Err(std::io::ErrorKind::PermissionDenied.into());
    let report = check(&entries, &["zorbington.rs".to_string()], denied).expect_err("unreadable");
    assert_discloses_nothing(&report);
    assert!(check(&entries, &[], denied).is_err(), "an empty tree");
}

/// A broken values file is refused, and the message does not quote it.
#[test]
fn a_malformed_values_file_is_refused() {
    for text in ["", "  \n", "# comment only", "entry = []", "entry = 1"] {
        parse_error(text, 2);
    }
    assert!(parse_error("[[entry]]\nid = 1\nvalue = \"zorbington", 1).contains("not valid TOML"));
    // A lost or an extra entry.
    parse_error(MADE_UP, 1);
    parse_error(MADE_UP, 3);
    assert!(parse_error("zorb = 1", 0).contains("top-level key"));

    let one = |body: &str| parse_error(&format!("[[entry]]\n{body}"), 1);
    const VALUE: &str = "value = \"zorbington\"\n";
    for (body, expected) in [
        (format!("id = 1\n{VALUE}"), "`allowed_within` is missing"),
        (format!("id = 2\n{VALUE}allowed_within = []"), "`id` must"),
        (format!("{VALUE}allowed_within = []"), "`id` must"),
        ("id = 1\nallowed_within = []".into(), "`value` is missing"),
        (
            "id = 1\nvalue = 5\nallowed_within = []".into(),
            "`value` is missing",
        ),
        (
            format!("id = 1\n{VALUE}allowed_within = []\nzorb = 1"),
            "unknown key",
        ),
        (
            format!("id = 1\n{VALUE}allowed_within = [1]"),
            "not a string",
        ),
        (
            format!("id = 1\n{VALUE}allowed_within = [\"quux\"]"),
            "not a longer word",
        ),
        (
            format!("id = 1\n{VALUE}allowed_within = [\"Zorbington\"]"),
            "not a longer word",
        ),
        (
            format!("id = 1\n{VALUE}allowed_within = [\"zorbington1\", \"zorbington12\"]"),
            "from the longer one",
        ),
        (
            format!("id = 1\n{VALUE}allowed_within = [\"zorbington1\", \"Zorbington1\"]"),
            "listed twice",
        ),
        (
            format!("id = 1\n{VALUE}allowed_within = [\"a zorbington\"]"),
            "visible ASCII",
        ),
    ] {
        let message = one(&body);
        assert!(message.contains(expected), "{message} / {expected}");
    }
    // Values that would match nothing, or everything.
    for value in [
        "",
        "    ",
        "zor",
        " zorbington",
        "zorbington ",
        "zörbington",
    ] {
        let message = one(&format!("id = 1\nvalue = \"{value}\"\nallowed_within = []"));
        assert!(message.contains("`value` is too short"));
    }
    // Words of the same length have no order.
    let same_length =
        format!("[[entry]]\nid = 1\n{VALUE}allowed_within = [\"zorbington1\", \"zorbington2\"]");
    assert!(parse(&same_length, 1).is_ok());
    let twice = MADE_UP.replace("zorbington", "QUUXEL");
    assert!(parse_error(&twice, 2).contains("the same value"));
}

/// A missing or unreadable values file, or one inside a checkout, is refused.
#[test]
fn a_missing_values_file_is_refused() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let file = dir.path().join("zorbington.toml");
    let refused = |path: &std::path::Path| {
        let message = load(path, 2).err().expect("must be refused");
        assert_discloses_nothing(&message);
        message
    };
    assert!(refused(&file).contains("NotFound"));
    fs::write(&file, b"\xff\xfe\x00").expect("write");
    assert!(refused(&file).contains("InvalidData"));
    fs::write(&file, "").expect("write");
    assert!(refused(&file).contains("no [[entry]]"));
    // A folder in place of the file.
    refused(dir.path());

    fs::write(&file, format!("\u{feff}{MADE_UP}")).expect("write");
    assert_eq!(
        load(&file, 2).unwrap_or_else(|why| panic!("{why}")).len(),
        2
    );
    // `.git` is a file in a worktree.
    fs::write(dir.path().join(".git"), "").expect("write");
    assert!(refused(&file).contains("inside a Git checkout"));
}

/// The override wins, and a broken one does not fall back to the default place.
#[test]
fn the_place_of_the_values_file() {
    let profile = || Some(r"C:\profile".into());
    assert_eq!(
        values_path(None, profile()),
        Ok(PathBuf::from(
            r"C:\profile\.nextfiler-dev\publishing-values.toml"
        ))
    );
    assert_eq!(
        values_path(Some(r"D:\v.toml".into()), profile()),
        Ok(PathBuf::from(r"D:\v.toml"))
    );
    for broken in ["", "v.toml", r"\v.toml"] {
        assert!(
            values_path(Some(broken.into()), profile()).is_err(),
            "{broken}"
        );
    }
    assert!(values_path(None, None).is_err());
}

/// The license spelling matches across `Cargo.toml` / `LICENSE` / `README.md`.
#[test]
fn the_license_is_spelled_the_same_in_all_three_places() {
    assert!(
        !LICENSE_ID.is_empty(),
        "Cargo.toml has no `license`. It is required for a public repository (#1511)"
    );

    let root = common::repo_root();
    let license = fs::read_to_string(root.join("LICENSE")).expect("cannot read LICENSE");
    let first = license.lines().next().unwrap_or_default().trim();
    // This test runs in the same command as the search for personal values, so it does not quote
    // the files it reads either (#3266).
    assert!(
        first == format!("{LICENSE_ID} License"),
        "the first line of LICENSE disagrees with `license` in Cargo.toml"
    );
    assert!(
        license.contains("Copyright (c)"),
        "LICENSE has no copyright notice"
    );

    let readme = fs::read_to_string(root.join("README.md")).expect("cannot read README.md");
    let section = license_section(&readme);
    assert!(
        section.contains(LICENSE_ID),
        "`license` of Cargo.toml does not appear in the license section of README.md"
    );
    assert!(
        section.contains("(LICENSE)"),
        "the license section of README.md does not link to LICENSE"
    );
}

/// The body of the `## License` section of the README (up to the next `## `).
fn license_section(readme: &str) -> String {
    const HEADING: &str = "## License";
    let start = readme
        .find(HEADING)
        .unwrap_or_else(|| panic!("README.md has no `{HEADING}`"));
    let body = &readme[start + HEADING.len()..];
    match body.find("\n## ") {
        Some(end) => body[..end].to_string(),
        None => body.to_string(),
    }
}

/// The cut of the section stops at the next heading.
///
/// If it does not stop, the whole rest of the README becomes the contents of the section, and it
/// passes merely because the spelling of `LICENSE` is in some other section.
#[test]
fn the_license_section_stops_at_the_next_heading() {
    let readme = "# T\n\n## License\n\nMIT.\n\n## Next\n\nnot included\n";
    let section = license_section(readme);
    assert!(section.contains("MIT."));
    assert!(!section.contains("not included"), "{section}");
}

// ---------------------------------------------------------------------------
// Licenses of the runtime dependencies (#1837)
// ---------------------------------------------------------------------------

// The reading of SPDX, the allowlist and the enumeration of dependencies are in
// `src/third_party_licenses.rs`. The license notice of the release artifacts (#1513) needs the
// same judgment, so it was moved there — **if the same judgment is held in 2 places, loosening one
// lets the other silently pass**. This file guards "no copyleft is mixed in", together with the
// reader, by the checks below.

/// The runtime dependencies contain no copyleft crate that lacks a permissive alternative.
#[test]
fn no_runtime_dependency_forces_a_copyleft_license() {
    let crates = runtime_dependencies(&common::repo_root())
        .unwrap_or_else(|why| panic!("cannot enumerate the runtime dependencies: {why}"));
    // If the scan has become a no-op (the spelling of `dep_kinds` changed, etc.), fail here. Even
    // 0 results would look like "no violation", which is the most dangerous way for this kind of
    // check to break.
    assert!(
        crates.len() > 100,
        "only {} runtime dependencies were obtained. The cargo metadata scan has become a no-op",
        crates.len()
    );

    let mut violations = String::new();
    for item in &crates {
        let Some(expression) = &item.license else {
            writeln!(
                violations,
                "  {} {} — no `license` declared (not passed until the bundled material is checked by eye)",
                item.name, item.version
            )
            .unwrap();
            continue;
        };
        match read_license(expression) {
            Ok(verdict) if verdict.permissive() => {}
            Ok(verdict) => writeln!(
                violations,
                "  {} {} :: {expression}\n      identifiers not on the allowlist: {}",
                item.name,
                item.version,
                verdict.unknown.join(" / ")
            )
            .unwrap(),
            Err(why) => writeln!(
                violations,
                "  {} {} — cannot interpret the license expression ({expression}): {why}",
                item.name, item.version
            )
            .unwrap(),
        }
    }

    assert!(
        violations.is_empty(),
        "a crate without a permissive alternative is among the runtime dependencies.\n\
         If the binary is distributed as it is, the whole distribution takes that license and may\n\
         disagree with `license` of Cargo.toml (#1837):\n{violations}\n\
         If a listed identifier is in fact permissive, judge it and add it to `PERMISSIVE_LICENSES`\n\
         (this table is an allowlist so as not to silently pass a spelling it does not know)."
    );
}

/// The allowlist itself is not broken.
///
/// The weakness of the allowlist approach is that **adding to the table lets the check pass
/// through**, so the table side is guarded.
#[test]
fn the_permissive_allowlist_is_well_formed() {
    let mut seen = HashSet::new();
    for entry in PERMISSIVE_LICENSES {
        assert!(
            seen.insert(entry.to_ascii_lowercase()),
            "`{entry}` is duplicated in PERMISSIVE_LICENSES"
        );
        assert!(!entry.is_empty(), "an empty identifier is in it");
        // Fail if a copyleft spelling slips in. `MPL-2.0` is an intended acceptance, so what is
        // looked at here is only the GPL family, which propagates to the whole distribution.
        let upper = entry.to_ascii_uppercase();
        assert!(
            !upper.contains("GPL"),
            "`{entry}` is in the GPL family. It must not go on the allowlist"
        );
    }
}

/// The number of crates declared by `THIRD-PARTY-NOTICES.md` matches the actual runtime
/// dependencies.
#[test]
fn the_notices_agree_with_the_actual_dependency_count() {
    let actual = runtime_dependencies(&common::repo_root())
        .unwrap_or_else(|why| panic!("cannot enumerate the runtime dependencies: {why}"))
        .len();
    let notices = fs::read_to_string(common::repo_root().join("THIRD-PARTY-NOTICES.md"))
        .expect("cannot read THIRD-PARTY-NOTICES.md");

    for (what, declared) in declared_crate_counts(&notices) {
        assert_eq!(
            declared, actual,
            "{what} in THIRD-PARTY-NOTICES.md is {declared}, but the actual runtime dependencies \
             number {actual}. The table was not recounted when a dependency was added"
        );
    }
}

/// The 2 places where `THIRD-PARTY-NOTICES.md` declares the number of crates.
///
/// Looking only at the total of the table would let the "N runtime crates" of the preamble pass
/// while stale. The reverse is the same, so both are checked.
fn declared_crate_counts(notices: &str) -> Vec<(&'static str, usize)> {
    vec![
        (
            "the crate count in the preamble",
            number_before(notices, " runtime crates"),
        ),
        ("the table total", number_after(notices, "**Total** | **")),
    ]
}

/// The number just before `marker`. `marker` must appear exactly once.
fn number_before(text: &str, marker: &str) -> usize {
    let at = only_occurrence(text, marker);
    let digits: String = text[..at]
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("what precedes `{marker}` is not a number"))
}

/// The number just after `marker`. `marker` must appear exactly once.
fn number_after(text: &str, marker: &str) -> usize {
    let at = only_occurrence(text, marker) + marker.len();
    let digits: String = text[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("what follows `{marker}` is not a number"))
}

/// Confirms that `marker` appears exactly once, and returns its position.
///
/// If it has increased to 2 places, a state where only one was recounted would pass. If it is 0
/// places, the spelling has changed and the check itself has become a no-op.
fn only_occurrence(text: &str, marker: &str) -> usize {
    let hits: Vec<usize> = text.match_indices(marker).map(|(at, _)| at).collect();
    assert_eq!(
        hits.len(),
        1,
        "`{marker}` appears in {} places in THIRD-PARTY-NOTICES.md (it must be exactly 1)",
        hits.len()
    );
    hits[0]
}

/// The SPDX reader handles the spellings that actually exist in the tree exactly as they are.
///
/// If this loosens, the check above keeps looking like "no violation" while seeing nothing.
#[test]
fn the_spdx_reader_handles_the_expressions_actually_in_the_tree() {
    // Those from which the permissive side can be chosen. The comment is a real crate that has
    // that spelling.
    for expression in [
        "MIT",
        "Apache-2.0",
        "MIT OR Apache-2.0",
        "MIT/Apache-2.0",                         // old notation; `/` is OR
        "Apache-2.0 / MIT",                       // fnv
        "Apache-2.0 OR GPL-2.0-only",             // self_cell
        "MIT OR Apache-2.0 OR LGPL-2.1-or-later", // r-efi
        "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT", // rustix
        "(Apache-2.0 OR MIT) AND BSD-3-Clause",   // encoding_rs
        "BSD-3-Clause AND BSD-2-Clause",          // zstd-sys
        "(MIT OR Apache-2.0) AND Unicode-3.0",    // unicode-ident
        "ISC AND (Apache-2.0 OR ISC)",            // aws-lc-rs
        "CC0-1.0 OR MIT-0",                       // ppmd-rust
        "bzip2-1.0.6",                            // libbz2-rs-sys
        "Unlicense/MIT",                          // walkdir
    ] {
        assert!(
            read_license(expression)
                .unwrap_or_else(|why| panic!("{expression}: {why}"))
                .permissive(),
            "the permissive side should be choosable for `{expression}`"
        );
    }

    // Those with no permissive side. `GPL-3.0` is exactly the spelling of the `noalloc 0.0.1`
    // removed in #1837.
    for expression in [
        "GPL-3.0",
        "GPL-3.0-or-later",
        "GPL-2.0+",
        "AGPL-3.0",
        "LGPL-2.1-or-later",
        "GPL-2.0 WITH Classpath-exception-2.0", // still copyleft even with an exception
        "MIT AND GPL-3.0",                      // AND is no escape route
        "(MIT OR Apache-2.0) AND GPL-3.0",
        // An identifier not in the table is not passed. With a denylist approach all of these
        // would have passed straight through (pointed out in the review of PR#1841).
        "CECILL-2.1",
        "EPL-2.0",
        "CDDL-1.0",
        "SSPL-1.0",
        "MIT AND CECILL-2.1",
    ] {
        assert!(
            !read_license(expression)
                .unwrap_or_else(|why| panic!("{expression}: {why}"))
                .permissive(),
            "there should be no permissive side for `{expression}`"
        );
    }

    // An identifier not on the allowlist is recorded even in an expression that passed (to show
    // it in the violation message).
    let verdict = read_license("MIT OR CECILL-2.1").expect("should be readable");
    assert!(verdict.permissive(), "it passes because MIT can be chosen");
    assert_eq!(
        verdict.unknown,
        vec!["CECILL-2.1".to_string()],
        "the right side of OR must not be short-circuited and skipped"
    );

    // Absorbs variations in case and `+`.
    for expression in ["mit", "APACHE-2.0", "MIT-0"] {
        assert!(
            read_license(expression)
                .unwrap_or_else(|why| panic!("{expression}: {why}"))
                .permissive(),
            "`{expression}` should be on the allowlist"
        );
    }

    // What cannot be interpreted is Err. It must not pass.
    for expression in ["", "MIT OR", "(MIT", "MIT)", "MIT Apache-2.0", "MIT WITH"] {
        assert!(
            read_license(expression).is_err(),
            "`{expression}` should be uninterpretable"
        );
    }
}
