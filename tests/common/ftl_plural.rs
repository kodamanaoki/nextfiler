//! The parser of Fluent catalogs that the two plural tests share (#3056, #3085).
//!
//! It turns a catalog into messages made of text segments, with the values a segment shows marked
//! in the text and the variables a plural selector has settled recorded per segment. Both
//! `i18n_english_plural_test` and `i18n_translated_plural_test` include this one file, so a fix to
//! the parser cannot loosen only one of them.
//!
//! They include it with `#[path]` instead of through `tests/common/mod.rs`: `common` is the source
//! scanner that the other checks share, and every test that declares `mod common;` would compile a
//! catalog parser it never uses.

use fluent_syntax::ast;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

/// Plural categories of CLDR. A selector with one of these keys picks a form by the count.
const CATEGORIES: &[&str] = &["zero", "one", "two", "few", "many"];

/// One stretch of text with the values it shows, and the variables a plural selector around it has
/// already settled.
pub(crate) struct Segment {
    pub(crate) text: String,
    pub(crate) covered: BTreeSet<String>,
}

/// A message of one catalog: its text segments, and the variables it selects on by plural category.
#[derive(Default)]
pub(crate) struct Message {
    pub(crate) segments: Vec<Segment>,
    pub(crate) plural_selectors: BTreeSet<String>,
}

/// The placeholder of a variable inside a segment's text.
pub(crate) fn mark(variable: &str) -> String {
    format!("\u{1}{variable}\u{2}")
}

pub(crate) fn catalog(locale: &str) -> BTreeMap<String, Message> {
    let path = format!("assets/i18n/{locale}/nextfiler.ftl");
    let source = fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {path}: {e}"));
    parse_labeled(&source, &path)
}

/// Parses the source of a catalog into its messages.
pub(crate) fn parse_messages(source: &str) -> BTreeMap<String, Message> {
    parse_labeled(source, "the sample")
}

/// [`parse_messages`], naming `label` (the catalog's path) when the source does not parse.
fn parse_labeled(source: &str, label: &str) -> BTreeMap<String, Message> {
    let resource = fluent_syntax::parser::parse(source)
        .unwrap_or_else(|(_, errors)| panic!("{label}: {errors:?}"));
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
