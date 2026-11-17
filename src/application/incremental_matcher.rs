//! Matching rules of incremental search (#864 / #1469).
//!
//! The **only place** where in-list search starting with `Shift+[A-Z]`
//! (`docs/dev/specs/operations/incremental_search.md`) decides "does this display name match the
//! current query".
//!
//! This decision used to be written as a direct `starts_with` in three places: the forward and
//! backward scans of `SearchController`, and the check at the start of a search of whether the
//! current item already matches. Adding a migemo branch as it was would reintroduce the same
//! omission every time an entry point is added (#1274 failed in the same way), so the rules are
//! closed in this type and the three places only call it.
//!
//! (The names of the callers are only given in prose. The application layer must not point at
//! presentation, even through a doc link.)
//!
//! When the migemo dictionary is missing, disabled, or has too many candidates, matching falls back
//! to **the same ASCII prefix match as before**.
//!
//! [`IncrementalMatchMode`] switches how a match is taken. The default,
//! [`Prefix`](IncrementalMatchMode::Prefix), is a match from the start of the display name (a
//! prefix match, not a substring match), and [`Substring`](IncrementalMatchMode::Substring) counts
//! a match anywhere in the name as a hit.

use crate::application::migemo::{
    CandidateSet, MigemoDictionary, NoCandidates, candidates, normalize_for_match, source_span,
};
use crate::domain::config::IncrementalSearchConfig;
use std::ops::Range;

/// The method of deciding a hit in incremental search (#1469).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IncrementalMatchMode {
    /// A match from the start of the display name (default).
    #[default]
    Prefix,
    /// A match anywhere in the display name.
    Substring,
}

impl IncrementalMatchMode {
    /// Decides the method from the settings. `None`, unset and empty values are
    /// [`Prefix`](Self::Prefix). A value with an unknown spelling falls back to
    /// [`Prefix`](Self::Prefix) after a warning (for the same reason as #1446 -- an invalid value
    /// should reset only this one item to its default, and not drag down the deserialization of the
    /// whole `AppConfig`).
    pub fn from_config(cfg: Option<&IncrementalSearchConfig>) -> Self {
        let Some(mode) = cfg.and_then(|cfg| cfg.match_mode.as_deref()) else {
            return Self::Prefix;
        };
        match mode.to_ascii_lowercase().as_str() {
            "prefix" => Self::Prefix,
            "substring" => Self::Substring,
            other => {
                log::warn!(
                    "unknown value of incremental_search.match_mode: {other} (defaulting to prefix)"
                );
                Self::Prefix
            }
        }
    }
}

/// A matcher for a single query.
///
/// Rebuilt only when the query changes. Looking up the dictionary for every display name would mean
/// 1,000 dictionary lookups per key press in a folder of 1,000 items.
#[derive(Debug)]
pub struct IncrementalMatcher {
    /// The lowercased query. Used for the ASCII match (the conventional behavior).
    query_lower: String,
    /// The migemo candidate set. `None` when there is no dictionary or there are too many
    /// candidates.
    candidates: Option<CandidateSet>,
    /// Whether migemo had a dictionary but the query was too broad to build a candidate set from
    /// (#3063). See [`migemo_too_broad`](Self::migemo_too_broad).
    too_broad: bool,
    /// The method of deciding a hit.
    mode: IncrementalMatchMode,
}

impl IncrementalMatcher {
    /// Builds a matcher from the query, the dictionary (if any) and the method of deciding a hit.
    pub fn new(query: &str, dict: Option<&MigemoDictionary>, mode: IncrementalMatchMode) -> Self {
        // Align to the same normal form as the display-name side (the query comes from `A-Z`, so it
        // is effectively just lowercasing, but not building the two things being compared with
        // different functions keeps them from diverging later).
        let query_lower = normalize_for_match(query);
        let built = dict.map(|dict| candidates::build(&query_lower, dict));
        let too_broad = matches!(built, Some(Err(NoCandidates::TooBroad)));
        let candidates = built.and_then(Result::ok);
        Self {
            query_lower,
            candidates,
            too_broad,
            mode,
        }
    }

    /// A matcher with no query. A placeholder while no search is running.
    pub fn empty() -> Self {
        Self {
            query_lower: String::new(),
            candidates: None,
            too_broad: false,
            mode: IncrementalMatchMode::Prefix,
        }
    }

    /// Finds the match range on the normalized key `name_key`.
    ///
    /// - [`Prefix`](IncrementalMatchMode::Prefix): the longer of the ASCII prefix match
    ///   (`0..query.len()`) and migemo's `longest_at(key, 0)`.
    /// - [`Substring`](IncrementalMatchMode::Substring): for each char boundary `s`, looks at ASCII
    ///   (`key[s..].starts_with(query)`) and migemo's `longest_at(key, s)`, and takes
    ///   the **leftmost** start position. For the same start position, the longer one.
    ///
    /// An empty query is always `0..0` (everything matches, as before).
    fn find_key(&self, name_key: &str) -> Option<Range<usize>> {
        if self.query_lower.is_empty() {
            return Some(0..0);
        }

        match self.mode {
            IncrementalMatchMode::Prefix => {
                let ascii_end = if name_key.starts_with(&self.query_lower) {
                    Some(self.query_lower.len())
                } else {
                    None
                };
                let migemo_end = self
                    .candidates
                    .as_ref()
                    .and_then(|set| set.longest_at(name_key, 0));
                let end = match (ascii_end, migemo_end) {
                    (Some(a), Some(m)) => Some(a.max(m)),
                    (Some(a), None) => Some(a),
                    (None, Some(m)) => Some(m),
                    (None, None) => None,
                };
                end.map(|end| 0..end)
            }
            IncrementalMatchMode::Substring => {
                let mut best: Option<Range<usize>> = None;
                for (start, _) in name_key.char_indices() {
                    let ascii_end = if name_key[start..].starts_with(&self.query_lower) {
                        Some(start + self.query_lower.len())
                    } else {
                        None
                    };
                    let migemo_end = self
                        .candidates
                        .as_ref()
                        .and_then(|set| set.longest_at(name_key, start));
                    let end = match (ascii_end, migemo_end) {
                        (Some(a), Some(m)) => Some(a.max(m)),
                        (Some(a), None) => Some(a),
                        (None, Some(m)) => Some(m),
                        (None, None) => None,
                    };
                    if let Some(end) = end {
                        // The leftmost start position takes priority. Once one has been found,
                        // start positions to its right need not be looked at (the scan may stop as
                        // soon as the left priority is settled).
                        if let Some(current) = &best {
                            if current.start < start {
                                break;
                            }
                            if current.start == start && current.end >= end {
                                continue;
                            }
                        }
                        best = Some(start..end);
                    }
                }
                best
            }
        }
    }

    /// Whether the display name `name` matches the current query.
    ///
    /// Case is ignored, and Unicode composed forms are aligned before comparing
    /// ([`normalize_for_match`]). If there are migemo candidates, a candidate match counts as a hit
    /// **in addition to** the ASCII match (a name that used to match never stops matching).
    pub fn matches(&self, name: &str) -> bool {
        self.find_key(&normalize_for_match(name)).is_some()
    }

    /// The range within the display name `name` that matches the current query (a byte range on the
    /// original `name`). `None` if it does not match.
    pub fn match_span(&self, name: &str) -> Option<Range<usize>> {
        let name_key = normalize_for_match(name);
        let key_range = self.find_key(&name_key)?;
        Some(source_span(name, key_range))
    }

    /// Whether it holds a migemo candidate set (for tests and diagnostics).
    pub fn has_migemo_candidates(&self) -> bool {
        self.candidates.is_some()
    }

    /// Whether migemo has **not decided yet** for this query: a dictionary is loaded, but the
    /// reading is so broad that its candidates exceed
    /// [`MAX_CANDIDATES`](crate::application::migemo::MAX_CANDIDATES) (`ka` → `か`, #3063).
    ///
    /// A miss under such a matcher is not "nothing matches the query" -- it is "only ASCII was
    /// looked at". The incremental search still resets the query on it, but remembers it and tries
    /// the next character on it first, or the syllable that the next character would narrow down
    /// is lost. Always `false` without a dictionary, so the ASCII-only behavior is unchanged.
    pub fn migemo_too_broad(&self) -> bool {
        self.too_broad
    }

    /// Whether it has a query (is non-empty).
    pub fn has_query(&self) -> bool {
        !self.query_lower.is_empty()
    }

    /// The **single definition** of the incremental search hit rule (name match, plus checked items
    /// only during a mark search). `SearchController::is_hit` and the scroll markers of the list
    /// view (#2294) go through here.
    pub fn is_hit(&self, name: &str, marked_only: bool, is_checked: bool) -> bool {
        self.matches(name) && (!marked_only || is_checked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dict() -> MigemoDictionary {
        MigemoDictionary::parse("けっさん\t決算\nほうこく\t報告\n")
    }

    #[test]
    fn falls_back_to_ascii_prefix_without_dictionary() {
        // Without a dictionary it is the conventional ASCII prefix match. The acceptance criterion
        // "the conventional search does not degrade even when no dictionary is placed" is this.
        let matcher = IncrementalMatcher::new("re", None, IncrementalMatchMode::Prefix);
        assert!(matcher.matches("README.md"));
        assert!(matcher.matches("report.txt"));
        assert!(!matcher.matches("決算資料.xlsx"));
        assert!(!matcher.has_migemo_candidates());
    }

    /// A dictionary in which the syllable `か` alone is over the candidate limit, as in the real
    /// yet-another-migemo-dict (12,268 candidates, #3063), while `かい` is narrow.
    fn dict_with_broad_ka() -> MigemoDictionary {
        let mut text = String::from("かいぎ\t会議\n");
        for i in 0..(crate::application::migemo::MAX_CANDIDATES + 10) {
            text.push_str(&format!("か{i}\tダミー{i}\n"));
        }
        MigemoDictionary::parse(&text)
    }

    #[test]
    fn too_broad_query_is_reported_as_undecided() {
        let dict = dict_with_broad_ka();

        let ka = IncrementalMatcher::new("ka", Some(&dict), IncrementalMatchMode::Prefix);
        assert!(
            !ka.has_migemo_candidates(),
            "premise: `か` is over the limit"
        );
        assert!(
            ka.migemo_too_broad(),
            "a query over the limit is undecided, not a plain miss"
        );

        let kai = IncrementalMatcher::new("kai", Some(&dict), IncrementalMatchMode::Prefix);
        assert!(!kai.migemo_too_broad(), "`かい` is narrow enough");
        assert!(kai.matches("会議資料.txt"));

        // A query with no reading at all is a real miss, not undecided.
        let empty = IncrementalMatcher::new("q", Some(&dict), IncrementalMatchMode::Prefix);
        assert!(!empty.migemo_too_broad());

        // Without a dictionary nothing is ever undecided (the ASCII-only behavior is unchanged).
        let no_dict = IncrementalMatcher::new("ka", None, IncrementalMatchMode::Prefix);
        assert!(!no_dict.migemo_too_broad());
    }

    #[test]
    fn ascii_prefix_is_case_insensitive() {
        let matcher = IncrementalMatcher::new("RE", None, IncrementalMatchMode::Prefix);
        assert!(matcher.matches("readme.md"));
        assert!(matcher.matches("README.md"));
    }

    #[test]
    fn matches_japanese_name_with_dictionary() {
        let dict = dict();
        let matcher = IncrementalMatcher::new("kessan", Some(&dict), IncrementalMatchMode::Prefix);
        assert!(matcher.matches("決算資料.xlsx"));
        assert!(!matcher.matches("報告書.docx"));
    }

    #[test]
    fn ascii_prefix_still_wins_with_dictionary() {
        // Even with a dictionary, the ASCII prefix match stays alive. An English-letter name
        // starting with `kessan` also matches.
        let dict = dict();
        let matcher = IncrementalMatcher::new("kessan", Some(&dict), IncrementalMatchMode::Prefix);
        assert!(matcher.matches("kessan_report.txt"));
    }

    #[test]
    fn empty_matcher_matches_everything() {
        // `starts_with("")` of an empty query is always true. It is a placeholder while no search
        // is running, so it is never used for a scan, but the behavior is made explicit.
        let matcher = IncrementalMatcher::empty();
        assert!(matcher.matches("anything"));
    }

    #[test]
    fn matches_only_at_the_head() {
        let dict = dict();
        let matcher = IncrementalMatcher::new("kessan", Some(&dict), IncrementalMatchMode::Prefix);
        assert!(
            !matcher.matches("2026年決算.xlsx"),
            "a prefix match, not a substring match"
        );
    }

    #[test]
    fn matches_decomposed_names() {
        // The scan passes the raw display name, so normalization is this type's responsibility.
        // It must match even a decomposed dakuten (file names from macOS).
        let dict = MigemoDictionary::parse("がっこう\t学校\n");
        let matcher = IncrementalMatcher::new("gakkou", Some(&dict), IncrementalMatchMode::Prefix);

        assert!(matcher.matches("学校案内.pdf"), "a composed kanji name");
        assert!(
            matcher.matches("か\u{3099}っこう.txt"),
            "a decomposed hiragana name (a bare to_lowercase() alone would not match)"
        );
    }

    #[test]
    fn prefix_span_covers_query() {
        let matcher = IncrementalMatcher::new("re", None, IncrementalMatchMode::Prefix);
        assert_eq!(matcher.match_span("README.md"), Some(0..2));
    }

    #[test]
    fn substring_mode_matches_middle() {
        let matcher = IncrementalMatcher::new("port", None, IncrementalMatchMode::Substring);
        assert!(matcher.matches("report.txt"));
        assert_eq!(matcher.match_span("report.txt"), Some(2..6));
    }

    #[test]
    fn prefix_mode_rejects_middle() {
        let matcher = IncrementalMatcher::new("port", None, IncrementalMatchMode::Prefix);
        assert!(!matcher.matches("report.txt"));
    }

    #[test]
    fn migemo_span_picks_longest_candidate() {
        // `kes` is `け` + the unsettled `s` (including the sokuon), so both `けっ` (-> `決`) and `けっさん`
        // (-> `決算`; `"けっさん".starts_with("けっ")` puts it in the same candidate set) become
        // candidates.
        let dict = MigemoDictionary::parse("けっ\t決\nけっさん\t決算\n");
        let matcher = IncrementalMatcher::new("kes", Some(&dict), IncrementalMatchMode::Prefix);
        assert_eq!(
            matcher.match_span("決算資料.xlsx"),
            Some(0.."決算".len()),
            "picks up `決算`, not just `決`"
        );
    }

    #[test]
    fn substring_mode_applies_to_migemo() {
        let dict = MigemoDictionary::parse("けっさん\t決算\n");
        let matcher =
            IncrementalMatcher::new("kessan", Some(&dict), IncrementalMatchMode::Substring);
        let name = "2026年決算.xlsx";
        assert!(matcher.matches(name));
        let start = "2026年".len();
        let end = start + "決算".len();
        assert_eq!(matcher.match_span(name), Some(start..end));
    }

    #[test]
    fn leftmost_match_wins() {
        // ASCII matches the leading `port`, and migemo matches the trailing `決算`. The left one is
        // taken.
        let dict = MigemoDictionary::parse("けっさん\t決算\n");
        let matcher =
            IncrementalMatcher::new("kessan", Some(&dict), IncrementalMatchMode::Substring);
        // To also apply the query on the ASCII side, `kessan` is mixed into the name as it is.
        let name = "kessan決算.txt";
        assert_eq!(matcher.match_span(name), Some(0.."kessan".len()));
    }

    #[test]
    fn match_span_maps_decomposed_name() {
        let dict = MigemoDictionary::parse("がっこう\t学校\n");
        let matcher = IncrementalMatcher::new("gakkou", Some(&dict), IncrementalMatchMode::Prefix);
        let decomposed = "か\u{3099}っこう.txt";
        assert_eq!(
            matcher.match_span(decomposed),
            Some(0..decomposed.len() - ".txt".len())
        );
    }

    #[test]
    fn from_config_falls_back_on_unknown() {
        let cfg = IncrementalSearchConfig {
            match_mode: Some("fuzzy".to_string()),
            ..Default::default()
        };
        assert_eq!(
            IncrementalMatchMode::from_config(Some(&cfg)),
            IncrementalMatchMode::Prefix
        );

        let cfg = IncrementalSearchConfig {
            match_mode: Some("SUBSTRING".to_string()),
            ..Default::default()
        };
        assert_eq!(
            IncrementalMatchMode::from_config(Some(&cfg)),
            IncrementalMatchMode::Substring
        );

        assert_eq!(
            IncrementalMatchMode::from_config(None),
            IncrementalMatchMode::Prefix
        );
    }

    #[test]
    fn has_query_false_for_empty() {
        assert!(!IncrementalMatcher::empty().has_query());
        let matcher = IncrementalMatcher::new("re", None, IncrementalMatchMode::Prefix);
        assert!(matcher.has_query());
    }

    #[test]
    fn is_hit_requires_check_only_in_marked_mode() {
        let matcher = IncrementalMatcher::new("re", None, IncrementalMatchMode::Prefix);
        // When marked_only is false, the check state is irrelevant.
        assert!(matcher.is_hit("report.txt", false, false));
        assert!(matcher.is_hit("report.txt", false, true));
        // When marked_only is true, only checked items match.
        assert!(!matcher.is_hit("report.txt", true, false));
        assert!(matcher.is_hit("report.txt", true, true));
        // If the name does not match, it does not match regardless of marked_only and the check
        // state.
        assert!(!matcher.is_hit("notes.txt", true, true));
        assert!(!matcher.is_hit("notes.txt", false, true));
    }
}
