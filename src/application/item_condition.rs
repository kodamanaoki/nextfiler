//! Matching of name + metadata conditions (#1356). Shared by the immediate filter (#642) and the
//! tag auto-assignment rule (#1455).
//!
//! # The name is delegated to [`NameMatcher`]
//!
//! A name condition rides on the `term` of the search token grammar, but matching is delegated to
//! the same [`NameMatcher`] as the immediate filter (#642 / #859) and pattern bulk marking (#860).
//! In the form `m/…/` it is a regular expression (#1444); if it contains `*` / `?` it is a
//! whole-name match of a wildcard mask, and if it contains neither it is a substring match, and
//! `;`-separated parts are OR -- **do not reimplement how it is read here**.
//!
//! If a separate decision were written here, the same `[2024]報告` (`報告` means "report") would be
//! read as a substring match in the filter but as a character set in the rule -- a discrepancy
//! (this is exactly why `NameMatcher` limits the markers for switching modes to `*` / `?`; adding
//! square brackets as a marker would make it impossible to find a file with such a name by
//! substring match).
//!
//! Since #2217 the search `term` is also read by the same [`NameMatcher`] ([`SearchQuery::matcher`]
//! delegates to it), so there is now only one way of reading names in the whole app. The reason
//! this still keeps the name apart from `rest` is that the caller (list repaint / rule evaluation)
//! folds the already lowercased `name_lower` only once and passes it in, and the `rest` matcher
//! built from a `SearchQuery` with `term` emptied does not look at the name (so it does not repeat
//! `to_lowercase` per item).
//!
//! # Dropped tokens
//!
//! Tokens whose evaluation needs I/O or a scan are dropped by [`ItemCondition::parse`] (the caller
//! uses it on the spot -- a caller that assumes saving tells the user about the `dropped` of the
//! result):
//!
//! | What is dropped | Reason |
//! | --- | --- |
//! | `content:` | The contents must be read |
//! | `empty:` | A recursive scan of what is under it is needed |
//! | `tag:` | It consults the assignment table (rule evaluation could call rule evaluation, forming a cycle) |
//! | `in:` | The starting point of a scan only makes sense for search (#1400. Transfer expansion looks only at names) |
//! | `exclude:` | The judgment of excluding what is under it is the job of the search scan (#1400. Transfer expansion looks only at names) |
//! | `width:` `height:` `pages:` `taken:` `title:` `artist:` `album:` | Reading the value needs I/O per item (#2572). The callers that keep them with [`ItemCondition::parse_for_listing`] use the values already filled in by a full scan (`MetadataScanJob`) when it is the immediate filter of the list, pattern bulk marking, a tag auto-assignment rule or the `when` of a user command (#2578), and the job reads and evaluates them one item at a time when it is a conditional copy / move / delete or an operation on a held scope (#2577) |

use crate::domain::file_system::FileItem;
use crate::domain::item_metadata::MetadataSortValues;
use crate::domain::name_matcher::NameMatcher;
use crate::domain::virtual_path::{
    MetadataConditions, MetadataMatcher, SearchMatcher, SearchQuery,
};

/// Holds the name condition and the metadata condition separately.
pub struct ItemCondition {
    /// The name condition. If `None`, the name does not narrow.
    name: Option<NameMatcher>,
    /// What remains after removing the name condition (`type:` / `after:` / `before:` / `size:` /
    /// `attr:` ...). `None` if no condition remains, in which case no matcher is built.
    rest: Option<SearchQuery>,
    /// The metadata condition (`width:` / `title:` ..., #2572). Reading the value needs I/O, so
    /// only [`ItemConditionMatcher::matches_with_metadata`], which can be given the values,
    /// evaluates it. [`ItemCondition::parse`] always makes it `None`.
    metadata: Option<MetadataConditions>,
}

/// The result of [`ItemCondition::parse`]. Returned together with the dropped tokens.
pub struct ParsedCondition {
    /// The matching condition split into a name part and a metadata part.
    pub condition: ItemCondition,
    /// The `SearchQuery` after dropping. Held so that the saving side (the tag auto-assignment
    /// rule) can turn it back into a condition string.
    pub query: SearchQuery,
    /// The keys of the dropped tokens (`content` / `empty` / `tag` / `in` / `exclude`, and the keys
    /// of the metadata conditions). Empty when nothing was dropped.
    pub dropped: Vec<&'static str>,
}

impl ItemCondition {
    /// Interprets the text with the search token grammar
    /// (`*.jpg size:>1MB type:file after:… before:… attr:hidden`), drops the tokens whose
    /// evaluation needs I/O or a scan (`content:` / `empty:` / `tag:`) and reports them. Metadata
    /// conditions (`width:` ..., #2572) are dropped too, since reading the value needs I/O.
    pub fn parse(text: &str) -> ParsedCondition {
        Self::parse_inner(text, false)
    }

    /// Same as [`parse`](Self::parse), but keeps the metadata conditions (#2572) instead of
    /// dropping them. Used by the immediate filter of the list to evaluate the values loaded by a
    /// full scan (`MetadataScanJob`).
    pub fn parse_for_listing(text: &str) -> ParsedCondition {
        Self::parse_inner(text, true)
    }

    fn parse_inner(text: &str, keep_metadata: bool) -> ParsedCondition {
        let mut query = SearchQuery::parse_omnibar_text(text);
        let mut dropped = Vec::new();
        if !query.content.is_empty() {
            query.content = String::new();
            dropped.push("content");
        }
        if query.empty_folders {
            query.empty_folders = false;
            dropped.push("empty");
        }
        if !query.tags.is_empty() {
            query.tags = Vec::new();
            dropped.push("tag");
        }
        if !query.roots.is_empty() {
            query.roots = Vec::new();
            dropped.push("in");
        }
        if !query.exclude.is_empty() {
            query.exclude = String::new();
            dropped.push("exclude");
        }
        if !keep_metadata && !query.metadata.is_empty() {
            dropped.extend(query.metadata.present_keys());
            query.metadata = MetadataConditions::default();
        }
        let condition = Self::from_query(&query);
        ParsedCondition {
            condition,
            query,
            dropped,
        }
    }

    /// Builds from an already dropped `SearchQuery`. Splits `term` into a [`NameMatcher`] and the
    /// rest into `rest`.
    pub fn from_query(query: &SearchQuery) -> Self {
        let mut rest = query.clone();
        rest.term = String::new();
        rest.metadata = MetadataConditions::default();
        Self {
            name: NameMatcher::parse(&query.term),
            rest: (!rest.is_empty()).then_some(rest),
            metadata: (!query.metadata.is_empty()).then(|| query.metadata.clone()),
        }
    }

    /// Whether there is neither a name condition nor a metadata condition.
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.rest.is_none() && self.metadata.is_none()
    }

    /// Whether it has a metadata condition (#2572). If true, matching needs the already scanned
    /// values.
    pub fn reads_metadata(&self) -> bool {
        self.metadata.is_some()
    }

    /// The name condition. If `None`, the name does not narrow.
    pub fn name(&self) -> Option<&NameMatcher> {
        self.name.as_ref()
    }

    /// Whether it can be decided by the name and the type ([`SearchQuery::file_type`]) alone.
    ///
    /// Size, date and attributes require the entity (real size, real modification time, Win32
    /// attributes), so matching a target without an entity (a tree node, the "location" a tab
    /// points at) with a synthetic `FileItem` never matches, and its listing silently disappears.
    /// If this is false, the caller gives up the matching itself.
    pub fn reads_only_name_and_kind(&self) -> bool {
        if self.metadata.is_some() {
            return false;
        }
        let Some(rest) = &self.rest else {
            return true;
        };
        let mut without_kind = rest.clone();
        without_kind.file_type = None;
        without_kind.is_empty()
    }

    /// Builds a matcher to be reused across one scan. If built per item, the lowercasing that
    /// `SearchMatcher` does and the resolution of the date's time zone would be repeated as many
    /// times as there are items.
    pub fn matcher(&self) -> ItemConditionMatcher<'_> {
        ItemConditionMatcher {
            name: self.name.as_ref(),
            rest: self.rest.as_ref().map(SearchQuery::matcher),
            metadata: self.metadata.as_ref().map(MetadataConditions::matcher),
        }
    }
}

/// A matcher made with [`ItemCondition::matcher`], reused across one scan.
pub struct ItemConditionMatcher<'a> {
    name: Option<&'a NameMatcher>,
    rest: Option<SearchMatcher<'a>>,
    metadata: Option<MetadataMatcher>,
}

impl ItemConditionMatcher<'_> {
    /// Whether the item satisfies both the name and metadata conditions (AND). `name_lower` is the
    /// lowercased display name (the caller folds it only once and passes it in).
    ///
    /// **Always false** when there is a metadata condition (#2572). A path that is not given the
    /// values cannot confirm that it is satisfied, so it is excluded. A caller that has the values
    /// uses [`matches_with_metadata`](Self::matches_with_metadata).
    pub fn matches(&self, item: &FileItem, name_lower: &str) -> bool {
        if self.metadata.is_some() {
            return false;
        }
        self.matches_name_and_rest(item, name_lower)
    }

    /// In addition to [`matches`](Self::matches), evaluates the metadata condition (#2572) with
    /// `metadata`. If there is a condition but `metadata` is `None` (not scanned, no value), it
    /// does not match. If there is no condition, `metadata` is not looked at.
    pub fn matches_with_metadata(
        &self,
        item: &FileItem,
        name_lower: &str,
        metadata: Option<&MetadataSortValues>,
    ) -> bool {
        if let Some(matcher) = &self.metadata
            && !metadata.is_some_and(|values| matcher.matches(values))
        {
            return false;
        }
        self.matches_name_and_rest(item, name_lower)
    }

    /// Decides **without looking at** the metadata condition (#2572), by the name and the other
    /// conditions only. An entry for the caller to apply the cheap conditions first and fetch
    /// values only for the items that passed (going to read the values to pass to
    /// `matches_with_metadata`). The result is the same whether or not there is a metadata
    /// condition.
    pub fn matches_ignoring_metadata(&self, item: &FileItem, name_lower: &str) -> bool {
        self.matches_name_and_rest(item, name_lower)
    }

    fn matches_name_and_rest(&self, item: &FileItem, name_lower: &str) -> bool {
        if let Some(name) = self.name
            && !name.matches(&item.name, name_lower)
        {
            return false;
        }
        if let Some(rest) = &self.rest
            && !rest.matches(item)
        {
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::FileType;
    use std::path::PathBuf;

    fn item(name: &str, file_type: FileType, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            file_type,
            size,
            None,
            0,
        )
    }

    fn matches(condition: &ItemCondition, item: &FileItem) -> bool {
        let lower = item.name.to_lowercase();
        condition.matcher().matches(item, &lower)
    }

    #[test]
    fn parse_drops_io_tokens_and_reports_them() {
        let parsed = ItemCondition::parse("*.bak content:x empty:folders tag:a type:txt");
        assert_eq!(parsed.dropped, vec!["content", "empty", "tag"]);
        assert!(parsed.query.file_type.is_some());
        assert!(!parsed.condition.is_empty());
    }

    fn values(width: u32) -> MetadataSortValues {
        MetadataSortValues::from(std::sync::Arc::new(
            crate::domain::item_metadata::ItemMetadata {
                width: Some(width),
                ..Default::default()
            },
        ))
    }

    #[test]
    fn parse_drops_metadata_tokens_and_reports_them() {
        let parsed = ItemCondition::parse("*.jpg width:>1 artist:x");
        assert_eq!(parsed.dropped, vec!["width", "artist"]);
        assert!(!parsed.condition.reads_metadata());
        assert!(!parsed.condition.is_empty());
        assert!(parsed.condition.name().is_some());
        assert!(parsed.query.metadata.is_empty());
    }

    #[test]
    fn parse_for_listing_keeps_metadata() {
        let parsed = ItemCondition::parse_for_listing("*.jpg width:>1 artist:x");
        assert!(parsed.dropped.is_empty());
        assert!(parsed.condition.reads_metadata());
        assert!(!parsed.condition.reads_only_name_and_kind());
        assert!(
            !ItemCondition::parse_for_listing("width:>1")
                .condition
                .is_empty()
        );
    }

    #[test]
    fn plain_matches_rejects_when_metadata_condition_present() {
        let parsed = ItemCondition::parse_for_listing("width:>1");
        let it = item("a.jpg", FileType::File, 0);
        let m = parsed.condition.matcher();
        assert!(!m.matches(&it, "a.jpg"));
        assert!(m.matches_with_metadata(&it, "a.jpg", Some(&values(2))));
        assert!(!m.matches_with_metadata(&it, "a.jpg", Some(&values(1))));
        assert!(!m.matches_with_metadata(&it, "a.jpg", None));
        // If there is no condition, the value is not looked at.
        let plain = ItemCondition::parse_for_listing("a.jpg");
        assert!(
            plain
                .condition
                .matcher()
                .matches_with_metadata(&it, "a.jpg", None)
        );
    }

    #[test]
    fn name_part_keeps_wildcard_semantics() {
        let parsed = ItemCondition::parse("*.bak");
        assert!(matches(
            &parsed.condition,
            &item("x.bak", FileType::File, 0)
        ));
        assert!(!matches(
            &parsed.condition,
            &item("x.bak.txt", FileType::File, 0)
        ));

        let parsed = ItemCondition::parse("bak");
        assert!(matches(
            &parsed.condition,
            &item("x.bak", FileType::File, 0)
        ));
        assert!(matches(
            &parsed.condition,
            &item("x.bak.txt", FileType::File, 0)
        ));
    }

    #[test]
    fn metadata_conditions_apply_without_a_name() {
        let parsed = ItemCondition::parse("type:folder");
        assert!(matches(
            &parsed.condition,
            &item("work", FileType::Directory, 0)
        ));
        assert!(!matches(
            &parsed.condition,
            &item("a.txt", FileType::File, 0)
        ));
    }

    #[test]
    fn size_and_attr_reach_the_matcher() {
        let parsed = ItemCondition::parse("size:>1KB attr:hidden");
        let mut big_hidden = item("a.txt", FileType::File, 5000);
        big_hidden.attributes = 0x2; // FILE_ATTRIBUTE_HIDDEN
        assert!(matches(&parsed.condition, &big_hidden));

        let mut small_hidden = item("b.txt", FileType::File, 100);
        small_hidden.attributes = 0x2;
        assert!(!matches(&parsed.condition, &small_hidden));
    }

    #[test]
    fn in_and_exclude_are_dropped() {
        let parsed = ItemCondition::parse("*.bak in:src;other exclude:node_modules/ type:txt");
        assert_eq!(parsed.dropped, vec!["in", "exclude"]);
        assert!(parsed.query.roots.is_empty());
        assert!(parsed.query.exclude.is_empty());
        assert!(parsed.query.file_type.is_some());
        assert!(!parsed.condition.is_empty());
    }

    #[test]
    fn empty_text_is_empty() {
        assert!(ItemCondition::parse("").condition.is_empty());
        assert!(ItemCondition::parse("content:x").condition.is_empty());
    }

    #[test]
    fn a_regex_name_condition_sees_the_original_case() {
        // If `matches` passed only `name_lower`, the distinction between `(?-i)` and `[A-Z]` would
        // die and this test would fail (#1444).
        let parsed = ItemCondition::parse("m/(?-i)^R/");
        assert!(matches(
            &parsed.condition,
            &item("Report.txt", FileType::File, 0)
        ));
        assert!(!matches(
            &parsed.condition,
            &item("report.txt", FileType::File, 0)
        ));
    }

    #[test]
    fn reads_only_name_and_kind_distinguishes_metadata() {
        assert!(
            ItemCondition::parse("*.png type:image")
                .condition
                .reads_only_name_and_kind(),
            "a condition of only name + type should be true"
        );
        assert!(
            ItemCondition::parse("")
                .condition
                .reads_only_name_and_kind(),
            "an empty condition should be true"
        );
        assert!(
            !ItemCondition::parse("size:>1")
                .condition
                .reads_only_name_and_kind(),
            "a condition including size should be false"
        );
        assert!(
            !ItemCondition::parse("attr:hidden")
                .condition
                .reads_only_name_and_kind(),
            "a condition including attr should be false"
        );
        assert!(
            !ItemCondition::parse("after:2026-01-01")
                .condition
                .reads_only_name_and_kind(),
            "a condition including a date should be false"
        );
    }
}
