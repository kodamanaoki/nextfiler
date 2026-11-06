//! A message that selects on a plural category receives its count as a number (#2960).
//!
//! Fluent compares a string selector literally, so `count = n.to_string()` never matches `[one]`:
//! it builds, every other test stays green, and one item reads as plural (policy §4.3). The check
//! reads the arguments of `fl!` in the source, because at run time the wrong value is a valid
//! string. It sees what is spelled in the call: a `String` held in a local variable, or a count that
//! goes through `tr_args`, is not detected.

use regex::Regex;
use std::collections::BTreeSet;
use std::fs;
use walkdir::WalkDir;

/// Every `(message, variable)` that selects on a plural category, in any catalog.
fn plural_selectors() -> BTreeSet<(String, String)> {
    let key = Regex::new(r"^([a-z][a-z0-9-]*) *=").unwrap();
    let selector = Regex::new(r"\{ *\$([a-z_][a-z0-9_]*) *->").unwrap();
    let category = Regex::new(r"^\s*\*?\[(zero|one|two|few|many)\]").unwrap();
    let mut found = BTreeSet::new();
    let catalogs = WalkDir::new("assets/i18n")
        .into_iter()
        .map(|entry| entry.expect("walking the catalogs"))
        .filter(|entry| entry.file_name() == "nextfiler.ftl");
    for catalog in catalogs {
        let source = fs::read_to_string(catalog.path()).expect("reading a catalog");
        let (mut message, mut variable) = (String::new(), String::new());
        for line in source.lines() {
            if let Some(captures) = key.captures(line) {
                message = captures[1].to_string();
            }
            if let Some(captures) = selector.captures(line) {
                variable = captures[1].to_string();
            }
            if category.is_match(line) {
                found.insert((message.clone(), variable.clone()));
            }
        }
    }
    found
}

/// The arguments after a message ID, up to the parenthesis that closes the call, split at the
/// commas that are not nested.
fn arguments_after(text: &str) -> Vec<&str> {
    let (mut depth, mut start, mut arguments) = (0, 0, Vec::new());
    for (index, c) in text.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => {
                arguments.push(&text[start..index]);
                return arguments;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                arguments.push(&text[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    arguments
}

#[test]
fn messages_that_select_on_a_count_receive_a_number() {
    let selectors = plural_selectors();
    // Guard against vacuity: the German catalog alone holds more than this.
    assert!(selectors.len() >= 50, "only {} selectors", selectors.len());

    let sources: Vec<(String, String)> = WalkDir::new("src")
        .into_iter()
        .map(|entry| entry.expect("walking the source"))
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "rs"))
        .map(|entry| {
            let text = fs::read_to_string(entry.path()).expect("reading a source file");
            (entry.path().display().to_string(), text)
        })
        .collect();

    let (mut calls, mut strings) = (0, Vec::new());
    for (message, variable) in &selectors {
        let literal = format!("\"{message}\"");
        let assignment = format!("{variable} =");
        for (path, text) in &sources {
            for (position, _) in text.match_indices(&literal) {
                calls += 1;
                let rest = &text[position + literal.len()..];
                let passed_as_text = arguments_after(rest).iter().any(|argument| {
                    let argument = argument.trim();
                    argument.starts_with(&assignment)
                        && (argument.contains(".to_string()") || argument.contains("format!"))
                });
                if passed_as_text {
                    strings.push(format!("{path}: {message} ({variable})"));
                }
            }
        }
    }
    assert!(calls >= 50, "only {calls} calls were read");
    assert!(
        strings.is_empty(),
        "these calls pass a count as a string, which never matches [one]:\n{}",
        strings.join("\n")
    );
}
