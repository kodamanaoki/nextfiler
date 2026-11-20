//! A translated message that can be shown with a count of one does not leave a bare plural noun
//! after the count (#3085).
//!
//! #3056 guards English only, and the translations drifted: `1 Sekunden`, `1 Konflikte`. A language
//! that distinguishes a plural either selects on the count (`{ $count -> [one] … *[other] … }`) or
//! words the message so that no noun takes the count.
//!
//! # Shape of the restriction
//!
//! The checked locales are those other than English whose catalog has at least one plural
//! selector, so a language without plural forms (ja, ko, zh-CN) is left out by itself. A
//! `(message, variable)` is a *counted* pair when
//!
//! - English selects on the variable with a plural category, or
//! - English writes the variable followed, within two words, by a word ending in `(s)`, or
//! - any catalog selects on the variable with a plural category.
//!
//! A counted pair is flagged in a locale when a segment that no selector on the variable covers
//! shows the value followed by whitespace and a word that starts with a letter. The unit for
//! seconds (`s`) and a neutral form (`autre(s)`) are not nouns.
//!
//! # Blind spot
//!
//! A message that no catalog selects on and whose English does not write `(s)` is not counted, so a
//! new message with a bare plural in a translation is caught only after English or some language
//! selects on it. A noun that the text separates from the value (`{$count} der {$kind}`) is not seen
//! either. A value passed as text never matches `[one]` and is not an issue of this rule. The
//! variants of a selector on the value are not read at all, so a plural noun left inside `[one]`
//! passes.
//!
//! # Exceptions
//!
//! [`ALLOWED`] names the pairs that are right as they are, each with its reason: a message reached
//! only with two or more, a constant, a participle or a noun that is the same in the singular.
//! Every entry must still be flagged, so a pair that was fixed or removed cannot linger in the list
//! and hide a later regression. English is guarded by `tests/i18n_english_plural_test.rs`.

// Not through `mod common;`; why is in the module's own documentation.
#[path = "common/ftl_plural.rs"]
mod ftl_plural;

use ftl_plural::{Message, catalog, mark};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

const REFERENCE: &str = "en";

/// Words that follow a value without being a counted noun: the unit for seconds, which reads the
/// same for any count and is required where a selector cannot be used (a fit-tested label, or a
/// value passed as text).
const UNITS: &[&str] = &["s"];

/// `(locale, message, variable, reason)` that read correctly without a plural selector.
const ALLOWED: &[(&str, &str, &str, &str)] = &[
    // Participles: no noun takes the count.
    (
        "de",
        "duplicate-selection",
        "count",
        "ausgewählt is a participle, not a counted noun",
    ),
    (
        "de",
        "status-selection",
        "count",
        "ausgewählt is a participle, not a counted noun",
    ),
    (
        "de",
        "status-selection-simple",
        "count",
        "ausgewählt is a participle, not a counted noun",
    ),
    // The noun is the same in the singular.
    (
        "de",
        "file-type-summary-total-with-folders",
        "folders",
        "Ordner is the same in the singular",
    ),
    (
        "de",
        "similar-sort-summary",
        "folders",
        "Ordner is the same in the singular",
    ),
    (
        "de",
        "toast-create-dirs-done",
        "created",
        "Ordner is the same in the singular",
    ),
    (
        "de",
        "toast-create-dirs-done-skipped",
        "created",
        "Ordner is the same in the singular",
    ),
    (
        "fr",
        "confirm-user-command-many-message",
        "count",
        "processus is the same in the singular",
    ),
    // Reached only with two or more.
    (
        "de",
        "toast-pinned-removed-count",
        "count",
        "one pin takes toast-pinned-removed",
    ),
    (
        "de",
        "toast-undo-selective-stopped",
        "total",
        "shown only after at least one step and before the last, so total is two or more",
    ),
    (
        "es",
        "confirmation-delete-multiple",
        "count",
        "one item takes confirmation-delete-single",
    ),
    (
        "fr",
        "confirmation-delete-multiple",
        "count",
        "one item takes confirmation-delete-single",
    ),
    (
        "es",
        "confirmation-delete-permanent-multiple",
        "count",
        "one item takes confirmation-delete-permanent-single",
    ),
    (
        "fr",
        "confirmation-delete-permanent-multiple",
        "count",
        "one item takes confirmation-delete-permanent-single",
    ),
    (
        "es",
        "dialog-attr-target-multiple",
        "count",
        "one item shows its name",
    ),
    (
        "fr",
        "dialog-attr-target-multiple",
        "count",
        "one item shows its name",
    ),
    (
        "es",
        "file-verify-verdict-match-multiple",
        "count",
        "one match takes file-verify-verdict-match",
    ),
    (
        "fr",
        "file-verify-verdict-match-multiple",
        "count",
        "one match takes file-verify-verdict-match",
    ),
    (
        "pt-BR",
        "file-verify-verdict-match-multiple",
        "count",
        "one match takes file-verify-verdict-match",
    ),
    // Constants, never one.
    ("de", "toast-tab-set-limit", "count", "TAB_SET_LIMIT (64)"),
    ("es", "toast-tab-set-limit", "count", "TAB_SET_LIMIT (64)"),
    ("fr", "toast-tab-set-limit", "count", "TAB_SET_LIMIT (64)"),
    // Neutral wording: no noun takes the count.
    (
        "pt-BR",
        "virtual-trash-summary-unrestorable",
        "count",
        "{ $count } dos itens selecionados: no noun takes the count",
    ),
];

/// Every catalog directory except the reference, with its messages.
fn translated_catalogs() -> BTreeMap<String, BTreeMap<String, Message>> {
    let mut locales: Vec<String> = fs::read_dir("assets/i18n")
        .expect("listing the catalogs")
        .map(|entry| entry.expect("a catalog directory").file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|locale| locale != REFERENCE)
        .collect();
    locales.sort();
    locales
        .into_iter()
        .map(|locale| {
            let messages = catalog(&locale);
            (locale, messages)
        })
        .collect()
}

/// The counted `(message, variable)` pairs: English selects on the variable, English writes `(s)`
/// after it, or any catalog selects on it.
fn counted_pairs(
    english: &BTreeMap<String, Message>,
    all: &[&BTreeMap<String, Message>],
) -> BTreeSet<(String, String)> {
    let neutral =
        Regex::new(r"\x01([a-z_][a-z0-9_]*)\x02((?: +[A-Za-z0-9.-]+){0,2}?) +[A-Za-z]+\(s\)")
            .unwrap();
    let mut found = BTreeSet::new();
    for (id, message) in english {
        for variable in &message.plural_selectors {
            found.insert((id.clone(), variable.clone()));
        }
        for segment in &message.segments {
            for captures in neutral.captures_iter(&segment.text) {
                found.insert((id.clone(), captures[1].to_string()));
            }
        }
    }
    for messages in all {
        for (id, message) in *messages {
            for variable in &message.plural_selectors {
                found.insert((id.clone(), variable.clone()));
            }
        }
    }
    found
}

/// The counted pairs of `messages` whose value is followed by a word that is not a unit and not a
/// neutral form, in a segment no selector on the variable covers.
fn bare_nouns_after_counts(
    messages: &BTreeMap<String, Message>,
    counted: &BTreeSet<(String, String)>,
) -> BTreeSet<(String, String)> {
    let mut found = BTreeSet::new();
    for (id, variable) in counted {
        let Some(message) = messages.get(id) else {
            continue;
        };
        let pattern = Regex::new(&format!(
            r"{}[ \u{{a0}}\u{{202f}}]+(\p{{L}}+)(\()?",
            regex::escape(&mark(variable))
        ))
        .unwrap();
        let bare = message
            .segments
            .iter()
            .filter(|segment| !segment.covered.contains(variable))
            .flat_map(|segment| pattern.captures_iter(&segment.text))
            .any(|captures| !UNITS.contains(&&captures[1]) && captures.get(2).is_none());
        if bare {
            found.insert((id.clone(), variable.clone()));
        }
    }
    found
}

#[test]
fn translated_counted_nouns_select_on_the_count() {
    let english = catalog(REFERENCE);
    let translated = translated_catalogs();
    let checked: BTreeMap<&String, &BTreeMap<String, Message>> = translated
        .iter()
        .filter(|(_, messages)| messages.values().any(|m| !m.plural_selectors.is_empty()))
        .collect();
    // Guard against vacuity: a parse that finds nothing would pass.
    for locale in ["de", "es", "fr", "pt-BR"] {
        assert!(
            checked.keys().any(|checked| checked.as_str() == locale),
            "{locale} is not among the checked locales: {:?}",
            checked.keys().collect::<Vec<_>>()
        );
    }
    let all: Vec<&BTreeMap<String, Message>> = translated.values().collect();
    let counted = counted_pairs(&english, &all);
    assert!(counted.len() >= 80, "only {} counted pairs", counted.len());

    let mut flagged = BTreeSet::new();
    for (locale, messages) in &checked {
        for (id, variable) in bare_nouns_after_counts(messages, &counted) {
            flagged.insert((locale.to_string(), id, variable));
        }
    }
    let allowed: BTreeSet<(String, String, String)> = ALLOWED
        .iter()
        .map(|(locale, id, variable, _)| (locale.to_string(), id.to_string(), variable.to_string()))
        .collect();

    let offenders: Vec<String> = flagged
        .difference(&allowed)
        .map(|(locale, id, variable)| format!("{locale}: {id} (${variable})"))
        .collect();
    assert!(
        offenders.is_empty(),
        "these translated messages can show a bare plural noun after a count of one; select on \
         the count with [one] / *[other], write the unit, or add the pair to ALLOWED with its \
         reason:\n{}",
        offenders.join("\n")
    );

    let stale: Vec<String> = allowed
        .difference(&flagged)
        .map(|(locale, id, variable)| format!("{locale}: {id} (${variable})"))
        .collect();
    assert!(
        stale.is_empty(),
        "these ALLOWED entries are no longer flagged; remove them:\n{}",
        stale.join("\n")
    );
}

/// The rule itself: a bare noun after a count is flagged, and a selector, a colon, parentheses, the
/// unit for seconds and a neutral form are not.
#[test]
fn the_translated_rule_tells_counted_nouns_apart() {
    let source = "\
bare = {$count} Dateien
selected = { $count ->\n    [one] {$count} Datei\n   *[other] {$count} Dateien\n}
colon = Dateien: {$count}
paren = Elemente ({$count})
unit = in {$seconds} s
neutral = {$count} autre(s)
nbsp = {$count}\u{a0}fichiers
";
    let messages = ftl_plural::parse_messages(source);
    let pair = |id: &str, variable: &str| (id.to_string(), variable.to_string());
    let counted: BTreeSet<(String, String)> = [
        pair("bare", "count"),
        pair("selected", "count"),
        pair("colon", "count"),
        pair("paren", "count"),
        pair("unit", "seconds"),
        pair("neutral", "count"),
        pair("nbsp", "count"),
    ]
    .into();
    assert_eq!(
        bare_nouns_after_counts(&messages, &counted),
        [pair("bare", "count"), pair("nbsp", "count")].into()
    );

    let english = ftl_plural::parse_messages(
        "wait = in {$seconds} second(s)\nplain = {$count} selected\nsel = { $n ->\n    [one] a\n   *[other] b\n}\n",
    );
    assert_eq!(
        counted_pairs(&english, &[]),
        [pair("wait", "seconds"), pair("sel", "n")].into()
    );
    let other = ftl_plural::parse_messages("plain = { $count ->\n    [one] x\n   *[other] y\n}\n");
    assert!(counted_pairs(&english, &[&other]).contains(&pair("plain", "count")));
}
