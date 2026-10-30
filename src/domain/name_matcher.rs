//! Matching rules for display names (#642 / #859 / #860 / #1444).
//!
//! Shared by the instant filter (#642 / #859), the bulk marking by pattern (#860 / #1444), and the
//! `term` of search (#2217, which `SearchMatcher` delegates to). There is a single order of
//! discrimination:
//!
//! 1. A `m/…/` form is a **regular expression** (#1444, from AFxW). A partial match is the
//!    default, case is ignored, and `(?-i)` can make it case-sensitive.
//! 2. Otherwise, if it contains `*` / `?`, it is a **whole-name match of a wildcard mask** (#859).
//! 3. If it is neither, it is a **partial match** (#642, as before).
//!
//! Multiple masks separated by `;` are judged with OR.
//!
//! If the filter and the marking each held their own, the same `img[0-9]?.txt` would produce
//! mismatches such as "it stays under the filter but is not marked". Fixing the reading in this one
//! place keeps the meaning of a pattern, as the user sees it, single across the whole app (the
//! interpretation of each wildcard itself is held by [`wildcard_to_regex`], shared with batch
//! rename (#936)).
//!
//! [`parse_masks`](NameMatcher::parse_masks) / [`from_masks`](NameMatcher::from_masks)
//! (always-hidden patterns, whole-name match per element) **do not read regular expressions** —
//! each line of the settings is a container written as the name itself, so it would be worse if a
//! name starting with `m/` could no longer be hidden with them.

use crate::domain::wildcard::wildcard_to_regex;
use regex::{Regex, RegexBuilder};

/// The prefix of a regular-expression specification (`m/…/` of AFxW, #1444).
const REGEX_PREFIX: &str = "m/";
/// The closing of a regular-expression specification.
const REGEX_SUFFIX: char = '/';

/// The matching method (#642 / #859 / #1444). It switches automatically by the shape of the input
/// ([the order of discrimination is at the head of the module](self)).
enum Matcher {
    /// Partial match (#642, as before). The matching term uses [`NameMatcher::query`] as is.
    /// Typing `report` also matches `monthly_report.txt`.
    Substring,
    /// **Whole-name match** of wildcard masks (#859). `*.txt` narrows to the extension txt only.
    /// Multiple masks separated by semicolons, like `*.jpg;*.png`, are ORed, and a name matches if
    /// any of them matches.
    Mask(Vec<Regex>),
    /// A regular expression (`m/…/`, #1444). It is matched against the **name in its original
    /// spelling** (before lowercasing) — see [`NameMatcher::matches`].
    Regex(Regex),
}

/// The reason the input could not be interpreted by [`NameMatcher::parse`] /
/// [`try_parse`](NameMatcher::try_parse).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamePatternError {
    /// It starts with `m/` but has no closing `/`.
    UnterminatedRegex,
    /// The body is empty, like `m//`.
    EmptyRegex,
    /// It cannot be compiled as a regular expression. The content is one line extracted from the
    /// message of the regex crate ([`reason_of`]).
    InvalidRegex(String),
}

/// Extracts **the one line to show the user** from an error of the regex crate.
///
/// That message spans several lines, and the reason that matters is on the last line:
///
/// ```text
/// regex parse error:
///     [a-
///     ^^
/// error: unclosed character class
/// ```
///
/// Passing this to a toast as is lines up the heading (`regex parse error:`), the pattern and the
/// caret line before the reason, and the reason that matters gets buried (before #2772 a toast was
/// one fixed-width line with the tail elided, so it was cut at `regex parse error:…` and **only
/// the reason disappeared**). Pick the reason's line itself instead.
fn reason_of(message: &str) -> String {
    message
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or(message)
        .to_string()
}

/// The marker for interpreting as a mask. If it contains either `*` or `?` it is a mask
/// (whole-name match), otherwise a partial match. Square brackets alone do not switch (the reason
/// is in [`NameMatcher::new`]).
const MASK_TRIGGERS: [char; 2] = ['*', '?'];

/// Whether the input is read as a mask (whether it contains [`MASK_TRIGGERS`]). The search side
/// (`SearchQuery::server_search_needle` / `supports_query` of Everything) also decides "is it a
/// mask" in this one place (#2217).
pub fn is_mask(input: &str) -> bool {
    input.contains(MASK_TRIGGERS)
}

/// Whether the input is read as a `m/…/` regular expression (#1444). Together with [`is_mask`],
/// the one place for **the entry points that read the term other than for matching**
/// (`SearchQuery::server_search_needle` and `supports_query` of Everything) to decide "a term that
/// cannot be sent to the index / server".
pub fn is_regex(input: &str) -> bool {
    input.trim().starts_with(REGEX_PREFIX)
}

/// A matcher for display names (#642 / #859 / #860).
pub struct NameMatcher {
    /// The trimmed input itself. For partial match and mask it is lowercased, and it is compared
    /// in this form on the premise that the display name being matched is also already lowercased.
    /// Only a regular expression (`m/…/`, #1444) is **not lowercased** — matching is done against
    /// the original spelling, so it is held here exactly as written.
    query: String,
    matcher: Matcher,
}

impl NameMatcher {
    /// Builds a matcher from raw input. `None` if it is empty after trimming (including
    /// whitespace only).
    ///
    /// Input for which [`try_parse`](Self::try_parse) returns `Err` (an unclosed `m/`, an empty
    /// body, a regular expression that cannot be compiled) is **not turned into no condition
    /// (`None`)**; it falls back to a partial match of the lowercased trimmed input itself. If it
    /// were turned into `None`, `SearchQuery::is_empty` of search would slip through still as "has
    /// a condition" and become a scan of everything — falling back to a partial match of the string
    /// as written (which hardly ever appears in local names, so effectively 0 hits) is safer than
    /// having a mistyped regular expression turn into a match of everything.
    pub fn parse(input: &str) -> Option<Self> {
        match Self::try_parse(input) {
            Ok(matcher) => matcher,
            // The reason we do not go through [`Self::new`] here is that when a broken regular
            // expression contains `*` / `?` (such as `m/*.txt`), that would turn it into a mask =
            // **whole-name match**. That changes the reading from the "partial match of the string
            // as written" promised above, so the fallback is always built as a partial match.
            Err(_) => {
                let trimmed = input.trim();
                (!trimmed.is_empty()).then(|| Self {
                    query: trimmed.to_lowercase(),
                    matcher: Matcher::Substring,
                })
            }
        }
    }

    /// Builds a matcher from raw input. **The only parsing point that discriminates `m/…/` and
    /// `*` / `?`** ([the order of discrimination is at the head of the module](self)).
    ///
    /// `Ok(None)` if it is empty after trimming. Input starting with `m/` is read as a regular
    /// expression, and the reason for a failure is returned as [`NamePatternError`] (the caller can
    /// show the reason to the user). Anything else goes to mask / partial match as before.
    pub fn try_parse(input: &str) -> Result<Option<Self>, NamePatternError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let Some(body) = trimmed.strip_prefix(REGEX_PREFIX) else {
            return Ok(Some(Self::new(trimmed.to_lowercase())));
        };
        // Take the body from the trimmed input before lowercasing — lowercasing would break the
        // meaning of `\D` `\S` `\W` and `(?-i)`. The closing looks at only the last character (so
        // that a `/` inside a character class need not be escaped).
        let Some(body) = body.strip_suffix(REGEX_SUFFIX) else {
            return Err(NamePatternError::UnterminatedRegex);
        };
        if body.is_empty() {
            return Err(NamePatternError::EmptyRegex);
        }
        let regex = RegexBuilder::new(body)
            .case_insensitive(true)
            .build()
            .map_err(|e| NamePatternError::InvalidRegex(reason_of(&e.to_string())))?;
        Ok(Some(Self {
            // The trimmed input itself in the `m/…/` form, not lowercased.
            query: trimmed.to_string(),
            matcher: Matcher::Regex(regex),
        }))
    }

    /// Builds a matcher from a non-empty `query` that is already trimmed and lowercased.
    ///
    /// It is interpreted as a mask only when it contains `*` / `?`. If input containing only square
    /// brackets (such as `[2024]report`) were arbitrarily read as a character class, files with
    /// such names could no longer be found by partial match, so the marker for switching modes is
    /// limited to `*` / `?`, the same as the masks of traditional file managers.
    fn new(query: String) -> Self {
        let masks = is_mask(&query)
            .then(|| compile_masks(&query))
            .filter(|masks: &Vec<Regex>| !masks.is_empty());
        let matcher = match masks {
            Some(masks) => Matcher::Mask(masks),
            None => Matcher::Substring,
        };
        Self { query, matcher }
    }

    /// Always interprets `;`-separated masks as a **whole-name match** (even without `*` / `?` it
    /// is still treated as a mask, and does not fall back to a partial match as
    /// [`parse`](Self::parse) does). The form for reading from a single input field. If the element
    /// boundaries are already decided, use [`from_masks`](Self::from_masks).
    pub fn parse_masks(input: &str) -> Option<Self> {
        Self::from_masks(&input.split(';').collect::<Vec<_>>())
    }

    /// For always-hidden patterns (#1457). Interprets **each element as one whole-name match
    /// mask** (even without `*` / `?` it is still treated as a mask, and does not fall back to a
    /// partial match as [`parse`](Self::parse) does). A `;` inside an element is the character
    /// itself, not a separator — on Windows `a;b` is a valid file name, so re-splitting `['a;b']`
    /// at `;` would fail to hide `a;b` and hide the unrelated `a` and `b` (PR#2158 review P2).
    ///
    /// Hiding is an operation where "you cannot notice that it disappeared", so we avoid having the
    /// input `desktop.ini` pick up an unrelated name such as `xdesktop.ini.bak` by partial match.
    /// Each element is trimmed and lowercased, empty elements are discarded, and if none is left,
    /// `None`.
    pub fn from_masks<S: AsRef<str>>(masks: &[S]) -> Option<Self> {
        let masks: Vec<String> = masks
            .iter()
            .map(|m| m.as_ref().trim().to_lowercase())
            .filter(|m| !m.is_empty())
            .collect();
        let compiled: Vec<Regex> = masks
            .iter()
            .filter_map(|mask| Regex::new(&wildcard_to_regex(mask).0).ok())
            .collect();
        (!compiled.is_empty()).then(|| Self {
            // For display. The element boundaries are held by `compiled` (this is never re-split at `;`).
            query: masks.join(";"),
            matcher: Matcher::Mask(compiled),
        })
    }

    /// The trimmed input itself (lowercased except for a regular expression; see the field note of
    /// [`query`](Self::query)).
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Whether the display name matches. `name` is the original spelling and `name_lower` is
    /// lowercased — Substring / Mask look at `name_lower`, but only Regex looks at `name` in its
    /// original spelling (lowercasing would kill `(?-i)` and `[A-Z]`). The caller must pass
    /// **both**.
    pub fn matches(&self, name: &str, name_lower: &str) -> bool {
        match &self.matcher {
            Matcher::Substring => name_lower.contains(&self.query),
            Matcher::Mask(masks) => masks.iter().any(|mask| mask.is_match(name_lower)),
            Matcher::Regex(regex) => regex.is_match(name),
        }
    }
}

/// Compiles a group of semicolon-separated masks into whole-name-match regular expressions (#859).
///
/// Empty elements (the tail of `*.jpg;` or a doubled separator) are skipped. The interpretation of
/// each mask is shared with the wildcard mode of batch rename (#936) ([`wildcard_to_regex`]). That
/// conversion turns an invalid character class into a literal, so `Regex::new` effectively never
/// fails, but a mask that does fail is ignored (if all of them fail, [`NameMatcher::new`] falls
/// back to a partial match).
fn compile_masks(query: &str) -> Vec<Regex> {
    query
        .split(';')
        .map(str::trim)
        .filter(|mask| !mask.is_empty())
        .filter_map(|mask| Regex::new(&wildcard_to_regex(mask).0).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a matcher from raw input and judges against a name in its original spelling
    /// (lowercasing is done internally).
    fn matches(input: &str, name: &str) -> bool {
        let lower = name.to_lowercase();
        NameMatcher::parse(input)
            .expect("non-empty input")
            .matches(name, &lower)
    }

    #[test]
    fn is_mask_is_the_single_trigger() {
        assert!(is_mask("*.txt"));
        assert!(is_mask("a?b"));
        assert!(!is_mask("[2024]report"));
        assert!(!is_mask("plain"));
        assert!(!is_mask(""));
    }

    #[test]
    fn blank_input_yields_no_matcher() {
        assert!(NameMatcher::parse("").is_none());
        assert!(NameMatcher::parse("   ").is_none());
    }

    #[test]
    fn query_is_trimmed_and_lowercased() {
        let m = NameMatcher::parse("  *.TXT  ").expect("non-empty input");
        assert_eq!(m.query(), "*.txt");
    }

    #[test]
    fn plain_input_matches_as_substring() {
        // Input without `*` / `?` is a partial match (the previous behavior of #642).
        assert!(matches("report", "monthly_report.txt"));
        assert!(!matches("report", "notes.txt"));
    }

    #[test]
    fn wildcard_input_matches_whole_name() {
        // Containing `*` / `?` makes it a whole-name match of a mask (#859).
        assert!(matches("*.txt", "notes.txt"));
        assert!(!matches("*.txt", "notes.txt.bak"));
        assert!(matches("?.txt", "a.txt"));
        assert!(!matches("?.txt", "ab.txt"));
    }

    #[test]
    fn semicolon_separated_masks_are_ored() {
        assert!(matches("*.jpg;*.png", "photo.jpg"));
        assert!(matches("*.jpg;*.png", "photo.png"));
        assert!(!matches("*.jpg;*.png", "photo.gif"));
        // Empty elements and surrounding whitespace are skipped.
        assert!(matches(" *.jpg ; ; *.png ;", "photo.png"));
    }

    #[test]
    fn matching_is_case_insensitive() {
        // The matching term is lowercased, on the premise that the other side receives an already
        // lowercased name.
        assert!(matches("*.TXT", "notes.txt"));
        assert!(matches("REPORT", "monthly_report.txt"));
    }

    #[test]
    fn brackets_alone_stay_substring() {
        // If input of square brackets alone were read as a character class, files with such names
        // could no longer be found.
        assert!(matches("[2024]report", "x[2024]report.txt"));
    }

    #[test]
    fn parse_masks_forces_whole_name_match() {
        let m = NameMatcher::parse_masks("desktop.ini").expect("non-empty input");
        assert!(m.matches("desktop.ini", "desktop.ini"));
        assert!(!m.matches("xdesktop.ini.bak", "xdesktop.ini.bak"));

        let m = NameMatcher::parse_masks("Thumbs.db;*.tmp").expect("non-empty input");
        assert!(m.matches("thumbs.db", "thumbs.db"));
        assert!(m.matches("a.tmp", "a.tmp"));
        assert!(!m.matches("thumbs.db.bak", "thumbs.db.bak"));

        assert!(NameMatcher::parse_masks("  ").is_none());
        assert!(NameMatcher::parse_masks(";;").is_none());
    }

    #[test]
    fn from_masks_keeps_element_boundaries() {
        // `a;b` is a valid file name on Windows. Reading a `;` inside an element as a separator would
        // fail to hide that name and hide the unrelated `a` and `b` (PR#2158 review P2).
        let m = NameMatcher::from_masks(&["a;b", " *.TMP "]).expect("non-empty input");
        assert!(m.matches("a;b", "a;b"));
        assert!(!m.matches("a", "a"));
        assert!(!m.matches("b", "b"));
        assert!(m.matches("x.tmp", "x.tmp"));
        assert!(NameMatcher::from_masks::<&str>(&[]).is_none());
        assert!(NameMatcher::from_masks(&["  ", ""]).is_none());
    }

    #[test]
    fn regex_form_matches_the_original_name_anywhere() {
        // It is a partial match unless anchored, but `^` works (it hits mixed-case names by default too).
        assert!(matches(r"m/^img\d+/", "IMG12.jpg"));
        assert!(!matches(r"m/^img\d+/", "x_img1.jpg"));
    }

    #[test]
    fn a_regex_can_opt_out_of_case_insensitivity() {
        // A test that fails if only lowercased names are passed (it guards the two-argument form).
        assert!(matches("m/(?-i)^IMG/", "IMG12.jpg"));
        assert!(!matches("m/(?-i)^IMG/", "img02.png"));
    }

    #[test]
    fn the_regex_form_wins_over_the_mask_triggers() {
        // `m/.*\.txt/` contains `*` but is not read as a mask
        // (as a mask it would be a whole-name match and should not hit `a_report.txt.bak`).
        assert!(matches(r"m/.*\.txt/", "report.txt"));
        assert!(matches(r"m/.*\.txt/", "a_report.txt.bak"));
    }

    #[test]
    fn an_invalid_regex_falls_back_to_a_literal_substring() {
        assert!(matches!(
            NameMatcher::try_parse("m/[a-/"),
            Err(NamePatternError::InvalidRegex(_))
        ));
        // It becomes neither a match of everything nor no condition; it falls back to a partial match
        // of the string as written (the `matches` helper assumes that `NameMatcher::parse` returns
        // `Some`).
        assert!(matches("m/[a-/", "x m/[a-/ y"));
        assert!(!matches("m/[a-/", "report.txt"));
    }

    #[test]
    fn an_unterminated_regex_falls_back_too() {
        // `NameMatcher` does not implement `Debug`, so `unwrap_err` cannot be used (it cannot display
        // the `Ok` side's value and fails to meet the requirement). Convert to
        // `Option<NamePatternError>` with `.err()` and then compare.
        assert_eq!(
            NameMatcher::try_parse("m/^img").err(),
            Some(NamePatternError::UnterminatedRegex)
        );
        assert_eq!(
            NameMatcher::try_parse("m/").err(),
            Some(NamePatternError::UnterminatedRegex)
        );
        assert_eq!(
            NameMatcher::try_parse("m//").err(),
            Some(NamePatternError::EmptyRegex)
        );
        // It falls back to a partial match (searching for the string `m/^img` itself).
        assert!(matches("m/^img", "x m/^img y"));
        assert!(!matches("m/^img", "image.jpg"));
    }

    #[test]
    fn a_broken_regex_with_a_mask_trigger_still_falls_back_to_a_substring() {
        // `m/*.txt` has no closing and also contains `*`. If the fallback were built via
        // `NameMatcher::new`, it would be read as a mask (whole-name match) and hit an unrelated
        // name such as `m/a.txt`.
        assert!(matches("m/*.txt", "x m/*.txt y"));
        assert!(!matches("m/*.txt", "m/a.txt"));
        assert!(!matches("m/*.txt", "a.txt"));
    }

    #[test]
    fn is_regex_is_the_routing_trigger() {
        assert!(is_regex("m/^r/"));
        assert!(is_regex("  m/^r/  "), "it is judged after trimming");
        assert!(!is_regex("m"));
        assert!(!is_regex("*.txt"));
        assert!(!is_regex(""));
    }

    #[test]
    fn mask_only_parsers_do_not_read_the_regex_form() {
        // The settings container (always-hidden patterns) must be able to hide a name that itself
        // starts with `m/`.
        let m = NameMatcher::parse_masks("m/^img/").expect("non-empty input");
        assert!(m.matches("m/^img/", "m/^img/"));
        assert!(!m.matches("img1.jpg", "img1.jpg"));

        let m = NameMatcher::from_masks(&["m/^img/"]).expect("non-empty input");
        assert!(m.matches("m/^img/", "m/^img/"));
        assert!(!m.matches("img1.jpg", "img1.jpg"));
    }

    #[test]
    fn the_reason_line_is_taken_from_the_regex_error() {
        // The format of the regex crate itself (the reason is on the last line).
        let raw = "regex parse error:\n    [a-\n    ^^\nerror: unclosed character class\n";
        assert_eq!(reason_of(raw), "error: unclosed character class");
        // A message of only one line stays as is.
        assert_eq!(reason_of("boom"), "boom");
        // If empty, it falls back to the original string (it does not lose the reason and output an
        // empty string).
        assert_eq!(reason_of("   "), "   ");
    }
}
