//! The domain model of file tags (#641 / #1317).
//!
//! A folder hierarchy ties one item to one place, but a tag can give one item several contexts.
//! It is an "organizing axis independent of location" equivalent to the tags of macOS Finder /
//! Files (files.community), and tagged items can be gathered across folders into a single list (the
//! aggregated view itself is #1318).
//!
//! # The item-side key
//!
//! The target of a tag assignment is held as the **string of `VirtualPath::to_canonical_url()`**.
//! It is a string that went through **the same function** as pinning
//! ([`PinnedFolderManager`](crate::application::pinned_folder_manager)) and the `dir_key` of the
//! state overlay (#479), so local and cloud are handled on an equal footing. It is a different
//! thing from a raw path string, so the side that puts it in and the side that looks it up must
//! always go through the same derivation (mixing this up in #479 made a test fail).
//!
//! # Why items are referenced by ID, not by name
//!
//! What the assignment table holds is a [`TagId`], not a name. If it held names, the moment a tag
//! was renamed all assignments would be lost (or the assignment table would have to be rewritten at
//! every rename). The name is an attribute for display only, and the model is not broken even if
//! there are two tags with the same name.

use crate::domain::file_system::FileItem;
use crate::domain::item_metadata::MetadataSortValues;
use std::fmt;

/// The stable ID of a tag. It does not change on rename, so the assignment table refers to tags by
/// it.
///
/// The substance is a short string that can be written as is in `tags.toml` (`t1` / `t2` …). It is
/// kept in a form a person can follow when reading the settings file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TagId(String);

impl TagId {
    /// Restores from a saved string.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TagId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The color of a tag. A **fixed palette**; an arbitrary color cannot be chosen.
///
/// There are two reasons for not letting users pick a free hex value. A different effective color
/// can be applied for light and dark (a pale yellow disappears on a white background, and a deep
/// blue sinks into a dark one), and the contrast ratio against the background can be verified by
/// tests (the same verification as the `DEFAULT_COLORS` of #865 / #479 is applied). The actual RGB
/// values are held by the display layer — the domain decides only "which color".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TagColor {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
}

impl TagColor {
    /// All colors (the palette order = the order in the color-selection UI).
    pub const ALL: &'static [TagColor] = &[
        TagColor::Red,
        TagColor::Orange,
        TagColor::Yellow,
        TagColor::Green,
        TagColor::Blue,
        TagColor::Purple,
        TagColor::Gray,
    ];

    /// The stable string written to `tags.toml`.
    pub fn as_str(self) -> &'static str {
        match self {
            TagColor::Red => "red",
            TagColor::Orange => "orange",
            TagColor::Yellow => "yellow",
            TagColor::Green => "green",
            TagColor::Blue => "blue",
            TagColor::Purple => "purple",
            TagColor::Gray => "gray",
        }
    }

    /// Restores from a saved string. `None` for an unknown string.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.as_str() == s)
    }

    /// The i18n message ID of the color name.
    ///
    /// An outlet so that **the color itself is not the only clue** (the same reason as
    /// `RowOverlay.label_key` of #479). For users who have trouble telling colors apart, both the
    /// color-selection UI and the badge description must be conveyed by name.
    pub fn label_key(self) -> &'static str {
        match self {
            TagColor::Red => "tag-color-red",
            TagColor::Orange => "tag-color-orange",
            TagColor::Yellow => "tag-color-yellow",
            TagColor::Green => "tag-color-green",
            TagColor::Blue => "tag-color-blue",
            TagColor::Purple => "tag-color-purple",
            TagColor::Gray => "tag-color-gray",
        }
    }
}

/// The definition of one tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    /// The stable ID. The assignment table refers to tags by it.
    pub id: TagId,
    /// The display name. [`id`](Self::id) does not change on rename.
    pub name: String,
    /// The color on the palette.
    pub color: TagColor,
    /// Whether it is a temporary tag (#1769). If true, it is a throwaway working set that is **not
    /// saved** to `tags.toml` and disappears naturally when the process ends. Excluding it from the
    /// persisted definitions, assignments and auto-assignment rules is done on the
    /// [`TagManager::snapshot`](crate::application::tag_manager::TagManager::snapshot) side.
    pub temporary: bool,
}

/// The outlet that holds and queries tag definitions and the "item → tag" assignments.
///
/// The implementation is [`TagManager`](crate::application::tag_manager::TagManager). Persistence
/// itself is done by the infrastructure side (`tags.toml`), and this trait handles only the
/// **current in-memory values**.
///
/// It can be mutated through `&self` (interior mutability) because the UI thread shares a single
/// instance across an `Arc` and touches it from both assignment and display.
pub trait TagStore: Send + Sync {
    /// Returns the defined tags in display order (creation order).
    fn tags(&self) -> Vec<Tag>;

    /// Returns the tags that were **attached by hand** to the given item (canonical URL), in the
    /// display order of the definitions.
    ///
    /// An ID that disappeared from the definitions is not returned (even if debris remains in the
    /// assignment table, it is not shown).
    ///
    /// Auto-assignment rules (#1455) are not included. Attaching and detaching
    /// ([`assign`](Self::assign) / [`unassign`](Self::unassign)) can only move these, so this outlet
    /// is needed to **make the check state of the menu match "what changes when pressed"**. What
    /// display and search look at is [`tags_for_item`](Self::tags_for_item), which includes rules.
    fn tags_for(&self, key: &str) -> Vec<Tag>;

    /// Returns the tags attached to the given item, **combining manual assignments and
    /// auto-assignment rules**, in the display order of the definitions (#1455). This is what the
    /// list badges, the "Tags" column, the info chip and the `tag:` of search look at.
    ///
    /// There are three arguments because the rules look at both **identity** and **location**:
    ///
    /// - `key` is the identity key of the assignment table (`item_identity_key`). Manual assignments
    ///   are looked up by this.
    /// - `scope` is the **witness of an ancestor** (`scope_witness`) used to judge a rule's
    ///   "location" restriction. The identity key cannot stand in for it because, for Google Drive /
    ///   Box, that key is the item's own opaque ID (`gdrive://abc123`) = it has no ancestors, and
    ///   walking ancestors from it would make every rule restricted to a location miss. In a place
    ///   with no material for the judgment, `None` — only rules with a location lose their effect,
    ///   and rules without a location work as usual.
    /// - `item` is needed for the conditions on kind and modification time.
    /// - `metadata` is the outlet that supplies values for rules with metadata conditions (`width:`
    ///   `artist:` …, #2578). It is called only after the conditions that are cheap for the
    ///   implementation have passed, and at most once per call. If it returns `None` (not yet
    ///   scanned or no value), a rule with a metadata condition does not match.
    ///
    /// **The default implementation delegates to [`tags_for`](Self::tags_for)**, so an implementation
    /// with no rules (a test stub) need not write anything.
    fn tags_for_item(
        &self,
        key: &str,
        _scope: Option<&str>,
        _item: &FileItem,
        _metadata: &dyn Fn() -> Option<MetadataSortValues>,
    ) -> Vec<Tag> {
        self.tags_for(key)
    }

    /// Assigns. If already attached, does nothing and returns `false`.
    fn assign(&self, key: &str, tag: &TagId) -> bool;

    /// Unassigns. `false` if not attached.
    fn unassign(&self, key: &str, tag: &TagId) -> bool;
}

/// The outlet that looks up the assignment table **each time** (#1319).
///
/// Used by the `tag:` filter of search. The registry of backends is built only once at app startup,
/// whereas the assignment table is plugged in afterwards — if it were received by value, the `None`
/// at the time the registry was built would be burned in and `tag:` would never take effect. A shape
/// for passing "something that may not exist yet".
pub trait TagStoreSource: Send + Sync {
    /// The current assignment table. `None` if the tag feature is not wired up.
    fn tag_store(&self) -> Option<std::sync::Arc<dyn TagStore>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_strings_round_trip() {
        for color in TagColor::ALL {
            assert_eq!(TagColor::parse(color.as_str()), Some(*color));
        }
        assert_eq!(TagColor::parse("chartreuse"), None);
    }

    /// The saved string and the label key are unique per color. Mixing them up would turn two colors
    /// into the same color in the settings file, or line up the same name twice in the
    /// color-selection UI.
    #[test]
    fn every_color_has_a_distinct_string_and_label() {
        let strings: std::collections::HashSet<_> =
            TagColor::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(strings.len(), TagColor::ALL.len());
        let labels: std::collections::HashSet<_> =
            TagColor::ALL.iter().map(|c| c.label_key()).collect();
        assert_eq!(labels.len(), TagColor::ALL.len());
    }
}
