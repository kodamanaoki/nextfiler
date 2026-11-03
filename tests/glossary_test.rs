//! The glossary's UI terms agree with the catalogs (#2593).
//!
//! # Why it is checked by machine
//!
//! The glossary (`docs/dev/glossary.md`) is what every translated document and comment is written
//! against, and the UI is what a reader compares it with. A glossary that drifts from the catalog
//! sends translators to words the screen does not show. At #2593 the English catalog itself had
//! drifted: `登録フォルダー` was *Bookmarks* in the menus and *Registered Folders* in the commands,
//! `ログイン` was *Sign in* in the commands and *Login* in the menus. Nobody notices a split like that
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
    keys: Vec<String>,
    avoid: Vec<String>,
}

fn read(rel: &str) -> String {
    fs::read_to_string(common::repo_root().join(rel))
        .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"))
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
        let cells: Vec<&str> = line
            .trim()
            .trim_matches('|')
            .split('|')
            .map(str::trim)
            .collect();
        // The header row and the `| --- |` separator.
        if cells.first() == Some(&"Japanese") || cells.iter().all(|c| c.chars().all(|ch| ch == '-'))
        {
            continue;
        }
        assert!(
            cells.len() == 5,
            "{GLOSSARY}: a UI row must have 5 cells: {line}"
        );
        // One key or several, each in backticks: `a`, `b`.
        let keys: Vec<String> = cells[2]
            .split(',')
            .map(str::trim)
            .map(|cell| {
                let key = cell.trim_matches('`');
                assert!(
                    !key.is_empty() && cell.starts_with('`') && cell.ends_with('`'),
                    "{GLOSSARY}: each catalog key must be written in backticks: {line}"
                );
                key.to_string()
            })
            .collect();
        rows.push(Row {
            japanese: cells[0].to_string(),
            english: cells[1].to_string(),
            keys,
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

/// Appends the text of a pattern. Variables and references become `{}`; the text inside every
/// variant of a select expression (`*[other] …`) is kept, so that a word cannot hide in a plural
/// branch.
fn push_pattern(pattern: &fluent_syntax::ast::Pattern<&str>, out: &mut String) {
    for element in &pattern.elements {
        match element {
            fluent_syntax::ast::PatternElement::TextElement { value } => out.push_str(value),
            fluent_syntax::ast::PatternElement::Placeable { expression } => {
                push_expression(expression, out);
            }
        }
    }
}

fn push_expression(expression: &fluent_syntax::ast::Expression<&str>, out: &mut String) {
    use fluent_syntax::ast::{Expression, InlineExpression};

    match expression {
        Expression::Select { variants, .. } => {
            for variant in variants {
                out.push(' ');
                push_pattern(&variant.value, out);
            }
        }
        Expression::Inline(InlineExpression::Placeable { expression }) => {
            push_expression(expression, out);
        }
        Expression::Inline(InlineExpression::StringLiteral { value }) => out.push_str(value),
        Expression::Inline(_) => out.push_str("{}"),
    }
}

/// Every message and term of a catalog as text: continuation lines joined, select variants and
/// attributes included. Terms are keyed with their leading `-`.
fn catalog(rel: &str) -> BTreeMap<String, String> {
    let map = parse_catalog(&read(rel));
    assert!(
        map.len() > 1000,
        "{rel}: only {} messages were read",
        map.len()
    );
    map
}

fn parse_catalog(source: &str) -> BTreeMap<String, String> {
    use fluent_syntax::ast;

    let resource = fluent_syntax::parser::parse(source).unwrap_or_else(|(resource, _)| resource);
    let mut map = BTreeMap::new();
    for entry in &resource.body {
        let (key, value, attributes) = match entry {
            ast::Entry::Message(m) => (m.id.name.to_string(), m.value.as_ref(), &m.attributes),
            ast::Entry::Term(t) => (format!("-{}", t.id.name), Some(&t.value), &t.attributes),
            _ => continue,
        };
        let mut text = String::new();
        if let Some(pattern) = value {
            push_pattern(pattern, &mut text);
        }
        for attribute in attributes {
            text.push(' ');
            push_pattern(&attribute.value, &mut text);
        }
        map.insert(key, text);
    }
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
        for key in &row.keys {
            let (Some(en_value), Some(ja_value)) = (en.get(key), ja.get(key)) else {
                problems.push(format!(
                    "`{key}` ({}): the key is missing from a catalog",
                    row.english
                ));
                continue;
            };
            // A substring, not a whole word: the English term is usually singular (`tag`) and the
            // label plural (`Tags`).
            if !normalize(en_value).contains(&row.english.to_lowercase()) {
                problems.push(format!(
                    "`{key}`: the English value {en_value:?} does not contain {:?}",
                    row.english
                ));
            }
            if !ja_value.replace('&', "").contains(&row.japanese) {
                problems.push(format!(
                    "`{key}`: the Japanese value {ja_value:?} does not contain {:?}",
                    row.japanese
                ));
            }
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
                hits.push(format!(
                    "`{key}` = {value:?} uses {word:?}; the glossary says {:?}",
                    row.english
                ));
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

#[test]
fn the_catalog_reader_sees_select_variants_attributes_and_terms() {
    let source = "plain = Sign in\n\
                  plural = { $count ->\n    [one] One login\n   *[other] { $count } logins\n}\n\
                  with-attr = Box\n    .tooltip = Log in to Box\n\
                  -brand = Login Service\n";
    let map = parse_catalog(source);
    assert_eq!(map.len(), 4, "{map:?}");
    let text = |key: &str| normalize(map.get(key).unwrap_or_else(|| panic!("{key}: {map:?}")));
    assert!(contains_word(&text("plural"), "login"), "{map:?}");
    assert!(contains_word(&text("with-attr"), "log in"), "{map:?}");
    assert!(contains_word(&text("-brand"), "login"), "{map:?}");
}
