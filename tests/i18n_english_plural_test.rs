//! An English message that can be shown with a count of one does not read as plural (#3056).
//!
//! English used to avoid plurals with `file(s)`, but some messages put a bare plural noun after a
//! count (`{$count} items`), and the status bar of a folder with one item read `1 items`. Nothing
//! failed: the other languages select on the count, and no check looked at English.
//!
//! # Shape of the restriction
//!
//! A `(message, variable)` of the English catalog fails when it is not covered by a plural selector
//! on that variable (`{ $count -> [one] … *[other] … }`), and either
//!
//! - **(a)** the variable is followed, within two words, by a word ending in `s` — the plural noun
//!   of `{$count} items` or `{$count} selected files`; or
//! - **(b)** another catalog selects on the variable with a plural category and the English text
//!   has no `(s)` — the translator saw a count that takes a singular, and English did not.
//!
//! (a) catches a new English message even when no translation selects on it yet; (b) catches what
//! a word heuristic cannot see, such as a verb that agrees with the count (`… were copied`).
//!
//! # Exceptions
//!
//! [`ALLOWED`] names the pairs that are right as they are, each with its reason: a message reached
//! only with two or more, a constant, a word that is not a counted noun, or neutral wording
//! (`{$count} selected`). Every entry must still be flagged by a rule, so a pair that was fixed or
//! removed cannot linger in the list and hide a later regression.

use fluent_syntax::ast;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const REFERENCE: &str = "en";

/// Plural categories of CLDR. A selector with one of these keys picks a form by the count.
const CATEGORIES: &[&str] = &["zero", "one", "two", "few", "many"];

/// Words that end in `s` and follow a value without being a plural noun (`{ $drive } is …`).
const NOT_NOUNS: &[&str] = &[
    "as", "does", "exists", "has", "is", "its", "points", "this", "was",
];

/// `(message, variable, reason)` that read correctly without a plural selector.
const ALLOWED: &[(&str, &str, &str)] = &[
    // Reached only with two or more.
    (
        "confirmation-delete-multiple",
        "count",
        "one item takes confirmation-delete-single",
    ),
    (
        "confirmation-delete-permanent-multiple",
        "count",
        "one item takes confirmation-delete-permanent-single",
    ),
    (
        "dialog-attr-target-multiple",
        "count",
        "one item shows its name",
    ),
    (
        "error-connection-ambiguous",
        "count",
        "ambiguous means two or more connections",
    ),
    (
        "file-verify-verdict-match-multiple",
        "count",
        "one match takes file-verify-verdict-match",
    ),
    ("info-title-multi", "count", "shown for two or more marks"),
    ("preview-multi", "count", "shown for two or more marks"),
    (
        "toast-pinned-removed-count",
        "count",
        "one pin takes toast-pinned-removed",
    ),
    // Constants, never one.
    (
        "operation-log-detail-truncated",
        "limit",
        "MAX_SUBJECT_ITEMS (1000)",
    ),
    (
        "settings-virtual-trash-days-description",
        "default",
        "DEFAULT_VIRTUAL_TRASH_DAYS (7)",
    ),
    (
        "settings-virtual-trash-days-description",
        "max",
        "MAX_VIRTUAL_TRASH_DAYS (3650)",
    ),
    ("toast-tab-set-limit", "count", "TAB_SET_LIMIT (64)"),
    // Not one in practice, and passed as text, which a selector would never match as [one].
    (
        "settings-migemo-status-ready",
        "count",
        "the readings of a Migemo dictionary, thousands; panel_migemo passes count.to_string()",
    ),
    // Not a counted noun.
    (
        "bulk-create-error-width",
        "max",
        "Digits is the label of the field",
    ),
    (
        "error-credentials-not-configured",
        "service",
        "a service name, not a count",
    ),
    // Neutral wording: no noun takes the count.
    ("duplicate-selection", "count", "{$count} selected"),
    (
        "file-verify-summary-failed",
        "count",
        "{$count} could not be read",
    ),
    ("status-selection", "count", "{$count} selected"),
    ("status-selection-simple", "count", "{$count} selected"),
    ("sync-preview-untrashable", "count", "{$count} kept"),
    (
        "virtual-trash-summary-unrestorable",
        "count",
        "{$count} of the selected items",
    ),
];

/// One stretch of text with the values it shows, and the variables a plural selector around it has
/// already settled.
struct Segment {
    text: String,
    covered: BTreeSet<String>,
}

/// A message of one catalog: its text segments, and the variables it selects on by plural category.
#[derive(Default)]
struct Message {
    segments: Vec<Segment>,
    plural_selectors: BTreeSet<String>,
}

/// The placeholder of a variable inside a segment's text.
fn mark(variable: &str) -> String {
    format!("\u{1}{variable}\u{2}")
}

fn catalog(locale: &str) -> BTreeMap<String, Message> {
    let path = format!("assets/i18n/{locale}/nextfiler.ftl");
    let source = fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {path}: {e}"));
    let resource = fluent_syntax::parser::parse(source.as_str())
        .unwrap_or_else(|(_, errors)| panic!("{path}: {errors:?}"));
    let mut messages = BTreeMap::new();
    for entry in &resource.body {
        if let ast::Entry::Message(message) = entry
            && let Some(pattern) = &message.value
        {
            let mut collected = Message::default();
            walk(pattern, &BTreeSet::new(), &mut collected);
            messages.insert(message.id.name.to_string(), collected);
        }
    }
    messages
}

/// Splits a pattern into segments: each variant of a selector is a segment of its own, and the text
/// around the selector stays in the enclosing one.
fn walk(pattern: &ast::Pattern<&str>, covered: &BTreeSet<String>, out: &mut Message) {
    let mut text = String::new();
    for element in &pattern.elements {
        match element {
            ast::PatternElement::TextElement { value } => text.push_str(value),
            ast::PatternElement::Placeable { expression } => {
                expression_text(expression, covered, &mut text, out)
            }
        }
    }
    out.segments.push(Segment {
        text,
        covered: covered.clone(),
    });
}

fn expression_text(
    expression: &ast::Expression<&str>,
    covered: &BTreeSet<String>,
    text: &mut String,
    out: &mut Message,
) {
    match expression {
        ast::Expression::Inline(inline) => inline_text(inline, covered, text, out),
        ast::Expression::Select { selector, variants } => {
            let mut inner = covered.clone();
            if let ast::InlineExpression::VariableReference { id } = selector {
                let plural = variants.iter().any(|variant| {
                    matches!(&variant.key, ast::VariantKey::Identifier { name } if CATEGORIES.contains(name))
                });
                if plural {
                    out.plural_selectors.insert(id.name.to_string());
                    inner.insert(id.name.to_string());
                }
            }
            for variant in variants {
                walk(&variant.value, &inner, out);
            }
            // The text before and after the selector must not read as adjacent.
            text.push('\u{3}');
        }
    }
}

fn inline_text(
    inline: &ast::InlineExpression<&str>,
    covered: &BTreeSet<String>,
    text: &mut String,
    out: &mut Message,
) {
    match inline {
        ast::InlineExpression::VariableReference { id } => text.push_str(&mark(id.name)),
        ast::InlineExpression::StringLiteral { value } => text.push_str(value),
        ast::InlineExpression::Placeable { expression } => {
            expression_text(expression, covered, text, out)
        }
        _ => text.push('\u{3}'),
    }
}

/// The pairs of rule (a): a variable followed, within two words, by a word ending in `s`.
fn plural_nouns_after_values(messages: &BTreeMap<String, Message>) -> BTreeSet<(String, String)> {
    let pattern =
        Regex::new(r"\x01([a-z_][a-z0-9_]*)\x02((?: +[A-Za-z0-9.-]+){0,2}?) +([A-Za-z]+s)\b")
            .unwrap();
    let mut found = BTreeSet::new();
    for (id, message) in messages {
        for segment in &message.segments {
            for captures in pattern.captures_iter(&segment.text) {
                let (variable, word) = (&captures[1], &captures[3]);
                if !NOT_NOUNS.contains(&word) && !segment.covered.contains(variable) {
                    found.insert((id.clone(), variable.to_string()));
                }
            }
        }
    }
    found
}

/// The pairs of rule (b): another catalog selects on the variable by plural category, and English
/// neither does nor writes `(s)`.
fn counts_selected_elsewhere(
    english: &BTreeMap<String, Message>,
    others: &[BTreeMap<String, Message>],
) -> BTreeSet<(String, String)> {
    let mut found = BTreeSet::new();
    for (id, message) in english {
        let neutral = message
            .segments
            .iter()
            .any(|segment| segment.text.contains("(s)"));
        for other in others {
            let Some(translated) = other.get(id) else {
                continue;
            };
            for variable in &translated.plural_selectors {
                if !message.plural_selectors.contains(variable) && !neutral {
                    found.insert((id.clone(), variable.clone()));
                }
            }
        }
    }
    found
}

fn other_catalogs() -> Vec<BTreeMap<String, Message>> {
    let mut locales: Vec<String> = fs::read_dir("assets/i18n")
        .expect("listing the catalogs")
        .map(|entry| entry.expect("a catalog directory").file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|locale| locale != REFERENCE)
        .collect();
    locales.sort();
    locales.iter().map(|locale| catalog(locale)).collect()
}

#[test]
fn english_counted_nouns_select_on_the_count() {
    let english = catalog(REFERENCE);
    let others = other_catalogs();
    // Guard against vacuity: a parse that finds nothing would pass.
    assert!(
        english.len() >= 2_000,
        "only {} English messages",
        english.len()
    );
    let selected_elsewhere = others
        .iter()
        .map(|other| {
            other
                .values()
                .filter(|m| !m.plural_selectors.is_empty())
                .count()
        })
        .max()
        .unwrap_or_default();
    assert!(
        selected_elsewhere >= 50,
        "only {selected_elsewhere} plural selectors in any catalog"
    );
    assert!(
        english
            .values()
            .filter(|m| !m.plural_selectors.is_empty())
            .count()
            >= 20,
        "the English catalog lost its plural selectors"
    );

    let flagged: BTreeSet<(String, String)> = plural_nouns_after_values(&english)
        .into_iter()
        .chain(counts_selected_elsewhere(&english, &others))
        .collect();
    let allowed: BTreeSet<(String, String)> = ALLOWED
        .iter()
        .map(|(id, variable, _)| (id.to_string(), variable.to_string()))
        .collect();

    let offenders: Vec<String> = flagged
        .difference(&allowed)
        .map(|(id, variable)| format!("{id} (${variable})"))
        .collect();
    assert!(
        offenders.is_empty(),
        "these English messages read as plural for a count of one; select on the count with \
         [one] / *[other], or add the pair to ALLOWED with its reason:\n{}",
        offenders.join("\n")
    );

    let stale: Vec<String> = allowed
        .difference(&flagged)
        .map(|(id, variable)| format!("{id} (${variable})"))
        .collect();
    assert!(
        stale.is_empty(),
        "these ALLOWED entries are no longer flagged; remove them:\n{}",
        stale.join("\n")
    );
}

/// The rules themselves: a bare plural after a count is flagged, and a selector, `(s)` and a verb
/// after a value are not.
#[test]
fn the_rules_tell_counted_plurals_apart() {
    let source = "\
bare = Converted {$count} files
two-words = Target: { $count } checked items
selected = { $count ->\n    [one] {$count} item\n   *[other] {$count} items\n}
inline = Run in { $seconds ->\n    [one] { $seconds } second\n   *[other] { $seconds } seconds\n} now
neutral = {$count} file(s)
verb = { $drive } is in use
after = { $count ->\n    [one] one\n   *[other] many\n} {$total} folders
";
    let resource = fluent_syntax::parser::parse(source).expect("the sample parses");
    let mut messages = BTreeMap::new();
    for entry in &resource.body {
        if let ast::Entry::Message(message) = entry {
            let mut collected = Message::default();
            walk(
                message.value.as_ref().unwrap(),
                &BTreeSet::new(),
                &mut collected,
            );
            messages.insert(message.id.name.to_string(), collected);
        }
    }
    let pair = |id: &str, variable: &str| (id.to_string(), variable.to_string());
    assert_eq!(
        plural_nouns_after_values(&messages),
        [
            pair("after", "total"),
            pair("bare", "count"),
            pair("two-words", "count")
        ]
        .into()
    );

    let mut translated = BTreeMap::new();
    for id in ["bare", "neutral", "selected", "verb"] {
        let mut message = Message::default();
        message
            .plural_selectors
            .insert(if id == "verb" { "drive" } else { "count" }.into());
        translated.insert(id.to_string(), message);
    }
    assert_eq!(
        counts_selected_elsewhere(&messages, &[translated]),
        [pair("bare", "count"), pair("verb", "drive")].into()
    );
}
