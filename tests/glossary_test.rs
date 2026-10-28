//! The glossary's UI terms agree with the catalogs (#2593).
//!
//! # Why it is checked by machine
//!
//! The glossary (`docs/dev/glossary.md`) is what every translated document and comment is written
//! against, and the UI is what a reader compares it with. A glossary that drifts from the catalog
//! sends translators to words the screen does not show. At #2593 the English catalog itself had
//! drifted: 登録フォルダー was *Bookmarks* in the menus and *Registered Folders* in the commands,
//! ログイン was *Sign in* in the commands and *Login* in the menus. Nobody notices a split like that
//! by reading one screen at a time.
//!
//! Each UI row names a catalog key; the row holds only while that key's Japanese value contains the
//! Japanese term and its English value contains the English term. The *Do not use* column is checked
//! against every English value, so the drift above cannot come back through a new key.

mod common;

use std::collections::BTreeMap;
use std::fs;

const GLOSSARY: &str = "docs/dev/glossary.md";
const EN_CATALOG: &str = "assets/i18n/en/nextfiler.ftl";
const JA_CATALOG: &str = "assets/i18n/ja/nextfiler.ftl";
const UI_SECTION: &str = "## UI terms";

/// Fewer rows than this means the table reader lost its way, not that the glossary shrank.
const MIN_ROWS: usize = 40;

#[derive(Debug)]
struct Row {
    japanese: String,
    english: String,
    key: String,
    avoid: Vec<String>,
}

fn read(rel: &str) -> String {
    fs::read_to_string(common::repo_root().join(rel)).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"))
}

/// Reads the rows of the table under `## UI terms`, up to the next `## ` heading.
fn ui_rows(glossary: &str) -> Vec<Row> {
    let start = glossary
        .find(UI_SECTION)
        .unwrap_or_else(|| panic!("{GLOSSARY} has no `{UI_SECTION}` heading"));
    let body = &glossary[start + UI_SECTION.len()..];
    let body = body.find("\n## ").map_or(body, |end| &body[..end]);

    let mut rows = Vec::new();
    for line in body.lines().filter(|l| l.starts_with('|')) {
        let cells: Vec<&str> = line.trim().trim_matches('|').split('|').map(str::trim).collect();
        // The header row and the `| --- |` separator.
        if cells.first() == Some(&"Japanese") || cells.iter().all(|c| c.chars().all(|ch| ch == '-')) {
            continue;
        }
        assert!(cells.len() == 5, "{GLOSSARY}: a UI row must have 5 cells: {line}");
        let key = cells[2].trim_matches('`');
        assert!(
            !key.is_empty() && cells[2].starts_with('`'),
            "{GLOSSARY}: the catalog key must be written in backticks: {line}"
        );
        rows.push(Row {
            japanese: cells[0].to_string(),
            english: cells[1].to_string(),
            key: key.to_string(),
            avoid: cells[3]
                .split(',')
                .map(str::trim)
                .filter(|w| !w.is_empty())
                .map(str::to_string)
                .collect(),
        });
    }
    rows
}

/// Every message of a catalog as text: continuation lines joined, placeables kept as `{}`.
fn catalog(rel: &str) -> BTreeMap<String, String> {
    use fluent_syntax::ast;

    let source = read(rel);
    let resource = fluent_syntax::parser::parse(source.as_str()).unwrap_or_else(|(resource, _)| resource);
    let mut map = BTreeMap::new();
    for entry in &resource.body {
        let ast::Entry::Message(message) = entry else {
            continue;
        };
        let Some(pattern) = &message.value else {
            continue;
        };
        let mut text = String::new();
        for element in &pattern.elements {
            match element {
                ast::PatternElement::TextElement { value } => text.push_str(value),
                ast::PatternElement::Placeable { .. } => text.push_str("{}"),
            }
        }
        map.insert(message.id.name.to_string(), text);
    }
    assert!(map.len() > 1000, "{rel}: only {} messages were read", map.len());
    map
}

/// Lower-cased, with access keys removed: `Sign in to Box(&B)` → `sign in to box`, `E&xclude` → `exclude`.
fn normalize(value: &str) -> String {
    let mut out = value.to_string();
    if let Some(open) = out.rfind("(&")
        && out[open..].len() == 4
        && out.ends_with(')')
    {
        out.truncate(open);
    }
    out.replace('&', "").to_lowercase()
}

/// Whether `word` occurs in `text` as a whole word (both already lower-cased).
fn contains_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

#[test]
fn ui_terms_match_the_catalogs() {
    let rows = ui_rows(&read(GLOSSARY));
    assert!(
        rows.len() >= MIN_ROWS,
        "{GLOSSARY}: only {} UI rows were read (at least {MIN_ROWS} expected); has the table format changed?",
        rows.len()
    );
    let en = catalog(EN_CATALOG);
    let ja = catalog(JA_CATALOG);

    let mut problems = Vec::new();
    for row in &rows {
        let (Some(en_value), Some(ja_value)) = (en.get(&row.key), ja.get(&row.key)) else {
            problems.push(format!("`{}` ({}): the key is missing from a catalog", row.key, row.english));
            continue;
        };
        if !normalize(en_value).contains(&row.english.to_lowercase()) {
            problems.push(format!(
                "`{}`: the English value {en_value:?} does not contain {:?}",
                row.key, row.english
            ));
        }
        if !ja_value.replace('&', "").contains(&row.japanese) {
            problems.push(format!(
                "`{}`: the Japanese value {ja_value:?} does not contain {:?}",
                row.key, row.japanese
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "{GLOSSARY} disagrees with the catalogs. Change the glossary and the catalog together:\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_english_catalog_avoids_words_the_glossary_rules_out() {
    let rows = ui_rows(&read(GLOSSARY));
    let en = catalog(EN_CATALOG);
    let avoided: Vec<(&str, &Row)> = rows
        .iter()
        .flat_map(|row| row.avoid.iter().map(move |w| (w.as_str(), row)))
        .collect();
    // Without this, emptying the column would leave the test green and checking nothing.
    assert!(
        avoided.len() >= 10,
        "{GLOSSARY}: only {} *Do not use* words were read; has the table format changed?",
        avoided.len()
    );

    let mut hits = Vec::new();
    for (key, value) in &en {
        let text = normalize(value);
        for (word, row) in &avoided {
            if contains_word(&text, &word.to_lowercase()) {
                hits.push(format!("`{key}` = {value:?} uses {word:?}; the glossary says {:?}", row.english));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "the English catalog uses words that {GLOSSARY} rules out:\n{}",
        hits.join("\n")
    );
}

#[test]
fn normalize_and_word_match_behave_as_the_checks_assume() {
    assert_eq!(normalize("Sign in to Box(&B)"), "sign in to box");
    assert_eq!(normalize("E&xclude"), "exclude");
    // A parenthesis that is not an access key stays.
    assert_eq!(normalize("OneDrive (Personal)"), "onedrive (personal)");
    assert!(contains_word("please log in again", "log in"));
    assert!(contains_word("login required", "login"));
    assert!(!contains_word("catalogue", "log"));
    assert!(!contains_word("logins", "login"));
}
