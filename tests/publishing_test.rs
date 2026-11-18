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
//! 2. **No value that points to an individual developer is in the tree** — when #1511 was filed,
//!    a real Microsoft 365 tenant for verification, the Windows user name of the development
//!    machine and the host name of the development machine's NAS appeared in 20 places in total,
//!    across test input values and doc comments. **The Issue listed only 11 of them**; the rest
//!    were the same values copied into other files. As long as they are recounted by eye the same
//!    miss occurs, so the values themselves are given to the check.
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
//! # Why there are no exclusions
//!
//! The words of [`FORBIDDEN`] are not written directly in the source but **assembled from
//! fragments**. Written directly, this check file itself would be a violation and would need an
//! exclusion "only I am not looked at" — an exclusion is an operation that *discards*, so if it is
//! wrong it falls to the dangerous side of a missed detection = silently passing (the lesson of
//! #1544). Assembled, not a single exclusion is needed. `tests/product_name_test.rs` uses the same
//! trick to assemble the wrong spellings.
//!
//! # Why only "the files that go into the repository" are looked at
//!
//! The population of the scan is [`common::tracked_files`] (`git ls-files --cached --others
//! --exclude-standard`), and it **does not walk the disk naively**. What is `.gitignore`d is not
//! published, and `config.toml` (each user's real data) and `.agent/` **legitimately hold personal
//! values**, so mixing them in would turn the check red on a "correct state". Since this PR itself
//! takes "`config.toml` is not tracked" as one of its grounds, the check also cuts the population
//! along that line.
//!
//! It is not narrowed to tracked files only, so as not to drop a new file before `git add`.
//!
//! There are 2 "longer words that may be contained" — the GitHub account name (the communication
//! destination `kodamanaoki/nextfiler` of the update check is needed by the implementation) and
//! the surname of the copyright holder (the copyright notice of `LICENSE` and `README.md`). **The
//! user name is a proper substring of both**, so a naive search would report the copyright notice
//! as a violation. Both are assembled from fragments, and **are erased from the longer one first
//! before searching**. That the erasing is not a no-op is confirmed by the word appearing at
//! least once in the tree.

mod common;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;

use nextfiler::third_party_licenses::{PERMISSIVE_LICENSES, read_license, runtime_dependencies};

/// The `license` of `Cargo.toml`. It is baked in at build time, so this is the single source.
const LICENSE_ID: &str = env!("CARGO_PKG_LICENSE");

/// A value that must not appear in the tree.
struct Forbidden {
    /// Fragments of the word to search for. The concatenation is searched **ignoring case**.
    parts: &'static [&'static str],
    /// Fragments of longer words that may contain this word. Erased **from the longer one first**
    /// before searching. Erasing the shorter one first would break the longer one, and the
    /// vacuity guard of that row would fail.
    allowed_within: &'static [&'static [&'static str]],
    /// What the value points to (shown in the violation message).
    what: &'static str,
}

const FORBIDDEN: &[Forbidden] = &[
    Forbidden {
        parts: &["kod", "am"],
        allowed_within: &[
            // The communication destination `kodamanaoki/nextfiler` of the update check (#803).
            // Kept because the implementation needs it.
            &["kod", "amanaoki"],
            // The surname of the copyright holder. It appears in the copyright notice of `LICENSE`
            // and `README.md`.
            &["kod", "ama"],
        ],
        what: "the Windows user name of the development machine",
    },
    Forbidden {
        parts: &["nkod", "amatest"],
        allowed_within: &[],
        what: "the Microsoft 365 tenant for verification",
    },
    Forbidden {
        parts: &["LS710", "D8F2"],
        allowed_within: &[],
        what: "the host name of the development machine's NAS",
    },
];

fn joined(parts: &[&str]) -> String {
    parts.concat().to_ascii_lowercase()
}

/// Blanks out `needle` in `haystack` with spaces of the same length, and returns the number
/// blanked.
fn blank_out(haystack: &mut String, needle: &str) -> usize {
    let mut count = 0;
    while let Some(at) = haystack.find(needle) {
        haystack.replace_range(at..at + needle.len(), &" ".repeat(needle.len()));
        count += 1;
    }
    count
}

/// No value that points to an individual developer remains in the tree.
#[test]
fn no_personal_identifiers_remain_in_the_tree() {
    // A typo in the table fails here. If an "allowed word" does not contain the word searched for,
    // erasing it does nothing, and that row silently becomes meaningless.
    for entry in FORBIDDEN {
        let needle = joined(entry.parts);
        assert!(
            !needle.is_empty(),
            "the word to search for is empty ({})",
            entry.what
        );
        let mut previous = usize::MAX;
        for allowed in entry.allowed_within {
            let allowed = joined(allowed);
            assert!(
                allowed.contains(&needle) && allowed != needle,
                "`{allowed}` is not a longer word that contains `{needle}` ({})",
                entry.what
            );
            assert!(
                allowed.len() < previous,
                "list allowed_within from the longer one (the position of `{allowed}` is reversed)"
            );
            previous = allowed.len();
        }
    }

    let files = common::tracked_files();
    let mut scanned = 0usize;
    let mut skipped = Vec::new();
    // The number of occurrences per "allowed word". If it ends at 0, its use has gone but the
    // table remains.
    let mut allowed_hits = vec![0usize; FORBIDDEN.iter().map(|f| f.allowed_within.len()).sum()];
    let mut violations = String::new();

    for path in &files {
        let bytes =
            fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", common::rel(path)));
        // Anything containing NUL is an archive or a disk image. Distinguished by contents, not by
        // extension.
        let text = match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text,
            _ => {
                skipped.push(common::rel(path));
                continue;
            }
        };
        scanned += 1;

        let mut hit_slot = 0usize;
        for entry in FORBIDDEN {
            let mut lowered = text.to_ascii_lowercase();
            for allowed in entry.allowed_within {
                allowed_hits[hit_slot] += blank_out(&mut lowered, &joined(allowed));
                hit_slot += 1;
            }
            let needle = joined(entry.parts);
            let mut from = 0usize;
            while let Some(at) = lowered[from..].find(&needle) {
                let at = from + at;
                let _ = writeln!(
                    violations,
                    "  {}:{}: {}",
                    common::rel(path),
                    common::line_of(&text, at),
                    entry.what
                );
                from = at + needle.len();
            }
        }
    }

    assert_eq!(
        scanned + skipped.len(),
        files.len(),
        "the files that dropped out of the scan were miscounted"
    );
    let stray: Vec<&String> = skipped
        .iter()
        .filter(|rel| !common::is_allowed_binary(rel))
        .collect();
    assert!(
        stray.is_empty(),
        "there are files that cannot be read as text outside {:?}. \
         Check whether they really need not be scanned:\n{stray:#?}",
        common::BINARY_PLACES
    );

    let mut hit_slot = 0usize;
    for entry in FORBIDDEN {
        for allowed in entry.allowed_within {
            assert!(
                allowed_hits[hit_slot] > 0,
                "`{}` is not in the tree at all. If its use is gone, remove it from allowed_within too",
                joined(allowed)
            );
            hit_slot += 1;
        }
    }
    assert!(
        violations.is_empty(),
        "a value that points to an individual developer remains in the tree (it cannot be published):\n{violations}"
    );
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
    assert_eq!(
        first,
        format!("{LICENSE_ID} License"),
        "the first line of LICENSE disagrees with `license = \"{LICENSE_ID}\"` in Cargo.toml"
    );
    assert!(
        license.contains("Copyright (c)"),
        "LICENSE has no copyright notice"
    );

    let readme = fs::read_to_string(root.join("README.md")).expect("cannot read README.md");
    let section = license_section(&readme);
    assert!(
        section.contains(LICENSE_ID),
        "`{LICENSE_ID}` does not appear in the license section of README.md:\n{section}"
    );
    assert!(
        section.contains("(LICENSE)"),
        "the license section of README.md does not link to LICENSE:\n{section}"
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
         disagree with `{LICENSE_ID}` (#1837):\n{violations}\n\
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
        "Apache-2.0 AND ISC",                     // ring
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
