//! The input format of pattern marking (#1487).
//!
//! A single input field of `G` (mark by pattern) carries three things: **what to target** (limiting
//! by kind), **how to move the marks** (add / remove / invert), and **how to read the name** (the
//! conventional matching rule / a regular expression). The format is
//!
//! ```text
//! [switch...] pattern
//! ```
//!
//! | Switch | Meaning |
//! | --- | --- |
//! | `-D` | Target only folders |
//! | `-F` | Target only files |
//! | `-U` | **Remove** the marks of the matching rows |
//! | `-!` | **Invert each** mark of the matching rows |
//! | `--` | End the switch section here (everything after is the pattern) |
//!
//! How the pattern is read is delegated wholesale to [`NameMatcher`], shared with the `term` of the
//! immediate filter and search (#1444) -- the form `m/…/` is a regular expression (derived from
//! `あふw`), a pattern containing `*` / `?` is a whole-name match of a mask, and one without them is
//! a substring match.
//!
//! # Condition tokens (#1459)
//!
//! The pattern part, after the switches are removed, reads not only the name but also the search
//! token grammar of [`ItemCondition`] (`size:>1MB` `after:2026-01-01` `before:…` `type:file`
//! `attr:hidden` and their aliases). The name part can be omitted, and `size:>1MB` alone is valid.
//! The reading is aligned with the immediate filter and search in one place (`ItemCondition` /
//! `SearchQuery`), and a second parse is not done here (do not add another language for writing
//! conditions, #1474).
//!
//! The metadata conditions (`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`, #2572
//! / #2578) are retained. Their values are those the full scan of the list (`MetadataScanJob`) put
//! on the comparison key; they are received through the `metadata` argument of
//! [`MarkPatternMatcher::matches`] and evaluated (unscanned or valueless means no match). Waiting
//! for the scan when some rows have not been scanned yet is the caller's job, decided when
//! [`MarkPatternSpec::reads_metadata`] is true.
//!
//! Other tokens whose evaluation needs I/O or a scan (`content:` / `empty:` / `tag:` / `in:` /
//! `exclude:`) are refused with [`MarkPatternError::UnsupportedToken`]. A token with a known key
//! whose value cannot be read (`size:big` and so on) is refused with
//! [`MarkPatternError::UnreadableToken`] -- in both cases **silently falling back to no condition
//! would run the marks over every row while the user thinks they narrowed it down**, so the mode is
//! not dismissed and a toast tells the user (see the implementation of [`MarkPatternSpec::parse`]
//! for the order of the checks).
//!
//! `size:` does not describe the size of a folder, so a condition containing `size:` never matches
//! a folder (the existing specification of `SearchQuery`. Even when combined with `-D` of #1487, it
//! is not that the `-D` check fails first; the result is a mismatch because both take effect).
//!
//! **There is a constraint that collides when whitespace and the spelling of a known key line up
//! inside a regular expression** (`m/^img type:\d+$/` and so on): `SearchQuery::parse_omnibar_text`
//! reads the whole pattern as a whitespace-separated token sequence and then builds the name part
//! (`term`), so `m/…/` is not treated as one continuous token, and if the spelling of a known key
//! such as `type:` comes after whitespace in the middle of a regular expression, only that part is
//! consumed as a condition token and drops out of `term` (the regular expression is reconstructed
//! in a broken form). `m/…/` without whitespace is not subject to this constraint.
//!
//! **For input that has even one condition token, consecutive whitespace in the name part is folded
//! into one** (the same reading as the immediate filter and search --
//! `SearchQuery::parse_omnibar_text` reassembles the whitespace-separated token sequence with
//! `join(" ")`). **Input of only a name (no condition token) does not go through this folding and
//! matches the original pattern string as it is**, so consecutive whitespace and the whitespace
//! inside `m/a  b/` are kept.
//!
//! # Names that cannot be told apart from switches
//!
//! What is consumed as a switch is **only a token that matches a spelling in the table above
//! exactly**; an unknown spelling such as `-old*.txt` ends the switch section there and becomes the
//! start of the pattern. `--` is provided for when the user wants to target a name that is itself
//! `-D` (`-- -D`). If it were made "ignore unknown switches silently", a single mistyped character
//! would make the switch vanish and **the marks would run over every row while the user thinks they
//! narrowed it down** -- so the failure direction is tilted toward "treat it as a pattern (= almost
//! nothing matches)". Everything after `--` is treated as the pattern part, so condition tokens
//! (`size:` / `after:` / `before:` and so on) are read there as well, as before (`-- size:>1MB` is
//! interpreted as a condition, not as a name `size:>1MB`. To make that itself a name, the way the
//! name part is read cannot be changed, so the only option is to choose a spelling for the pattern
//! that does not collide with a condition token).
//!
//! # Separate empty from error
//!
//! Empty input (the existing "apply nothing and close" path) and input with only switches and no
//! pattern are returned as different things ([`MarkPatternError`]). In the latter the user **typed
//! something** but nothing moves at all, so closing silently would hide a typo.

use crate::application::item_condition::{ItemCondition, ItemConditionMatcher};
use crate::application::item_model::MetadataKey;
use crate::domain::file_system::FileItem;
use crate::domain::name_matcher::{NameMatcher, NamePatternError};
use crate::domain::virtual_path::SearchQuery;

/// The explicit terminator of the switch section.
const SWITCH_TERMINATOR: &str = "--";

/// Whether to narrow the target by kind (`-D` / `-F`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KindScope {
    /// No restriction (the default without a switch).
    #[default]
    All,
    /// Folders only (`-D`).
    DirsOnly,
    /// Files only (`-F`).
    FilesOnly,
}

impl KindScope {
    /// Whether rows of this kind are included in the target.
    fn accepts(self, is_dir: bool) -> bool {
        match self {
            Self::All => true,
            Self::DirsOnly => is_dir,
            Self::FilesOnly => !is_dir,
        }
    }
}

/// How to move the marks of the matching rows (`-U` / `-!`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MarkAction {
    /// Add (the default without a switch, the behavior since #860). Existing marks are not removed.
    #[default]
    Mark,
    /// Remove (`-U`).
    Unmark,
    /// Invert each row individually (`-!`).
    ///
    /// This is different from the **set** toggle (`mark-pattern-toggle`) of "remove if all the
    /// matching rows are already marked, otherwise add". This one inverts per row, so applied to a
    /// half-marked state, the rows that were marked and the rows that were not are swapped.
    Invert,
}

/// The result of parsing one input of `G` (#1487 / #1444 / #1459).
pub struct MarkPatternSpec {
    scope: KindScope,
    action: MarkAction,
    condition: ItemCondition,
}

/// The reason the input could not be made into a matcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkPatternError {
    /// The input is only whitespace. **The user typed nothing**, so the caller may close silently
    /// (the existing behavior since #860).
    Blank,
    /// Only switches and no pattern (only `-D`, `m//` and so on), or neither a name nor a condition
    /// remains after the condition tokens are dropped (only `-D`, only `content:x`, and so on).
    MissingPattern,
    /// It starts with `m/` but has no closing `/`.
    UnterminatedRegex,
    /// It cannot be compiled as a regular expression. The content is the message of the regex
    /// crate.
    InvalidRegex(String),
    /// A condition token with a known key whose value cannot be read (`size:big` and so on, in the
    /// spelling of the input).
    UnreadableToken(Vec<String>),
    /// A token dropped from matching because its evaluation needs I/O or a scan (`content` /
    /// `empty` / `tag` / `in` / `exclude`). Metadata conditions do not come here (they wait for the
    /// scan and are evaluated, #2578).
    UnsupportedToken(Vec<&'static str>),
}

impl MarkPatternSpec {
    /// Parses from the raw input.
    ///
    /// The order of the checks is "token with an unreadable value -> dropped token -> no condition
    /// remains -> unreadable name (regular expression)" -- the same order as
    /// `filtered_transfer_refusal` (`file_operation_controller::operations`) of conditional copy /
    /// move (#1451) (the language for writing conditions is unified into `ItemCondition`, and a
    /// second parse is not done here).
    pub fn parse(input: &str) -> Result<Self, MarkPatternError> {
        if input.trim().is_empty() {
            return Err(MarkPatternError::Blank);
        }
        let (scope, action, pattern) = split_switches(input);
        if pattern.is_empty() {
            return Err(MarkPatternError::MissingPattern);
        }
        let unreadable = SearchQuery::unreadable_condition_tokens(pattern);
        if !unreadable.is_empty() {
            return Err(MarkPatternError::UnreadableToken(unreadable));
        }
        let parsed = ItemCondition::parse_for_listing(pattern);
        if !parsed.dropped.is_empty() {
            return Err(MarkPatternError::UnsupportedToken(parsed.dropped));
        }
        if parsed.condition.is_empty() {
            return Err(MarkPatternError::MissingPattern);
        }
        // For input with no condition token (only a name), the original pattern string is used as
        // the name part as it is, rather than the result that `SearchQuery::parse_omnibar_text`
        // folded by whitespace-split -> `join(" ")` -- to avoid a regression where consecutive
        // whitespace and the whitespace inside `m/a  b/` is silently folded into one (see
        // "consecutive whitespace" in the module doc). When there is a condition token, it is
        // folded as it currently is.
        let mut without_term = parsed.query.clone();
        without_term.term = String::new();
        let (condition, name_term) = if without_term.is_empty() {
            let mut query = parsed.query;
            query.term = pattern.to_string();
            (ItemCondition::from_query(&query), pattern)
        } else {
            (parsed.condition, parsed.query.term.as_str())
        };
        if let Err(e) = NameMatcher::try_parse(name_term) {
            return Err(match e {
                NamePatternError::UnterminatedRegex => MarkPatternError::UnterminatedRegex,
                // `m//` is reported as "no pattern", as before.
                NamePatternError::EmptyRegex => MarkPatternError::MissingPattern,
                NamePatternError::InvalidRegex(reason) => MarkPatternError::InvalidRegex(reason),
            });
        }
        Ok(Self {
            scope,
            action,
            condition,
        })
    }

    /// Whether it has a metadata condition (#2572). If true, matching needs scanned values.
    pub fn reads_metadata(&self) -> bool {
        self.condition.reads_metadata()
    }

    /// How to move the marks of the matching rows.
    pub fn action(&self) -> MarkAction {
        self.action
    }

    /// Builds a matcher to reuse over one scan. Building one per item would repeat the lowercasing
    /// and the time-zone resolution of dates on the `ItemCondition` side as many times as there are
    /// items.
    pub fn matcher(&self) -> MarkPatternMatcher<'_> {
        MarkPatternMatcher {
            scope: self.scope,
            condition: self.condition.matcher(),
        }
    }
}

/// A matcher built by [`MarkPatternSpec::matcher`] and reused over one scan.
pub struct MarkPatternMatcher<'a> {
    scope: KindScope,
    condition: ItemConditionMatcher<'a>,
}

impl MarkPatternMatcher<'_> {
    /// Whether `item` matches all of kind, name and condition.
    ///
    /// Lowercasing is done inside. A regular expression (`m/…/`) looks at the name in its original
    /// spelling, so the caller must not lowercase it beforehand.
    ///
    /// `metadata` is the value with the scan state of that row. When there is a metadata condition,
    /// `None`, unscanned and valueless are a mismatch (it is not looked at if there is no
    /// condition).
    pub fn matches(&self, item: &FileItem, metadata: Option<&MetadataKey>) -> bool {
        if !self.scope.accepts(item.is_dir()) {
            return false;
        }
        let name_lower = item.name.to_lowercase();
        self.condition.matches_with_metadata(
            item,
            &name_lower,
            metadata.and_then(MetadataKey::value),
        )
    }
}

/// Consumes the leading switches and returns `(kind, action, remaining pattern)`.
///
/// When two switches of the same axis are written, **the later one wins** (`-D -F` is files only).
/// Making the last one written take effect is easier to fix than rejecting, as a "contradiction",
/// an input where an earlier switch remained in the middle of retyping.
fn split_switches(input: &str) -> (KindScope, MarkAction, &str) {
    let mut scope = KindScope::default();
    let mut action = MarkAction::default();
    let mut rest = input.trim_start();

    loop {
        let token = rest.split_whitespace().next().unwrap_or("");
        if token.is_empty() {
            break;
        }
        let consumed = if token == SWITCH_TERMINATOR {
            true
        } else if let Some(next) = switch_scope(token) {
            scope = next;
            false
        } else if let Some(next) = switch_action(token) {
            action = next;
            false
        } else {
            break;
        };
        rest = rest[token.len()..].trim_start();
        if consumed {
            break;
        }
    }

    (scope, action, rest.trim_end())
}

/// The spellings of the kind switches (case is ignored).
fn switch_scope(token: &str) -> Option<KindScope> {
    match token.to_ascii_lowercase().as_str() {
        "-d" => Some(KindScope::DirsOnly),
        "-f" => Some(KindScope::FilesOnly),
        _ => None,
    }
}

/// The spellings of the action switches (case is ignored).
fn switch_action(token: &str) -> Option<MarkAction> {
    match token.to_ascii_lowercase().as_str() {
        "-u" => Some(MarkAction::Unmark),
        "-!" => Some(MarkAction::Invert),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use crate::domain::item_metadata::MetadataSortValues;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn spec(input: &str) -> MarkPatternSpec {
        MarkPatternSpec::parse(input).expect("input that can be parsed")
    }

    fn err(input: &str) -> MarkPatternError {
        MarkPatternSpec::parse(input)
            .err()
            .expect("input that cannot be parsed")
    }

    fn file(name: &str, is_dir: bool) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            if is_dir {
                FileType::Directory
            } else {
                FileType::File
            },
            0,
            None,
            0,
        )
    }

    fn sized(mut item: FileItem, size: u64) -> FileItem {
        item.size = size;
        item
    }

    fn modified(mut item: FileItem, at: SystemTime) -> FileItem {
        item.last_modified = Some(at);
        item
    }

    /// Matches against an item with display name `name` and kind `is_dir` (a helper for
    /// compatibility with existing tests).
    fn matches(spec: &MarkPatternSpec, name: &str, is_dir: bool) -> bool {
        spec.matcher().matches(&file(name, is_dir), None)
    }

    #[test]
    fn a_bare_pattern_keeps_the_previous_behaviour() {
        // Without a switch the behavior is exactly that since #860 -- all kinds, add, the rules of
        // NameMatcher.
        let s = spec("*.txt");
        assert_eq!(s.action(), MarkAction::Mark);
        assert!(matches(&s, "notes.txt", false));
        assert!(matches(&s, "notes.txt", true), "the kind is not restricted");
        assert!(
            !matches(&s, "notes.txt.bak", false),
            "a mask is a whole-name match"
        );
    }

    #[test]
    fn kind_switches_limit_the_target() {
        assert!(matches(&spec("-D *"), "src", true));
        assert!(!matches(&spec("-D *"), "a.txt", false));
        assert!(matches(&spec("-F *"), "a.txt", false));
        assert!(!matches(&spec("-F *"), "src", true));
    }

    #[test]
    fn action_switches_choose_how_marks_move() {
        assert_eq!(spec("*.txt").action(), MarkAction::Mark);
        assert_eq!(spec("-U *.txt").action(), MarkAction::Unmark);
        assert_eq!(spec("-! *.txt").action(), MarkAction::Invert);
    }

    #[test]
    fn switches_are_case_insensitive_and_combine() {
        let s = spec("-d -u *");
        assert_eq!(s.action(), MarkAction::Unmark);
        assert!(matches(&s, "src", true));
        assert!(!matches(&s, "a.txt", false));
    }

    #[test]
    fn the_last_switch_on_an_axis_wins() {
        // Do not reject the middle of retyping; make the last one written take effect.
        assert!(matches(&spec("-D -F *"), "a.txt", false));
        assert!(!matches(&spec("-D -F *"), "src", true));
        assert_eq!(spec("-U -! *").action(), MarkAction::Invert);
        assert_eq!(spec("-! -U *").action(), MarkAction::Unmark);
    }

    #[test]
    fn an_unknown_switch_starts_the_pattern() {
        // If a mistyped switch were silently dropped, it would run over every row while the user
        // thinks they narrowed it down.
        let s = spec("-Z *.txt");
        assert_eq!(s.action(), MarkAction::Mark);
        assert!(
            !matches(&s, "notes.txt", false),
            "`-Z *.txt` as a whole is the pattern"
        );
        // A mask that starts with a hyphen can also be written as is.
        assert!(matches(&spec("-old*.txt"), "-old1.txt", false));
    }

    #[test]
    fn a_switch_after_the_pattern_is_part_of_the_pattern() {
        // The switch section is only at the start. A `-D` in the middle becomes part of the
        // pattern.
        let s = spec("*.txt -D");
        assert!(!matches(&s, "notes.txt", false));
        assert!(matches(&s, "notes.txt -d", false));
    }

    #[test]
    fn the_terminator_lets_a_switch_spelling_be_the_pattern() {
        let s = spec("-- -D");
        assert_eq!(s.action(), MarkAction::Mark);
        // `-D` contains no `*` / `?`, so it is a substring match (the rule of NameMatcher).
        assert!(matches(&s, "-d", false));
        assert!(matches(&s, "x-D.txt", false));
        // A switch written before the terminator takes effect properly.
        assert!(matches(&spec("-F -- -D"), "-d", false));
        assert!(!matches(&spec("-F -- -D"), "-d", true));
    }

    #[test]
    fn a_regex_pattern_uses_the_whole_name_untouched() {
        let s = spec(r"m/^img\d+\.jpg$/");
        assert!(matches(&s, "img012.jpg", false));
        assert!(!matches(&s, "ximg012.jpg", false));
        // The default ignores case.
        assert!(matches(&s, "IMG012.JPG", false));
    }

    #[test]
    fn a_regex_can_opt_out_of_case_insensitivity() {
        // This distinction cannot be made if a lowercased name were passed in (the note on
        // `MarkPatternMatcher`).
        let s = spec(r"m/(?-i)^IMG/");
        assert!(matches(&s, "IMG_0001.jpg", false));
        assert!(!matches(&s, "img_0001.jpg", false));
    }

    #[test]
    fn a_regex_matches_anywhere_unless_anchored() {
        // Unlike a mask (whole-name match), a regular expression defaults to a substring match.
        assert!(matches(&spec("m/report/"), "monthly_report.txt", false));
        assert!(!matches(&spec("m/^report/"), "monthly_report.txt", false));
    }

    #[test]
    fn regex_combines_with_the_switches() {
        let s = spec(r"-D -U m/^\d{4}$/");
        assert_eq!(s.action(), MarkAction::Unmark);
        assert!(matches(&s, "2026", true));
        assert!(!matches(&s, "2026", false));
    }

    #[test]
    fn a_slash_inside_the_regex_body_needs_no_escaping() {
        // The closing looks at only the one `/` at the end (a `/` cannot be in a Windows file name,
        // so a `/` inside the content appears only inside a character class and the like).
        let s = spec("m/^[a-z/]+$/");
        assert!(matches(&s, "ab/cd", false));
    }

    #[test]
    fn blank_input_is_not_an_error_the_user_can_see() {
        // Empty input goes to the "apply nothing and close" path (#860).
        assert_eq!(err(""), MarkPatternError::Blank);
        assert_eq!(err("   "), MarkPatternError::Blank);
    }

    #[test]
    fn switches_without_a_pattern_are_reported() {
        // For input where the user typed something but nothing moves at all, closing silently would
        // hide a typo.
        assert_eq!(err("-D"), MarkPatternError::MissingPattern);
        assert_eq!(err("-d -u"), MarkPatternError::MissingPattern);
        assert_eq!(err("--"), MarkPatternError::MissingPattern);
        assert_eq!(err("m//"), MarkPatternError::MissingPattern);
    }

    #[test]
    fn an_unterminated_regex_is_reported() {
        assert_eq!(err("m/^img"), MarkPatternError::UnterminatedRegex);
        // A lone `m/` is also treated as having no closing (`strip_suffix` looks at the empty
        // string after taking off the prefix).
        assert_eq!(err("m/"), MarkPatternError::UnterminatedRegex);
    }

    #[test]
    fn an_invalid_regex_is_reported_with_the_reason() {
        let MarkPatternError::InvalidRegex(message) = err("m/[a-/") else {
            panic!("should be reported as a regular expression error");
        };
        // Checking only that it is non-empty would let even the first line `regex parse error:`
        // pass -- what should go in the toast is the one line of the reason, and the leading `regex
        // parse error:` does not convey the reason.
        assert_eq!(message, "error: unclosed character class");
        assert!(
            !message.contains('\n'),
            "the toast text contains no line break (the line would be split apart from wrapping)"
        );
    }

    #[test]
    fn a_name_pattern_never_reaches_the_regex_reader() {
        // An ordinary pattern that merely starts with `m` is not misread as a regular expression.
        let s = spec("main*");
        assert!(matches(&s, "main.rs", false));
        assert!(!matches(&s, "submain.rs", false));
    }

    #[test]
    fn size_and_date_tokens_limit_the_target() {
        let s = spec("size:>1KB");
        assert!(!s.matcher().matches(&sized(file("a.txt", false), 100), None));
        assert!(
            s.matcher()
                .matches(&sized(file("a.txt", false), 5000), None)
        );

        // Do not look at the boundary of the time-zone resolution itself; decide with a past/future
        // far enough away (`before:` / `after:` are resolved to 00:00 of that day in local time).
        let far_past = SystemTime::UNIX_EPOCH;
        let far_future = SystemTime::now() + Duration::from_secs(365 * 86_400 * 50);

        let s = spec("before:2026-01-01");
        assert!(
            s.matcher()
                .matches(&modified(file("old.txt", false), far_past), None)
        );
        assert!(
            !s.matcher()
                .matches(&modified(file("new.txt", false), far_future), None)
        );

        let s = spec("after:2026-01-01");
        assert!(
            s.matcher()
                .matches(&modified(file("new.txt", false), far_future), None)
        );
        assert!(
            !s.matcher()
                .matches(&modified(file("old.txt", false), far_past), None)
        );
    }

    fn with_width(width: u32) -> MetadataKey {
        MetadataKey::Scanned(Some(MetadataSortValues::from(std::sync::Arc::new(
            crate::domain::item_metadata::ItemMetadata {
                width: Some(width),
                ..Default::default()
            },
        ))))
    }

    /// Failing condition: refuses a metadata condition with `UnsupportedToken` (keeps using
    /// `parse`) / lets through even the other dropped tokens (`content:`).
    #[test]
    fn metadata_condition_is_kept() {
        let s = spec("width:>1");
        assert!(s.reads_metadata());
        assert!(!spec("*.jpg").reads_metadata());
        assert!(spec("*.jpg title:abc").reads_metadata());
        assert_eq!(
            err("content:x width:>1"),
            MarkPatternError::UnsupportedToken(vec!["content"])
        );
    }

    /// Failing condition: a row that is unscanned, valueless or `None` matches / it does not decide
    /// by value.
    #[test]
    fn metadata_unscanned_row_does_not_match() {
        let s = spec("width:>1000");
        let m = s.matcher();
        let item = file("a.jpg", false);
        assert!(!m.matches(&item, None));
        assert!(!m.matches(&item, Some(&MetadataKey::Unscanned)));
        assert!(!m.matches(&item, Some(&MetadataKey::Scanned(None))));
        assert!(!m.matches(&item, Some(&with_width(10))));
        assert!(m.matches(&item, Some(&with_width(2000))));
        // If there is no condition, the value is not looked at.
        assert!(spec("*.jpg").matcher().matches(&item, None));
    }

    #[test]
    fn a_condition_without_a_name_is_accepted() {
        // It is valid with a condition alone even without a name part.
        let s = spec("size:>0");
        assert!(s.matcher().matches(&sized(file("a.txt", false), 10), None));
        assert!(!s.matcher().matches(&sized(file("a.txt", false), 0), None));
    }

    #[test]
    fn unreadable_value_is_refused() {
        // Falling silently back to no condition would mark every row, so it is refused.
        assert_eq!(
            err("size:big"),
            MarkPatternError::UnreadableToken(vec!["size:big".to_string()])
        );
    }

    #[test]
    fn io_tokens_are_refused() {
        assert_eq!(
            err("content:x"),
            MarkPatternError::UnsupportedToken(vec!["content"])
        );
    }

    #[test]
    fn switches_combine_with_conditions() {
        let s = spec("-U -F after:2026-01-01");
        assert_eq!(s.action(), MarkAction::Unmark);
        let far_past = SystemTime::UNIX_EPOCH;
        let far_future = SystemTime::now() + Duration::from_secs(365 * 86_400 * 50);
        // A folder is a mismatch by kind (even if it satisfies the condition).
        assert!(
            !s.matcher()
                .matches(&modified(file("src", true), far_future), None)
        );
        // For a file, the condition takes effect.
        assert!(
            s.matcher()
                .matches(&modified(file("a.txt", false), far_future), None)
        );
        assert!(
            !s.matcher()
                .matches(&modified(file("a.txt", false), far_past), None)
        );
    }

    #[test]
    fn a_name_with_spaces_still_matches() {
        // Confirms that the whitespace of the name part is not lost in token splitting.
        let s = spec("foo bar");
        assert!(matches(&s, "a foo bar.txt", false));
        assert!(!matches(&s, "foobar.txt", false));
    }

    #[test]
    fn consecutive_spaces_are_kept_without_condition_tokens() {
        // For input with no condition token at all, it matches the original pattern string as it
        // is, without going through the whitespace folding (join(" ")) of
        // `SearchQuery::parse_omnibar_text` (self-review #1459: if folded, the behavior would
        // differ from G before #1459).
        let s = spec("Copy  of*");
        assert!(matches(&s, "Copy  of report.txt", false));
        assert!(
            !matches(&s, "Copy of report.txt", false),
            "does not match a single space"
        );

        let s = spec("m/a  b/");
        assert!(matches(&s, "a  b.txt", false));
        assert!(
            !matches(&s, "a b.txt", false),
            "does not match a single space"
        );
    }
}
