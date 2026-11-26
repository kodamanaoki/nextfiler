//! `CHANGELOG.md` keeps up with the version and stays readable (#3230).
//!
//! The release notes are copied from the section of the released version
//! (`docs/dev/development/release.md` Step 3 and Step 7). **If the version-update PR forgets to
//! turn `Unreleased` into the section of the new version, there is nothing to copy** and the
//! release goes out with notes written from memory. The section headings and the link
//! definitions at the bottom are also written by hand in two places, so a heading without its
//! link leaves a version that cannot be clicked through.

mod common;

use std::fs;

/// The repository the links of `CHANGELOG.md` point into.
const REPOSITORY: &str = "https://github.com/kodamanaoki/nextfiler";

/// The versions of the `## [x]` headings, in the order they appear.
fn section_versions(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("## ["))
        .filter_map(|rest| rest.split_once(']').map(|(version, _)| version.to_string()))
        .collect()
}

/// The labels of the `[x]: https://...` link definitions.
fn link_labels(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix('['))
        .filter_map(|rest| rest.split_once("]: https://"))
        .map(|(label, _)| label.to_string())
        .collect()
}

fn changelog() -> String {
    fs::read_to_string(common::repo_root().join("CHANGELOG.md")).expect("cannot read CHANGELOG.md")
}

/// The version in `Cargo.toml` has its own section, dated, below `Unreleased`.
#[test]
fn changelog_has_a_section_for_the_cargo_version() {
    let text = changelog();
    let version = env!("CARGO_PKG_VERSION");
    let heading = text
        .lines()
        .find(|line| line.starts_with(&format!("## [{version}]")))
        .unwrap_or_else(|| {
            panic!(
                "CHANGELOG.md has no `## [{version}]` section for the version in Cargo.toml. \
                 Rename `## [Unreleased]` to the new version in the version-update PR \
                 (release.md Step 3)"
            )
        });
    let date = heading
        .strip_prefix(&format!("## [{version}] - "))
        .and_then(|rest| rest.get(..10))
        .unwrap_or("");
    let bytes = date.as_bytes();
    assert!(
        bytes.len() == 10
            && bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes
                .iter()
                .enumerate()
                .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit()),
        "the section of {version} has no YYYY-MM-DD date: {heading}"
    );
}

/// `Unreleased` comes first, and every section has its link definition and the other way round.
#[test]
fn changelog_sections_have_compare_links() {
    let text = changelog();
    let sections = section_versions(&text);
    assert!(
        sections.len() >= 3,
        "only {} sections were read. The scan has become a no-op",
        sections.len()
    );
    assert_eq!(
        sections[0], "Unreleased",
        "the first section of CHANGELOG.md must be `## [Unreleased]`"
    );

    let links = link_labels(&text);
    assert_eq!(
        sections, links,
        "the `## [x]` sections and the `[x]: https://...` links at the bottom differ \
         (or are in a different order)"
    );
    assert_eq!(
        sections[1],
        env!("CARGO_PKG_VERSION"),
        "the section right below Unreleased must be the version in Cargo.toml"
    );

    // Each link compares the version with the one below it; the oldest points at its tag. The
    // whole URL is compared, so a link to another repository or host fails too.
    for (i, label) in sections.iter().enumerate() {
        let line = text
            .lines()
            .find(|line| line.starts_with(&format!("[{label}]: ")))
            .expect("checked above");
        let path = match (i, sections.get(i + 1)) {
            (0, Some(older)) => format!("compare/v{older}...HEAD"),
            (_, Some(older)) => format!("compare/v{older}...v{label}"),
            (_, None) => format!("tree/v{label}"),
        };
        let expected = format!("[{label}]: {REPOSITORY}/{path}");
        assert_eq!(
            line, expected,
            "the link of [{label}] is not the expected URL"
        );
    }
}

#[test]
fn the_scanners_read_what_they_should() {
    let sample = "## [Unreleased]\n## [1.0.0] - 2026-01-01\n- [not a link](x)\n\
                  [Unreleased]: https://a/compare/v1.0.0...HEAD\n[1.0.0]: https://a/b\n";
    assert_eq!(section_versions(sample), vec!["Unreleased", "1.0.0"]);
    assert_eq!(link_labels(sample), vec!["Unreleased", "1.0.0"]);
}
