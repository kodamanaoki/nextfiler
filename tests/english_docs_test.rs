//! Markdown is English, except the documents still waiting for translation (#2593).
//!
//! # Why a list that can only shrink
//!
//! The documents move to English one PR at a time (D2 #2594, D3 #2595). While that runs, two
//! things go wrong silently:
//!
//! - a **new** document is written in Japanese out of habit, and the work to translate grows
//!   behind the translators' backs (the specification documents #2825–#2839 were split out just
//!   before this policy);
//! - a document is translated but stays on the pending list, so later Japanese edits to it pass.
//!
//! [`PENDING_JA`] is therefore checked in both directions: a file outside it must have no Japanese,
//! and a file on it must still have some. Translating a document means removing its line here in
//! the same PR. See `docs/dev/development/english_policy.md` §3.4 and §6.2.

mod common;

use std::fs;

use nextfiler::infrastructure::i18n::contains_japanese;

/// Documents that are allowed to contain Japanese because their translation step has not run yet.
/// Remove a line when the document is translated; never add one.
///
/// Empty since D3 finished (#2858): every Markdown file is English or listed in
/// [`JAPANESE_BY_DESIGN`]. The constant stays so that the two-way check below keeps its shape.
const PENDING_JA: &[&str] = &[];

/// Documents that contain Japanese on purpose, with the reason.
const JAPANESE_BY_DESIGN: &[(&str, &str)] = &[
    (
        "docs/dev/glossary.md",
        "its Japanese column is the point of it",
    ),
    (
        "docs/dev/development/migemo_dictionary.md",
        "its dictionary-format and matching examples are Japanese data (english_policy.md §2)",
    ),
    (
        "docs/dev/specs/operations/configuration.md",
        "its examples are Japanese data: a disguised file name, a migemo match and the names \
         Japanese Windows gives copies (english_policy.md §2)",
    ),
    (
        "docs/dev/specs/operations/incremental_search.md",
        "its migemo examples and the Japanese catalog's status-bar text are Japanese data \
         (english_policy.md §2)",
    ),
];

/// Documents that are English except for a few Japanese literals, with the reason.
///
/// Unlike [`JAPANESE_BY_DESIGN`], the file stays under the check: only the listed literals are
/// allowed, so Japanese prose added anywhere else in it still fails. Each literal must still occur
/// in the file (`every_pending_document_still_needs_translation`).
const JAPANESE_LITERALS: &[(&str, &[&str], &str)] = &[(
    "docs/dev/specs/operations/commands.md",
    &["完全に削除しますか?", " - コピー", " - 副本"],
    "the permanent-deletion prompt of the Japanese shell, and the copy suffixes that Japanese and \
     Simplified Chinese Windows append, which the rename suffix removal matches \
     (english_policy.md §2)",
)];

fn markdown_files() -> Vec<String> {
    let files: Vec<String> = common::tracked_files()
        .iter()
        .map(|p| common::rel(p))
        .filter(|rel| rel.to_ascii_lowercase().ends_with(".md"))
        .collect();
    assert!(
        files.len() > PENDING_JA.len(),
        "only {} Markdown files were found; the listing is broken",
        files.len()
    );
    files
}

#[test]
fn markdown_outside_the_pending_list_is_english() {
    let mut japanese = Vec::new();
    let mut english = 0usize;
    for rel in markdown_files() {
        if PENDING_JA.contains(&rel.as_str()) || JAPANESE_BY_DESIGN.iter().any(|(f, _)| *f == rel) {
            continue;
        }
        let text = fs::read_to_string(common::repo_root().join(&rel))
            .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        let allowed: &[&str] = JAPANESE_LITERALS
            .iter()
            .find(|(f, _, _)| *f == rel)
            .map_or(&[], |(_, literals, _)| literals);
        let without_literals = |line: &str| {
            allowed
                .iter()
                .fold(line.to_string(), |acc, literal| acc.replace(literal, ""))
        };
        match text
            .lines()
            .position(|line| contains_japanese(&without_literals(line)))
        {
            Some(line) => japanese.push(format!("{rel}:{}", line + 1)),
            None => english += 1,
        }
    }
    assert!(
        japanese.is_empty(),
        "these Markdown files contain Japanese. New documents are written in English \
         (docs/dev/development/english_policy.md §3.4); the first line with Japanese is shown:\n{}",
        japanese.join("\n")
    );
    // The policy document itself is English; zero would mean the filter above swallowed everything.
    assert!(english > 0, "no English Markdown file was checked");
}

/// Issue templates are what an outside reporter reads first, and they are not Markdown, so the
/// check above does not see them. Issues are written in English from #2597 on
/// (docs/dev/development/guide.md §2.1).
#[test]
fn issue_templates_are_english() {
    let templates: Vec<String> = common::tracked_files()
        .iter()
        .map(|p| common::rel(p))
        .filter(|rel| rel.starts_with(".github/ISSUE_TEMPLATE/"))
        .collect();
    // bug.yml alone would do; zero means the listing or the folder moved under the check.
    assert!(
        !templates.is_empty(),
        "no file was found under .github/ISSUE_TEMPLATE/"
    );
    let mut japanese = Vec::new();
    for rel in &templates {
        let text = fs::read_to_string(common::repo_root().join(rel))
            .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        if let Some(line) = text.lines().position(contains_japanese) {
            japanese.push(format!("{rel}:{}", line + 1));
        }
    }
    assert!(
        japanese.is_empty(),
        "these Issue templates contain Japanese; Issues are written in English \
         (docs/dev/development/guide.md §2.1). The first line with Japanese is shown:\n{}",
        japanese.join("\n")
    );
}

#[test]
fn every_pending_document_still_needs_translation() {
    let files = markdown_files();
    let mut stale = Vec::new();
    for rel in PENDING_JA
        .iter()
        .chain(JAPANESE_BY_DESIGN.iter().map(|(f, _)| f))
    {
        if !files.iter().any(|f| f == rel) {
            stale.push(format!("{rel}: no longer exists"));
            continue;
        }
        let text = fs::read_to_string(common::repo_root().join(rel))
            .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        if !contains_japanese(&text) {
            stale.push(format!("{rel}: has no Japanese left"));
        }
    }
    for (rel, literals, _) in JAPANESE_LITERALS {
        let text = fs::read_to_string(common::repo_root().join(rel))
            .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"));
        for literal in *literals {
            if !text.contains(literal) {
                stale.push(format!("{rel}: `{literal}` no longer occurs"));
            }
        }
    }
    assert!(
        stale.is_empty(),
        "remove these lines from PENDING_JA / JAPANESE_BY_DESIGN / JAPANESE_LITERALS in \
         tests/english_docs_test.rs, so that the file stays English from now on:\n{}",
        stale.join("\n")
    );
}
