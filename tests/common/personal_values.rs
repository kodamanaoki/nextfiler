//! Reads the values that must not be published from outside the repository, and searches for
//! them (#3266).
//!
//! The repository is public, so it holds neither the values nor anything they can be worked out
//! from: no fragments, no hashes, no permitted longer words, no descriptions. What it holds is the
//! **number of entries** the caller expects. Everything else comes from a local file, described in
//! `docs/dev/development/publishing.md`.
//!
//! # No message contains a value
//!
//! Entries are named by number, and the parts of a path that match a value are masked. The local
//! file is never named by its resolved path (the profile folder can itself be personal), and a
//! syntax error is reported without the text around it: the `Display` of `toml::de::Error` quotes
//! the offending line. For the same reason [`Entry`] has no `Debug`.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// Overrides the path of the local file.
pub const PATH_VARIABLE: &str = "NEXTFILER_PUBLISHING_VALUES";

/// The default place, relative to `%USERPROFILE%`. Not under AppData: there, writes made from a
/// packaged (MSIX) application can be redirected to a place other shells do not see.
const DEFAULT_PLACE: &[&str] = &[".nextfiler-dev", "publishing-values.toml"];

/// A shorter word would match unrelated text.
const MIN_LEN: usize = 4;

/// A value that must not appear in the tree. Both fields are in lower case.
pub struct Entry {
    value: String,
    /// Longer words that may contain the value, the longer one first. They are erased in this
    /// order before searching: erasing the shorter one first would break the longer one.
    allowed_within: Vec<String>,
}

/// Where the local file is. An override that is set but unusable is an error; it does not fall
/// back to the default place.
pub fn values_path(
    override_path: Option<OsString>,
    profile: Option<OsString>,
) -> Result<PathBuf, String> {
    let path = match override_path {
        Some(value) => PathBuf::from(value),
        None => {
            let profile = profile.ok_or("%USERPROFILE% is not set")?;
            DEFAULT_PLACE
                .iter()
                .fold(PathBuf::from(profile), |path, part| path.join(part))
        }
    };
    if !path.is_absolute() {
        return Err(format!(
            "the path of the values file must be absolute (check {PATH_VARIABLE})"
        ));
    }
    Ok(path)
}

/// Reads the local file, and requires exactly the entries `1..=expected`.
pub fn load(path: &Path, expected: usize) -> Result<Vec<Entry>, String> {
    let read_error = |e: std::io::Error| format!("the values file cannot be read ({:?})", e.kind());
    let real = fs::canonicalize(path).map_err(read_error)?;
    // A file inside a checkout can be committed by mistake. Any worktree counts, not only this one.
    for dir in real.ancestors().skip(1) {
        // An error here is not "there is none".
        if dir.join(".git").try_exists().map_err(read_error)? {
            return Err("the values file is inside a Git checkout; keep it outside".to_string());
        }
    }
    let text = fs::read_to_string(&real).map_err(read_error)?;
    // Windows editors may add a byte order mark.
    parse(text.strip_prefix('\u{feff}').unwrap_or(&text), expected)
}

/// Parses and validates the contents of the local file.
pub fn parse(text: &str, expected: usize) -> Result<Vec<Entry>, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e: toml::de::Error| {
        let line = e.span().map_or(0, |span| super::line_of(text, span.start));
        format!("the values file is not valid TOML (line {line})")
    })?;
    if table.keys().any(|key| key != "entry") {
        return Err("the values file has a top-level key other than `entry`".to_string());
    }
    let rows = table
        .get("entry")
        .and_then(toml::Value::as_array)
        .ok_or("the values file has no [[entry]]")?;
    if rows.len() != expected {
        return Err(format!(
            "the values file has {} entries, but {expected} are expected",
            rows.len()
        ));
    }

    let mut entries: Vec<Entry> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let number = index + 1;
        let fail = |what: &str| Err(format!("entry {number} of the values file: {what}"));
        let Some(row) = row.as_table() else {
            return fail("not a table");
        };
        if row
            .keys()
            .any(|key| !["id", "value", "allowed_within"].contains(&key.as_str()))
        {
            return fail("an unknown key");
        }
        if row.get("id").and_then(toml::Value::as_integer) != i64::try_from(number).ok() {
            return fail("`id` must be the position of the entry, counted from 1");
        }
        let Some(value) = row.get("value").and_then(toml::Value::as_str) else {
            return fail("`value` is missing or not a string");
        };
        // The comparison ignores case for ASCII only, so anything else could be missed. It also
        // rejects the surrounding whitespace that would make the search a no-op.
        if value.len() < MIN_LEN || !value.bytes().all(|b| b.is_ascii_graphic()) {
            return fail("`value` is too short, or is not made of visible ASCII characters only");
        }
        let value = value.to_ascii_lowercase();
        if entries.iter().any(|entry| entry.value == value) {
            return fail("the same value as an earlier entry");
        }
        // Required even when empty, so that dropping it is not mistaken for "none".
        let Some(words) = row.get("allowed_within").and_then(toml::Value::as_array) else {
            return fail("`allowed_within` is missing or not an array");
        };
        let mut allowed_within: Vec<String> = Vec::new();
        for word in words {
            let Some(word) = word.as_str().map(str::to_ascii_lowercase) else {
                return fail("a permitted word is not a string");
            };
            if !word.contains(&value) || word == value {
                return fail("a permitted word is not a longer word that contains the value");
            }
            // A permitted phrase would erase more of the text than a longer word does.
            if !word.bytes().all(|b| b.is_ascii_graphic()) {
                return fail("a permitted word is not made of visible ASCII characters only");
            }
            if allowed_within.contains(&word) {
                return fail("a permitted word is listed twice");
            }
            if allowed_within
                .last()
                .is_some_and(|previous| previous.len() < word.len())
            {
                return fail("list the permitted words from the longer one");
            }
            allowed_within.push(word);
        }
        entries.push(Entry {
            value,
            allowed_within,
        });
    }
    Ok(entries)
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

/// The byte positions of the value in `text`, outside the permitted words. `hits` counts the
/// permitted words.
fn find(entry: &Entry, text: &str, hits: &mut [usize]) -> Vec<usize> {
    let mut lowered = text.to_ascii_lowercase();
    for (allowed, hit) in entry.allowed_within.iter().zip(hits) {
        *hit += blank_out(&mut lowered, allowed);
    }
    lowered
        .match_indices(&entry.value)
        .map(|(at, _)| at)
        .collect()
}

/// `rel` with every occurrence of a value masked, permitted words included.
fn masked(entries: &[Entry], rel: &str) -> String {
    // Searched in the original and masked afterwards: values can overlap each other or themselves,
    // and masking one first would leave the rest of another visible.
    let lowered = rel.to_ascii_lowercase();
    let mut hidden = vec![false; rel.len()];
    for entry in entries {
        let value = entry.value.as_bytes();
        for (at, window) in lowered.as_bytes().windows(value.len()).enumerate() {
            if window == value {
                hidden[at..at + value.len()].fill(true);
            }
        }
    }
    rel.char_indices()
        .map(|(at, c)| if hidden[at] { '*' } else { c })
        .collect()
}

/// Searches `files` (repository-relative paths) for the entries, and returns a report of
/// everything that is wrong. `read` returns the contents of a file.
pub fn check(
    entries: &[Entry],
    files: &[String],
    read: impl Fn(&str) -> std::io::Result<Vec<u8>>,
) -> Result<(), String> {
    let mut scanned = 0usize;
    let mut skipped: Vec<&str> = Vec::new();
    let mut hits: Vec<Vec<usize>> = entries
        .iter()
        .map(|entry| vec![0; entry.allowed_within.len()])
        .collect();
    let mut report = String::new();

    for rel in files {
        let shown = masked(entries, rel);
        for (index, entry) in entries.iter().enumerate() {
            // A permitted word in a path does not count as its use in the tree.
            let mut ignored = vec![0; entry.allowed_within.len()];
            if !find(entry, rel, &mut ignored).is_empty() {
                let _ = writeln!(report, "  {shown}: entry {} (in the path)", index + 1);
            }
        }
        let bytes = read(rel).map_err(|e| format!("cannot read {shown} ({:?})", e.kind()))?;
        // Anything containing NUL is an archive or a disk image. Distinguished by contents, not by
        // extension.
        let text = match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text,
            _ => {
                skipped.push(rel);
                continue;
            }
        };
        scanned += 1;
        for (index, entry) in entries.iter().enumerate() {
            for at in find(entry, &text, &mut hits[index]) {
                let line = super::line_of(&text, at);
                let _ = writeln!(report, "  {shown}:{line}: entry {}", index + 1);
            }
        }
    }

    if files.is_empty() || scanned + skipped.len() != files.len() {
        return Err(format!(
            "the files that dropped out of the scan were miscounted ({scanned} scanned, {} \
             skipped, {} in total)",
            skipped.len(),
            files.len()
        ));
    }
    for rel in skipped {
        if !super::is_allowed_binary(rel) {
            let _ = writeln!(
                report,
                "  {}: cannot be read as text outside {:?}; check whether it really need not be \
                 scanned",
                masked(entries, rel),
                super::BINARY_PLACES
            );
        }
    }
    for (index, entry_hits) in hits.iter().enumerate() {
        for (word, hit) in entry_hits.iter().enumerate() {
            if *hit == 0 {
                let _ = writeln!(
                    report,
                    "  entry {}: permitted word {} is not in the tree at all; if its use is gone, \
                     remove it from the values file too",
                    index + 1,
                    word + 1
                );
            }
        }
    }
    if report.is_empty() {
        Ok(())
    } else {
        Err(report)
    }
}
