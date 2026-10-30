//! Matching of wildcard patterns that point at locations (`\\server\*`, `Z:\*`, `C:\work`)
//! (#1375 / #1471).
//!
//! Shared by the exclusion of automatic refresh (`[watch] excludes`, #1375) and the exclusion of
//! automatic loading of the preview (`[preview] excludes`, #1471). **If the same `\\server\share`
//! pointed at a different range in watching and in the preview, the user could not infer how one
//! works from how the other works**, so normalization and the way of walking up are placed in this
//! one place (moved as is from what `WatchTuning` used to hold).
//!
//! How a wildcard is read is itself left to [`wildcard_to_regex`] (one for the whole app).

use crate::domain::wildcard::wildcard_to_regex;
use regex::Regex;
use std::path::Path;

/// The normal form used for matching (applied to both the pattern side and the path side).
///
/// - Drops surrounding whitespace and lowercases (Windows paths do not distinguish case).
/// - **Drops the trailing separator.** When walking up ancestors with `Path::parent()`, only the
///   root comes back with a separator (the parent of `\\server\share\deep` is `\\server\share\`,
///   and the parent of `C:\work` is `C:\`). If it were not dropped, the `\\server\share` that a
///   user writes naturally would not hit what is under that share — it misses in the most painful
///   way: **the user thinks the whole server is excluded, but it is not**.
fn normalize_for_match(text: &str) -> String {
    text.trim()
        .trim_end_matches(['\\', '/'])
        .trim()
        .to_lowercase()
}

/// A set of patterns that point at locations.
#[derive(Debug, Clone, Default)]
pub struct PathPatterns {
    /// The normalized original text (trimmed and lowercased, with empty elements removed).
    ///
    /// One-to-one with [`regexes`](Self::regexes), and [`PartialEq`] compares this. [`Regex`] has
    /// no equality comparison, so the **input**, not the compiled result, is the basis of identity.
    patterns: Vec<String>,
    /// `patterns` compiled into whole-match regular expressions. The path being matched is also
    /// lowercased before use.
    regexes: Vec<Regex>,
}

impl PartialEq for PathPatterns {
    fn eq(&self, other: &Self) -> bool {
        self.patterns == other.patterns
    }
}

impl Eq for PathPatterns {}

impl PathPatterns {
    /// Builds from a raw list of patterns. Elements of only whitespace are discarded.
    pub fn new<S: AsRef<str>>(raw: &[S]) -> Self {
        let patterns: Vec<String> = raw
            .iter()
            .map(|p| normalize_for_match(p.as_ref()))
            .filter(|p| !p.is_empty())
            .collect();
        // `wildcard_to_regex` turns an invalid character class into a literal, so `Regex::new`
        // effectively never fails, but a pattern that does fail falls to the "does not match" side.
        let regexes = patterns
            .iter()
            .filter_map(|p| Regex::new(&wildcard_to_regex(p).0).ok())
            .collect();
        Self { patterns, regexes }
    }

    /// Whether there is no pattern at all.
    pub fn is_empty(&self) -> bool {
        self.regexes.is_empty()
    }

    /// Whether `path` itself, or any of its ancestors, matches a pattern.
    ///
    /// **A pattern points at a folder and hits that folder itself and everything under it.**
    /// Because matching walks from `path` itself up to the root, writing a single line
    /// `\\server\share` hits anywhere under it. It also hits `path` itself, so a way of writing
    /// that points directly at files, such as `C:\work\*.log`, works as well.
    ///
    /// A UNC path cannot be walked all the way up by the server name alone (`\\server\share` is
    /// the root), so to point per server, write `\\server\*` (this pattern matches the path itself
    /// directly).
    ///
    /// Matching is done between lowercased strings (Windows paths do not distinguish case). A name
    /// containing an unpaired surrogate becomes a replacement character through `to_string_lossy`,
    /// but what is decided here is only "whether to touch it" and not a judgment of identity, so it
    /// is handled differently from the matching key of #1563.
    pub fn matches_at_or_under(&self, path: &Path) -> bool {
        if self.regexes.is_empty() {
            return false;
        }
        let mut current = Some(path);
        while let Some(p) = current {
            // Match with **both** the separator-terminated and the separator-less form. How the root
            // is represented changes by route, so with only one of them a natural way of writing
            // would be missed:
            //
            // - Separator-less only … `Z:\*` (the whole drive) does not hit the drive root itself.
            // - Separator-terminated only … `\\server\share` does not hit what is under it
            //   (`Path::parent()` returns the root with a separator, as `\\server\share\`).
            let raw = p.to_string_lossy().trim().to_lowercase();
            let trimmed = normalize_for_match(&raw);
            if self
                .regexes
                .iter()
                .any(|re| re.is_match(&raw) || re.is_match(&trimmed))
            {
                return true;
            }
            current = p.parent();
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patterns(raw: &[&str]) -> PathPatterns {
        PathPatterns::new(raw)
    }

    /// A pattern that points at a share hits what is under it even via the root that
    /// `Path::parent()` returns with a separator (`\\server\share\`). If the trailing separator were
    /// not dropped, the user would think the server is excluded but it would not be.
    #[test]
    fn a_share_pattern_covers_its_subtree() {
        let p = patterns(&[r"\\server\share"]);
        assert!(p.matches_at_or_under(Path::new(r"\\server\share\deep\a.txt")));
        assert!(!p.matches_at_or_under(Path::new(r"\\server\other\a.txt")));
    }

    /// `Z:\*` also hits the drive root itself (which can only be represented with a separator).
    #[test]
    fn a_drive_pattern_covers_the_root_itself() {
        let p = patterns(&[r"Z:\*"]);
        assert!(p.matches_at_or_under(Path::new(r"Z:\")));
        assert!(!p.matches_at_or_under(Path::new(r"C:\")));
    }

    /// Case, surrounding whitespace and a trailing separator affect neither identity nor matching.
    /// Empty elements are discarded.
    #[test]
    fn spelling_variants_are_normalized() {
        assert_eq!(patterns(&[r" C:\Work\ "]), patterns(&[r"c:\work"]));
        assert!(patterns(&["", "  "]).is_empty());
        assert!(patterns(&[r"C:\WORK"]).matches_at_or_under(Path::new(r"c:\work\x")));
    }
}
