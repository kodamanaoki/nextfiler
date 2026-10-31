//! Automatic assignment rules for tags (#1455).
//!
//! Adds the same tag as one attached by hand, **on the spot**, to items that match a name pattern
//! or conditions (`type:` / `after:` ...). This corresponds to Directory Opus's Label Assignments
//! (investigation #1338).
//!
//! # Not written into the assignment table
//!
//! The tags a rule hands out are **derived values worked out at every evaluation**, and are never
//! written into `[assignments]` of `tags.toml`. There are three reasons for not taking
//! materialization (the form that writes into the assignment table at the moment of a match):
//!
//! - **The only firing point is enumeration.** Merely looking at a NAS or cloud folder once would
//!   write thousands of rows of assignments, and `tags.toml` would grow without bound.
//! - **It goes stale the moment a rule is fixed.** Written assignments do not follow a change of
//!   condition, so a separate settlement pass is needed to go around deleting "what was attached
//!   under the previous condition". A derived value always matches the current condition. The fact
//!   that it disappears cleanly the moment it is stopped with `enabled = false` is the same
//!   property.
//! - **Move following (#1319) and cleanup get dragged in.** [`TagFollowPlan`] also duplicates
//!   assignments to the copy destination, and "cleanup of assignments that are not found" scans the
//!   assignment table. If rule-derived ones were mixed in, a tag would get burned onto a copy
//!   destination that no longer meets the condition, and the count of the cleanup would be mixed
//!   with rule-derived ones.
//!
//! [`TagFollowPlan`]: crate::application::tag_follow::TagFollowPlan
//!
//! **In exchange, items derived from rules do not appear in the cross-cutting aggregate view
//! (`tag://{id}`, #1318).** The supplier of the aggregation is the assignment table
//! ([`TagManager::items_with`]), and a rule has no starting point of "where to scan to find
//! matching items" (the only way would be to sweep every drive and every cloud). The search's
//! `tag:` (#1319) is evaluated for each item it walks, so that one does work.
//!
//! [`TagManager::items_with`]: crate::application::tag_manager::TagManager::items_with
//!
//! # The condition holds a [`SearchQuery`] as it is
//!
//! It reuses the search token grammar (#650 / #800 / #941 / #1319 / #1356). It does not build its
//! own grammar, so `type:image` and `after:2026-01-01`, which users have learned in search, can be
//! written as they are. The split and matching of the name part and the metadata part are held by
//! [`ItemCondition`] (shared with the immediate filter #642), and this additionally holds only the
//! cleanup that assumes saving (dropping I/O tokens and reporting them, limiting the location, and
//! folding duplicate tags ).
//!
//! However, **tokens whose evaluation needs I/O or a scan are dropped at load time**
//! ([`parse_condition`]). The decoration of rows runs per visible row and per repaint, so it cannot
//! read contents or count what is underneath there:
//!
//! | What is dropped | Reason |
//! | --- | --- |
//! | `content:` | The contents of the file would be read every time a row is drawn |
//! | `empty:` | A recursive scan of what is underneath is needed (more than drawing one row can afford) |
//! | `tag:` | If a rule refers to a tag, the evaluation of a rule calls the evaluation of a rule, and it becomes circular |
//! | `in:` `exclude:` | The scan's starting point and exclusion mean something only to search |
//!
//! **Metadata conditions (`width:` `taken:` `artist:` ..., #2578) are not dropped.** Reading a
//! value needs I/O per item, but the drawing side does not read: the caller passes the **scanned
//! values** that the list model loaded by a full scan (`MetadataScanJob`) (`metadata` of
//! [`tags_for`](TagRuleSet::tags_for)), and unscanned is treated as a non-match. The scan targets
//! only files that enter the location the rule has (`under`)
//! ([`metadata_rules_apply_to`](TagRuleSet::metadata_rules_apply_to)). The search's `tag:` reads
//! the item it walked on the spot and hands it to the same port, so that it does not disagree with
//! the badge.
//!
//! # Name patterns
//!
//! A name condition rides on [`SearchQuery::term`], but how to read it is not reimplemented here.
//! [`ItemCondition`] holds the separation into `NameMatcher`, so the interpretation of the same
//! `[2024]報告` between a rule and the immediate filter cannot drift apart.

use crate::application::item_condition::ItemCondition;
use crate::application::navigator::is_key_at_or_under;
use crate::domain::file_system::FileItem;
use crate::domain::item_metadata::MetadataSortValues;
use crate::domain::tag::TagId;
use crate::domain::virtual_path::{SearchQuery, VirtualPath};

/// One rule.
///
/// What it refers to is a [`TagId`], not a name (the same reason as the assignment table — it does
/// not get lost on a rename).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagRule {
    /// The tag to hand out. A rule whose ID is not in the definitions is ignored at evaluation.
    pub tag: TagId,
    /// The match condition. One that passed through [`parse_condition`] (it contains no I/O
    /// tokens).
    pub query: SearchQuery,
    /// Limiting the location. Only what is **under** this canonical URL (including itself) is
    /// targeted. If `None`, it does not narrow by location. This corresponds to DOpus's rule
    /// limited to a specific folder.
    pub under: Option<String>,
    /// Whether it is enabled. If false it is not evaluated (it can be stopped temporarily without
    /// deleting the condition).
    pub enabled: bool,
}

impl TagRule {
    /// Builds from the condition string and the location. Both go through interpretation and
    /// normalization.
    pub fn new(tag: TagId, condition: &str, under: &str, enabled: bool) -> Self {
        Self {
            tag,
            query: parse_condition(condition).query,
            under: normalize_under(under),
            enabled,
        }
    }

    /// The notation of the condition (it returns to the original via [`parse_condition`]). Used by
    /// the dialog's edit field and `tags.toml`.
    pub fn condition_text(&self) -> String {
        self.query.to_omnibar_text()
    }

    /// Whether there is neither a condition nor a location. If true it would **match every item**,
    /// so it is not evaluated.
    ///
    /// The same judgment as search's "if there is no condition at all, abort the scan"
    /// ([`SearchQuery::is_empty`]). A location-only rule (`under` only) is a meaningful
    /// specification, "everything under this folder gets this tag", so that is kept.
    pub fn is_unbounded(&self) -> bool {
        self.query.is_empty() && self.under.is_none()
    }
}

/// Aligns the specification of a location to a canonical URL. A blank is `None`.
///
/// The reason for going through [`VirtualPath::to_canonical_url`] is that the thing compared
/// against is the item's **location** (`item_canonical_url`). This is **the only location the user
/// types by hand**, so a plain conversion is not enough and two steps of cleanup are needed.
/// Lacking either one yields a **rule that matches not a single item** even though it looks correct
/// in the list and in `tags.toml`, and the cause cannot be read from the screen at all.
///
/// 1. Go through [`normalize`](VirtualPath::normalize). A trailing separator (`C:\work\` →
///    `file:///C:/work/`) and a slash separator (`C:/work` → `file:///C%3A%2Fwork`) become
///    different strings with a plain conversion. Both happen normally when pasted from Explorer.
/// 2. **Drop one trailing `/`.** The canonical URL of a drive root (`C:\`) is `file:///C:/`, and
///    the under-check ([`is_key_at_or_under`]) is "prefix match and immediately followed by `/`",
///    so if a trailing `/` is left, a child (`file:///C:/a.txt`) **always falls out** — a rule
///    targeting the whole drive never fires. If dropped, it becomes `file:///C:`, which rides on
///    the check that adds a separator as it is.
///
/// **Case is not folded.** `is_key_at_or_under` compares bytes, and an item's location also holds
/// the spelling of the route the list followed as it is (nowhere in the app is there processing
/// that aligns drive letters). If only this place were aligned, it would **newly** stop matching
/// for a list followed in lowercase.
fn normalize_under(under: &str) -> Option<String> {
    let trimmed = under.trim();
    if trimmed.is_empty() {
        return None;
    }
    let url = VirtualPath::from_string(trimmed)
        .normalize()
        .to_canonical_url();
    Some(url.strip_suffix('/').unwrap_or(&url).to_string())
}

/// The result of [`parse_condition`] (the same type as that of [`ItemCondition::parse`]. Read
/// `query` / `dropped`).
pub use crate::application::item_condition::ParsedCondition;

/// Interprets the condition string and **drops tokens whose evaluation needs I/O or a scan**.
///
/// The key is returned rather than dropped silently so as to tell the user who edited "a condition
/// that was written but has no effect". What is saved is the form after dropping, so only
/// conditions that can be evaluated remain in `tags.toml`. Metadata conditions (#2578) can be
/// evaluated with scanned values, so they are not dropped.
///
/// The substance of the splitting and dropping is held by [`ItemCondition::parse_for_listing`].
/// This is a thin delegation that keeps the name as the entry point of rules.
pub fn parse_condition(text: &str) -> ParsedCondition {
    ItemCondition::parse_for_listing(text)
}

/// One preprocessed rule.
struct CompiledRule {
    tag: TagId,
    /// The split and matching of the name condition and the metadata condition. How to read is
    /// shared with the immediate filter ([`ItemCondition`]).
    condition: ItemCondition,
    under: Option<String>,
}

/// Preprocesses the rules only once and holds them. A form so that the compilation of regular
/// expressions is not repeated per item.
///
/// The decoration of rows runs per visible row and per repaint, so if this were built each time,
/// regular expressions would be compiled on every keystroke. It is rebuilt only when
/// [`TagManager`](crate::application::tag_manager::TagManager) replaces the rules.
#[derive(Default)]
pub struct TagRuleSet {
    rules: Vec<CompiledRule>,
}

impl TagRuleSet {
    /// Preprocesses and holds only the enabled, meaningful rules.
    ///
    /// Disabled rules and [rules without a condition](TagRule::is_unbounded) are dropped here, so
    /// [`is_empty`](Self::is_empty) means "there is not a single thing to evaluate".
    pub fn compile(rules: &[TagRule]) -> Self {
        Self {
            rules: rules
                .iter()
                .filter(|r| r.enabled && !r.is_unbounded())
                .map(|r| CompiledRule {
                    tag: r.tag.clone(),
                    condition: ItemCondition::from_query(&r.query),
                    under: r.under.clone(),
                })
                .collect(),
        }
    }

    /// Whether there is not a single rule to evaluate. If true, the caller can leave before
    /// building the identity key.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Returns the tag IDs that the rules hand out to this item, in **the definition order of the
    /// rules** (duplicates are folded).
    ///
    /// `scope` is the **ancestor witness** that decides the location limit (built by
    /// `scope_witness`). The item's `path` is an FS boundary path, so it cannot be used for the
    /// cloud, and **the identity key of the assignment table does not work either** — that of
    /// Google Drive / Box is the item's own opaque ID (`gdrive://abc123`) and has no ancestors, so
    /// the ancestor check fails for every item. At a place with no material to decide, it is
    /// `None`, and then **a rule with a location does not match** (what cannot be confirmed is
    /// excluded, the same way of leaning as for modification time). A rule without a location works
    /// as usual even with `None`.
    ///
    /// **Apply the cheap checks in order** (location → name and other conditions). A row that drops
    /// by location does not need to build [`ItemCondition::matcher`] (the matcher borrows the query
    /// so it cannot be held here, and is built per item). The name and the other conditions are
    /// applied inside one matcher in the order name → the rest.
    ///
    /// `metadata` is the **port that provides values** for rules that have a metadata condition
    /// (#2578). It is called only after passing location, name and other conditions, and at most
    /// once per call (the result is reused). If it returns `None` (unscanned, no value), a rule
    /// with a metadata condition does not match.
    pub fn tags_for(
        &self,
        scope: Option<&str>,
        item: &FileItem,
        metadata: &dyn Fn() -> Option<MetadataSortValues>,
    ) -> Vec<TagId> {
        let mut out: Vec<TagId> = Vec::new();
        // Lowercase the name only once ([`NameMatcher::matches`] takes it assuming it is already
        // lowercased). If folded per rule, allocations run for the number of rules. If there is not
        // a single rule that has a name condition, there is no need to fold at all.
        let mut name_lower: Option<String> = None;
        // The metadata value is fetched only once, when first needed (the outer `Option` is
        // "whether it was fetched").
        let mut fetched: Option<Option<MetadataSortValues>> = None;
        for rule in &self.rules {
            if out.contains(&rule.tag) {
                continue; // The second rule handing out the same tag need not even be evaluated.
            }
            if let Some(under) = &rule.under
                && !scope.is_some_and(|s| is_key_at_or_under(s, under))
            {
                continue;
            }
            let lower = if rule.condition.name().is_some() {
                name_lower
                    .get_or_insert_with(|| item.name.to_lowercase())
                    .as_str()
            } else {
                "" // A rule without a name condition does not look at the name, so folding can be skipped.
            };
            let matcher = rule.condition.matcher();
            if !matcher.matches_ignoring_metadata(item, lower) {
                continue;
            }
            if rule.condition.reads_metadata() {
                let values = fetched.get_or_insert_with(metadata);
                if !matcher.matches_with_metadata(item, lower, values.as_ref()) {
                    continue;
                }
            }
            out.push(rule.tag.clone());
        }
        out
    }

    /// Whether there is even one rule that reads a metadata condition (#2578). If true, the list
    /// needs a full scan.
    pub fn reads_metadata(&self) -> bool {
        self.rules.iter().any(|r| r.condition.reads_metadata())
    }

    /// Whether, among the rules that read a metadata condition, there is one that can apply to
    /// `item` (`scope` is the same ancestor witness as for [`tags_for`](Self::tags_for)). Counts
    /// only rules that pass the location (the same [`is_key_at_or_under`] as `tags_for`. If there
    /// is no witness, one with a location does not apply) and the cheap non-metadata conditions
    /// (name, kind, date, etc.: [`ItemConditionMatcher::matches_ignoring_metadata`]).
    ///
    /// A question for narrowing the scan to "only files whose tags could change if the value were
    /// read". It narrows by the same condition as the one `tags_for` uses to fetch values, so a
    /// rule `*.jpg width:>1000` never reads a `.txt`.
    ///
    /// [`ItemConditionMatcher::matches_ignoring_metadata`]:
    /// crate::application::item_condition::ItemConditionMatcher::matches_ignoring_metadata
    pub fn metadata_rules_apply_to(&self, scope: Option<&str>, item: &FileItem) -> bool {
        let mut name_lower: Option<String> = None;
        self.rules.iter().any(|r| {
            if !r.condition.reads_metadata() {
                return false;
            }
            if let Some(under) = &r.under
                && !scope.is_some_and(|s| is_key_at_or_under(s, under))
            {
                return false;
            }
            let lower = if r.condition.name().is_some() {
                name_lower
                    .get_or_insert_with(|| item.name.to_lowercase())
                    .as_str()
            } else {
                ""
            };
            r.condition.matcher().matches_ignoring_metadata(item, lower)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::{FileItem, FileType};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    fn tag(id: &str) -> TagId {
        TagId::new(id)
    }

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn key(name: &str) -> String {
        VirtualPath::from_string(&format!(r"C:\work\{name}")).to_canonical_url()
    }

    fn rule(condition: &str, under: &str) -> TagRule {
        TagRule::new(tag("t1"), condition, under, true)
    }

    fn applied(rules: &[TagRule], name: &str) -> Vec<TagId> {
        TagRuleSet::compile(rules).tags_for(Some(&key(name)), &item(name), &|| None)
    }

    // ---- Name patterns ----

    /// A wildcard is a **whole match**. If it stayed a partial match, `*.bak` would also hit
    /// `a.bak.txt`.
    #[test]
    fn a_wildcard_pattern_matches_the_whole_name() {
        let rules = [rule("*.bak", "")];
        assert_eq!(applied(&rules, "report.bak"), vec![tag("t1")]);
        assert!(applied(&rules, "report.bak.txt").is_empty());
    }

    /// A word without a wildcard is a **partial match** the same as in search. This pins the very
    /// split that keeps the meaning of `term` unchanged.
    #[test]
    fn a_plain_term_still_matches_a_substring() {
        let rules = [rule("report", "")];
        assert_eq!(applied(&rules, "monthly report v2.txt"), vec![tag("t1")]);
    }

    #[test]
    fn name_matching_ignores_case_in_both_modes() {
        assert_eq!(applied(&[rule("*.BAK", "")], "report.bak"), vec![tag("t1")]);
        assert_eq!(
            applied(&[rule("REPORT", "")], "report.txt"),
            vec![tag("t1")]
        );
    }

    /// A character set works only **inside** a mask. If there is no `*` / `?`, square brackets
    /// alone do not tip it into a mask.
    #[test]
    fn a_character_class_works_inside_a_mask() {
        let rules = [rule("img[0-9]?.png", "")];
        assert_eq!(applied(&rules, "img3a.png"), vec![tag("t1")]);
        assert!(applied(&rules, "imgxa.png").is_empty());
    }

    /// **Square brackets alone do not make a mask** (the same judgment as `NameMatcher` #859). If
    /// this is not aligned, the same `[2024]報告` can be found by partial match in the immediate
    /// filter but is read as a character set in a rule, and never hits `[2024]報告書.xlsx`.
    #[test]
    fn brackets_alone_do_not_switch_to_mask_mode() {
        let rules = [rule("[2024]報告", "")];
        assert_eq!(applied(&rules, "[2024]報告書.xlsx"), vec![tag("t1")]);
        assert!(
            applied(&rules, "2報告").is_empty(),
            "it is not read as a character set"
        );
    }

    /// An OR separated by `;` also works the same as the immediate filter (a result of leaving the
    /// reading to `NameMatcher`).
    #[test]
    fn semicolon_separated_masks_are_ored() {
        let rules = [rule("*.jpg;*.png", "")];
        assert_eq!(applied(&rules, "a.jpg"), vec![tag("t1")]);
        assert_eq!(applied(&rules, "a.png"), vec![tag("t1")]);
        assert!(applied(&rules, "a.gif").is_empty());
    }

    // ---- Condition tokens ----

    /// `type:` uses the interpretation of [`SearchQuery`] as it is. If this passes, tokens that
    /// #1356 adds work through the same route.
    #[test]
    fn the_type_token_is_evaluated_through_the_search_query() {
        let rules = [rule("type:png", "")];
        assert_eq!(applied(&rules, "a.png"), vec![tag("t1")]);
        assert!(applied(&rules, "a.txt").is_empty());
    }

    #[test]
    fn the_after_token_excludes_items_without_a_timestamp() {
        let rules = [rule("after:2020-01-01", "")];
        let mut fresh = item("a.txt");
        fresh.last_modified = Some(SystemTime::now());
        let set = TagRuleSet::compile(&rules);
        assert_eq!(
            set.tags_for(Some(&key("a.txt")), &fresh, &|| None),
            vec![tag("t1")]
        );
        // An item whose modification time cannot be obtained "cannot be confirmed to meet the
        // condition", so it is dropped (the same way of leaning as search).
        assert!(
            set.tags_for(Some(&key("a.txt")), &item("a.txt"), &|| None)
                .is_empty()
        );
    }

    /// The name and the condition are AND. It must not be attached to an item that passed only one
    /// of them.
    #[test]
    fn the_name_and_the_other_conditions_are_anded() {
        let rules = [rule("report type:txt", "")];
        assert_eq!(applied(&rules, "report.txt"), vec![tag("t1")]);
        assert!(applied(&rules, "report.png").is_empty());
        assert!(applied(&rules, "notes.txt").is_empty());
    }

    /// `size:` / `attr:` added in #1356 are also followed by the rule side without doing anything
    /// (via [`ItemCondition`]).
    #[test]
    fn rules_honour_size_and_attr() {
        let rules = [rule("size:>1KB attr:hidden", "")];
        let set = TagRuleSet::compile(&rules);

        let mut big_hidden = item("a.txt");
        big_hidden.size = 5000;
        big_hidden.attributes = 0x2; // FILE_ATTRIBUTE_HIDDEN
        assert_eq!(
            set.tags_for(Some(&key("a.txt")), &big_hidden, &|| None),
            vec![tag("t1")]
        );

        let mut small_hidden = item("a.txt");
        small_hidden.size = 100;
        small_hidden.attributes = 0x2;
        assert!(
            set.tags_for(Some(&key("a.txt")), &small_hidden, &|| None)
                .is_empty()
        );
    }

    // ---- Dropped tokens ----

    /// Tokens whose evaluation needs I/O or a scan are dropped before saving. If kept, drawing a
    /// row would read files, and `tag:` would become a circle of evaluation.
    #[test]
    fn conditions_that_need_io_or_recursion_are_dropped() {
        let parsed = parse_condition("report content:secret empty:folders tag:作業中");
        assert!(parsed.query.content.is_empty());
        assert!(!parsed.query.empty_folders);
        assert!(parsed.query.tags.is_empty());
        assert_eq!(parsed.dropped, vec!["content", "empty", "tag"]);
        // Only 3 are dropped. The rest work as they are.
        assert_eq!(parsed.query.term, "report");
    }

    #[test]
    fn a_clean_condition_drops_nothing() {
        let parsed = parse_condition("*.bak type:txt after:2026-01-01");
        assert!(parsed.dropped.is_empty());
    }

    /// The form that is saved ([`TagRule::condition_text`]) returns to the original through
    /// interpretation. If it did not, just opening and saving would change the condition.
    #[test]
    fn the_stored_condition_round_trips() {
        let original = "*.bak type:txt after:2026-01-01";
        let rule = TagRule::new(tag("t1"), original, "", true);
        let again = TagRule::new(tag("t1"), &rule.condition_text(), "", true);
        assert_eq!(rule.query, again.query);
    }

    // ---- Metadata conditions (#2578) ----

    fn width(w: u32) -> MetadataSortValues {
        MetadataSortValues::from(std::sync::Arc::new(
            crate::domain::item_metadata::ItemMetadata {
                width: Some(w),
                ..Default::default()
            },
        ))
    }

    /// A rule with a metadata condition judges by the value passed. If the value is ignored (always
    /// hand out, or never hand out), it fails.
    #[test]
    fn metadata_rule_matches_with_value() {
        let set = TagRuleSet::compile(&[rule("*.jpg width:>1000", "")]);
        let it = item("a.jpg");
        let k = key("a.jpg");
        assert_eq!(
            set.tags_for(Some(&k), &it, &|| Some(width(2000))),
            vec![tag("t1")]
        );
        assert!(set.tags_for(Some(&k), &it, &|| Some(width(10))).is_empty());
    }

    /// Unscanned or no value (the port is `None`) is a non-match. If handed out, all badges would
    /// be attached before the scan.
    #[test]
    fn metadata_rule_without_value_does_not_match() {
        let set = TagRuleSet::compile(&[rule("*.jpg width:>1000", "")]);
        assert!(
            set.tags_for(Some(&key("a.jpg")), &item("a.jpg"), &|| None)
                .is_empty()
        );
    }

    /// The port is called only for rows that pass the cheap conditions, at most once per call.
    /// Calling it for a row that drops by name, or calling it for as many times as there are
    /// matching rules, fails (the file would be read every time a row is drawn).
    #[test]
    fn metadata_provider_called_once_and_only_after_cheap_checks() {
        let calls = std::cell::Cell::new(0);
        let provider = || {
            calls.set(calls.get() + 1);
            Some(width(2000))
        };
        let rules = [
            TagRule::new(tag("t1"), "*.jpg width:>1000", "", true),
            TagRule::new(tag("t2"), "*.jpg width:>1500", "", true),
        ];
        let set = TagRuleSet::compile(&rules);

        // It is not called for a row that drops by name.
        assert!(
            set.tags_for(Some(&key("a.png")), &item("a.png"), &provider)
                .is_empty()
        );
        assert_eq!(calls.get(), 0);

        // Even if both match, only once.
        assert_eq!(
            set.tags_for(Some(&key("a.jpg")), &item("a.jpg"), &provider),
            vec![tag("t1"), tag("t2")]
        );
        assert_eq!(calls.get(), 1);

        // It is not called if only rules that drop by location are present.
        calls.set(0);
        let scoped =
            TagRuleSet::compile(&[TagRule::new(tag("t1"), "width:>1", r"D:\elsewhere", true)]);
        assert!(
            scoped
                .tags_for(Some(&key("a.jpg")), &item("a.jpg"), &provider)
                .is_empty()
        );
        assert_eq!(calls.get(), 0);
    }

    /// A metadata condition is not dropped and round-trips through the saved form
    /// (`condition_text`). If dropped, `width:` would vanish silently and the rule would apply to
    /// every jpg.
    #[test]
    fn parse_condition_keeps_metadata() {
        let parsed = parse_condition("*.jpg width:>1000");
        assert!(parsed.dropped.is_empty());
        assert!(!parsed.query.metadata.is_empty());

        let rule = TagRule::new(tag("t1"), "*.jpg width:>1000", "", true);
        assert!(rule.condition_text().contains("width:"));
        let again = TagRule::new(tag("t1"), &rule.condition_text(), "", true);
        assert_eq!(rule.query, again.query);
    }

    /// The demand for a scan arises only "when there is a rule that reads metadata and it applies
    /// to that location".
    #[test]
    fn metadata_rules_apply_only_within_their_scope() {
        let jpg = item("a.jpg");
        let none = TagRuleSet::compile(&[rule("*.jpg", "")]);
        assert!(!none.reads_metadata());
        assert!(!none.metadata_rules_apply_to(Some(&key("a.jpg")), &jpg));

        let scoped = TagRuleSet::compile(&[rule("width:>1", r"C:\work")]);
        assert!(scoped.reads_metadata());
        assert!(scoped.metadata_rules_apply_to(Some(&key("a.jpg")), &jpg));
        let other = VirtualPath::from_string(r"D:\elsewhere\a.jpg").to_canonical_url();
        assert!(!scoped.metadata_rules_apply_to(Some(&other), &jpg));
        assert!(!scoped.metadata_rules_apply_to(None, &jpg));

        let global = TagRuleSet::compile(&[rule("width:>1", "")]);
        assert!(global.metadata_rules_apply_to(None, &jpg));
    }

    /// The demand for a scan arises only for files that pass the rule's non-metadata conditions
    /// (name, etc.). The condition that drops: judged by location alone (a rule `*.jpg width:>1000`
    /// would even read a `.txt`).
    #[test]
    fn metadata_rules_apply_only_to_items_passing_cheap_conditions() {
        let set = TagRuleSet::compile(&[rule("*.jpg width:>1000", "")]);
        assert!(set.metadata_rules_apply_to(Some(&key("a.jpg")), &item("a.jpg")));
        assert!(!set.metadata_rules_apply_to(Some(&key("a.txt")), &item("a.txt")));
    }

    // ---- Limiting the location ----

    /// A location written as a raw path is also aligned to the same canonical URL as the assignment
    /// table. If not aligned, it never matches.
    #[test]
    fn the_scope_is_normalized_to_a_canonical_url() {
        let rule = TagRule::new(tag("t1"), "*.txt", r"C:\work", true);
        assert_eq!(
            rule.under,
            Some(VirtualPath::from_string(r"C:\work").to_canonical_url())
        );
    }

    /// **A drive root can be targeted.** The plain canonical URL is `file:///C:/` and a trailing
    /// `/` remains, so a child always fell out of the under-check "prefix match and immediately
    /// followed by `/`" — a rule for the whole drive was in a state where it never fires.
    #[test]
    fn a_drive_root_scope_matches_everything_on_that_drive() {
        let set = TagRuleSet::compile(&[rule("*.txt", r"C:\")]);
        for path in [r"C:\a.txt", r"C:\work\a.txt", r"C:\work\docs\a.txt"] {
            let key = VirtualPath::from_string(path).to_canonical_url();
            assert_eq!(
                set.tags_for(Some(&key), &item("a.txt"), &|| None),
                vec![tag("t1")],
                "{path} falls out of the target"
            );
        }
        // A different drive is out of scope (the check that adds a separator works as it is).
        let other = VirtualPath::from_string(r"D:\a.txt").to_canonical_url();
        assert!(
            set.tags_for(Some(&other), &item("a.txt"), &|| None)
                .is_empty()
        );
    }

    /// A location written with a trailing separator is treated as the same location (a form that
    /// happens normally with pasting).
    #[test]
    fn a_trailing_separator_in_the_scope_is_ignored() {
        let with = TagRule::new(tag("t1"), "*.txt", r"C:\work\", true);
        let without = TagRule::new(tag("t1"), "*.txt", r"C:\work", true);
        assert_eq!(with.under, without.under);
    }

    /// A location written with slash separators is treated as the same location too. With the plain
    /// conversion the whole segment is percent-encoded (`file:///C%3A%2Fwork`) and becomes
    /// something else.
    #[test]
    fn a_forward_slash_scope_resolves_to_the_same_place() {
        let slash = TagRule::new(tag("t1"), "*.txt", "C:/work", true);
        let backslash = TagRule::new(tag("t1"), "*.txt", r"C:\work", true);
        assert_eq!(slash.under, backslash.under);
    }

    /// The under-check is done by adding a separator. If not added, `C:\work2` would look like it
    /// is under `C:\work`, and the rule would act on the neighboring folder too (the same trap as
    /// the following in #1319).
    #[test]
    fn the_scope_does_not_leak_into_a_sibling_with_a_shared_prefix() {
        let set = TagRuleSet::compile(&[rule("*.txt", r"C:\work")]);
        let inside = VirtualPath::from_string(r"C:\work\a.txt").to_canonical_url();
        let sibling = VirtualPath::from_string(r"C:\work2\a.txt").to_canonical_url();
        assert_eq!(
            set.tags_for(Some(&inside), &item("a.txt"), &|| None),
            vec![tag("t1")]
        );
        assert!(
            set.tags_for(Some(&sibling), &item("a.txt"), &|| None)
                .is_empty()
        );
    }

    /// **The location limit works for clouds with flat IDs too.** If the identity key of the
    /// assignment table (for Google Drive, `gdrive://abc123` = an opaque ID with no ancestors) is
    /// used as the material for the decision, it matches neither an item directly under nor a
    /// descendant. Passing the location (the form of `item_canonical_url`) is the requirement
    /// itself.
    #[test]
    fn a_scope_works_on_a_flat_id_cloud() {
        let folder = VirtualPath::from_string("gdrive://root:Google%20Drive/fld123:報告");
        let set = TagRuleSet::compile(&[rule("*.txt", &folder.to_canonical_url())]);

        // The location is a form that strings together the ancestors and the display name, so it
        // rides on the prefix + separator check.
        let inside = format!("{}/abc123:a.txt", folder.to_canonical_url());
        assert_eq!(
            set.tags_for(Some(&inside), &item("a.txt"), &|| None),
            vec![tag("t1")]
        );

        // The **identity key** of the same item is the opaque ID alone. Passing it does not match —
        // this is the branch where, if mixed up, the location-limited rule fails for every item.
        assert!(
            set.tags_for(Some("gdrive://abc123"), &item("a.txt"), &|| None)
                .is_empty()
        );

        // Under a different folder is out of scope (the check that adds a separator works as it
        // is).
        let outside = "gdrive://root:Google%20Drive/other:別/def456:a.txt";
        assert!(
            set.tags_for(Some(outside), &item("a.txt"), &|| None)
                .is_empty()
        );
    }

    /// At a place with no witness (a flat-ID row of the cross-cutting aggregation, etc.), **only
    /// rules with a location** stop matching. It is a way of leaning that excludes what cannot be
    /// confirmed, and rules without a location work as usual — if this were made "match all", a tag
    /// that was supposed to be limited would spread to unrelated places.
    #[test]
    fn without_a_witness_only_the_scoped_rules_stop_matching() {
        let scoped = TagRule::new(tag("t1"), "*.txt", r"C:\work", true);
        let unscoped = TagRule::new(tag("t2"), "*.txt", "", true);
        let set = TagRuleSet::compile(&[scoped, unscoped]);
        assert_eq!(
            set.tags_for(None, &item("a.txt"), &|| None),
            vec![tag("t2")]
        );
    }

    /// A location-only rule is meaningful ("everything under this gets this tag"), so it is not
    /// dropped.
    #[test]
    fn a_scope_only_rule_is_kept() {
        let rule = TagRule::new(tag("t1"), "", r"C:\work", true);
        assert!(!rule.is_unbounded());
        let set = TagRuleSet::compile(&[rule]);
        let inside = VirtualPath::from_string(r"C:\work\a.txt").to_canonical_url();
        assert_eq!(
            set.tags_for(Some(&inside), &item("a.txt"), &|| None),
            vec![tag("t1")]
        );
    }

    // ---- Rules that are not evaluated ----

    /// A rule with neither a condition nor a location would **hit every item**, so it is not
    /// evaluated. This prevents the whole list from turning one color just by saving a half-written
    /// rule.
    #[test]
    fn a_rule_with_no_condition_at_all_is_not_evaluated() {
        let rule = TagRule::new(tag("t1"), "", "", true);
        assert!(rule.is_unbounded());
        assert!(TagRuleSet::compile(&[rule]).is_empty());
    }

    #[test]
    fn a_disabled_rule_is_not_evaluated() {
        let rule = TagRule::new(tag("t1"), "*.txt", "", false);
        assert!(TagRuleSet::compile(&[rule]).is_empty());
    }

    /// A specification whose interpretation makes the condition empty (an invalid value like
    /// `after:tomorrow`) also ends up hitting every item, so it is dropped.
    #[test]
    fn a_condition_that_parses_to_nothing_is_not_evaluated() {
        assert!(TagRuleSet::compile(&[rule("after:tomorrow", "")]).is_empty());
    }

    // ---- Multiple rules ----

    /// Multiple tags can be layered (the same as DOpus). The order is the definition order of the
    /// rules.
    #[test]
    fn several_rules_can_stack_their_tags_on_one_item() {
        let rules = [
            TagRule::new(tag("t1"), "*.txt", "", true),
            TagRule::new(tag("t2"), "report*", "", true),
        ];
        assert_eq!(applied(&rules, "report.txt"), vec![tag("t1"), tag("t2")]);
    }

    /// Even if there are two rules handing out the same tag, they are folded into one. If not
    /// folded, the badge would be drawn twice and the same name would appear twice in the "Tags"
    /// column.
    #[test]
    fn two_rules_granting_the_same_tag_yield_it_once() {
        let rules = [
            TagRule::new(tag("t1"), "*.txt", "", true),
            TagRule::new(tag("t1"), "report*", "", true),
        ];
        assert_eq!(applied(&rules, "report.txt"), vec![tag("t1")]);
    }

    /// Nothing is handed out to a non-matching item (it does not fall to `contains("")` for a rule
    /// whose `term` is not empty).
    #[test]
    fn an_item_matching_nothing_gets_no_tag() {
        assert!(applied(&[rule("*.bak", "")], "report.txt").is_empty());
    }

    #[test]
    fn a_time_based_rule_uses_the_items_own_timestamp() {
        let rules = [rule("after:2026-01-01", "")];
        let set = TagRuleSet::compile(&rules);
        let mut old = item("a.txt");
        old.last_modified = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000));
        assert!(set.tags_for(Some(&key("a.txt")), &old, &|| None).is_empty());
    }
}
