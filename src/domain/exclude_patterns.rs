//! Patterns excluded from a copy/move (`*.tmp;node_modules/`, #1406).
//!
//! Multiple `;`-separated elements are judged with OR, which is the same as the mask of
//! [`NameMatcher`](crate::domain::name_matcher), but here "match folders only" can be specified per
//! element with a trailing `/` (or `\`) — `node_modules/` does not exclude a file of the same name,
//! whereas `*.tmp` matches both files and folders (a folder named `*.tmp` can also be excluded).
//!
//! How wildcards are read is delegated to [`wildcard_to_regex`], shared with batch rename, filters
//! and search (keeping it single across the whole app).
//!
//! Matching is on **one name level** only (a path hierarchy cannot be written). In a transfer it is
//! carried as [`SubtreeFilter::Exclude`](crate::domain::file_system::SubtreeFilter::Exclude) in
//! [`TransferSource::subtree`](crate::domain::file_system::TransferSource::subtree), and the
//! expansion is done by `flatten_descend::expand_excluded`. The `exclude:` token of search (#1400)
//! is also made so that it can use this type to parse the value.

use regex::RegexBuilder;

/// The reason parsing exclude patterns failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExcludePatternError {
    /// An element has a separator character (`/` or `\`) at a position other than the trailing
    /// "folders only" specification. An exclude pattern represents only one name level and does not
    /// support the form that specifies a path hierarchy.
    PathSeparator(String),
}

/// One element of the exclude patterns.
#[derive(Clone, Debug)]
struct ExcludeElement {
    /// The original spelling (trimmed, including the trailing separator of folders-only). For
    /// comparison and display.
    source: String,
    /// A full-match regular expression (case-insensitive).
    regex: regex::Regex,
    /// Whether it is an element made by stripping a trailing `/` or `\` (matches folders only).
    dir_only: bool,
}

impl PartialEq for ExcludeElement {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source && self.dir_only == other.dir_only
    }
}

/// Exclude patterns (multiple `;`-separated elements, #1406).
#[derive(Clone, Debug, PartialEq)]
pub struct ExcludePatterns {
    elements: Vec<ExcludeElement>,
    /// The original text of the input (trimmed). For history storage and display.
    source: String,
}

impl ExcludePatterns {
    /// Builds exclude patterns from raw input.
    ///
    /// Each `;`-separated element is trimmed of leading and trailing whitespace, and empty elements
    /// are ignored. `Ok(None)` if all elements are empty or the input is only whitespace.
    ///
    /// If an element ends with a single `/` or `\`, what remains after stripping it becomes a name
    /// that "matches folders only". Without a trailing separator it matches both files and folders.
    /// If what remains after stripping contains a separator character (a separator in the middle,
    /// as in `a/b`), or what remains is empty (`/` alone), it returns
    /// [`ExcludePatternError::PathSeparator`] — an exclude pattern represents only one name level.
    pub fn parse(input: &str) -> Result<Option<Self>, ExcludePatternError> {
        let source = input.trim().to_string();
        let mut elements = Vec::new();
        for raw in source.split(';') {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let (body, dir_only) = match raw.strip_suffix(['/', '\\']) {
                Some(body) => (body, true),
                None => (raw, false),
            };
            if body.is_empty() || body.contains(['/', '\\']) {
                return Err(ExcludePatternError::PathSeparator(raw.to_string()));
            }
            let (pattern, _) = crate::domain::wildcard::wildcard_to_regex(body);
            let regex = RegexBuilder::new(&pattern)
                .case_insensitive(true)
                .build()
                // wildcard_to_regex always returns a compilable regular expression (literals are
                // already regex::escape'd, and character sets are already trial-compiled).
                .expect("wildcard_to_regex must produce a compilable pattern");
            elements.push(ExcludeElement {
                source: raw.to_string(),
                regex,
                dir_only,
            });
        }
        if elements.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self { elements, source }))
    }

    /// Whether `name` matches any of these exclude patterns. A folders-only element takes effect
    /// only when `is_dir` is true.
    pub fn excludes(&self, name: &str, is_dir: bool) -> bool {
        self.elements
            .iter()
            .any(|e| (!e.dir_only || is_dir) && e.regex.is_match(name))
    }

    /// The original text of the input (trimmed). For history storage and display.
    pub fn source(&self) -> &str {
        &self.source
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_slash_matches_dirs_only() {
        let p = ExcludePatterns::parse("node_modules/").unwrap().unwrap();
        assert!(p.excludes("node_modules", true));
        assert!(!p.excludes("node_modules", false));
    }

    #[test]
    fn plain_pattern_matches_both() {
        let p = ExcludePatterns::parse("*.tmp").unwrap().unwrap();
        assert!(p.excludes("a.tmp", false));
        assert!(p.excludes("a.tmp", true));
        assert!(!p.excludes("a.txt", false));
    }

    #[test]
    fn semicolon_separates() {
        let p = ExcludePatterns::parse("*.tmp;node_modules/")
            .unwrap()
            .unwrap();
        assert!(p.excludes("a.tmp", false));
        assert!(p.excludes("node_modules", true));
        assert!(!p.excludes("node_modules", false));
        assert!(!p.excludes("other", false));
    }

    #[test]
    fn case_insensitive() {
        let p = ExcludePatterns::parse("*.TMP").unwrap().unwrap();
        assert!(p.excludes("a.tmp", false));
        let p = ExcludePatterns::parse("Node_Modules/").unwrap().unwrap();
        assert!(p.excludes("node_modules", true));
    }

    #[test]
    fn inner_separator_is_error() {
        assert_eq!(
            ExcludePatterns::parse("a/b"),
            Err(ExcludePatternError::PathSeparator("a/b".to_string()))
        );
        assert_eq!(
            ExcludePatterns::parse("/x"),
            Err(ExcludePatternError::PathSeparator("/x".to_string()))
        );
        assert_eq!(
            ExcludePatterns::parse("/"),
            Err(ExcludePatternError::PathSeparator("/".to_string()))
        );
    }

    #[test]
    fn empty_is_none() {
        assert_eq!(ExcludePatterns::parse(""), Ok(None));
        assert_eq!(ExcludePatterns::parse(" ; "), Ok(None));
    }

    #[test]
    fn backslash_trailing_is_dir_only() {
        let p = ExcludePatterns::parse("build\\").unwrap().unwrap();
        assert!(p.excludes("build", true));
        assert!(!p.excludes("build", false));
    }
}
