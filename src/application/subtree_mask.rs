//! Mask matching on the job side (#2577). It evaluates the matching terms that "narrow the items
//! below" in the held scope (#2229), conditional copy / move (#1451), conditional deletion (#2240)
//! and folder size, including the metadata conditions (`width:` / `height:` / `pages:` / `taken:` /
//! `title:` / `artist:` / `album:`, #2572) as well.
//!
//! [`ItemCondition::parse`] drops the metadata conditions (reading the values needs I/O for each
//! item), so if the job matched on name, size and date only, the conditions would silently
//! disappear. Here the job (a worker thread with COM initialized) reads the values one item at a
//! time with a [`RoleResolver`] and evaluates them.
//!
//! # Pass the cheap conditions first
//!
//! Reading metadata is I/O in which the property handler opens the body for each item. The
//! conditions that can be decided without reading, such as name, size, date and kind (the `cheap`
//! of [`SubtreeMask::parse`]), are applied first, and the resolver is not called for an item that
//! fails them.
//!
//! # Items that are not read
//!
//! Folders, `..`, items that are not absolute paths, and items with an abnormal name that cannot be
//! addressed by the shell are not read, and they are treated as a mismatch for metadata conditions
//! (the same rule as `metadata_matches` of the search FS). If a relative path (a cloud flat ID, or
//! the boundary path of an archive or SFTP) were passed to Win32, it would read something else
//! relative to the current directory, and an abnormal name such as one with a trailing period would
//! be normalized into something else (`a.jpg.` -> `a.jpg`). For a starting point with no local
//! entity, metadata conditions give 0 items (the same as the instant filter and the search of the
//! list).

use crate::application::item_condition::{ItemCondition, ItemConditionMatcher};
use crate::application::roles_updater::{RoleItem, RoleKind, RoleResolver, RoleValue};
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::item_metadata::MetadataSortValues;

/// The parsed result of a mask. It holds the part that does not read metadata (`cheap`) and the
/// complete condition including the part that reads (`full`).
pub struct SubtreeMask {
    /// The condition with the metadata conditions dropped. It can be decided without reading.
    cheap: ItemCondition,
    /// The complete condition including the metadata conditions. `None` if there are no metadata
    /// conditions.
    full: Option<ItemCondition>,
}

impl SubtreeMask {
    pub fn parse(mask: &str) -> Self {
        let cheap = ItemCondition::parse(mask).condition;
        let full = Some(ItemCondition::parse_for_listing(mask).condition)
            .filter(ItemCondition::reads_metadata);
        Self { cheap, full }
    }

    /// Whether it narrows nothing (all files match).
    pub fn is_empty(&self) -> bool {
        self.cheap.is_empty() && self.full.is_none()
    }

    /// Whether matching needs to read metadata.
    pub fn reads_metadata(&self) -> bool {
        self.full.is_some()
    }

    /// Builds a matcher to reuse in one scan (for the same reason as [`ItemCondition::matcher`]).
    pub fn matcher<'a>(&'a self, resolver: &'a dyn RoleResolver) -> SubtreeMaskMatcher<'a> {
        SubtreeMaskMatcher {
            cheap: self.cheap.matcher(),
            full: self.full.as_ref().map(ItemCondition::matcher),
            resolver,
        }
    }
}

/// The matcher made by [`SubtreeMask::matcher`].
pub struct SubtreeMaskMatcher<'a> {
    cheap: ItemConditionMatcher<'a>,
    full: Option<ItemConditionMatcher<'a>>,
    resolver: &'a dyn RoleResolver,
}

impl SubtreeMaskMatcher<'_> {
    /// Whether an item satisfies the mask. The resolver is not called for an item that fails the
    /// cheap conditions.
    pub fn matches(&self, item: &FileItem) -> bool {
        let name_lower = item.name.to_lowercase();
        if !self.cheap.matches(item, &name_lower) {
            return false;
        }
        let Some(full) = &self.full else {
            return true;
        };
        let values = self.read_metadata(item);
        full.matches_with_metadata(item, &name_lower, values.as_ref())
    }

    /// `None` for an item that cannot be read (the "Items that are not read" above) and an item
    /// whose read failed.
    fn read_metadata(&self, item: &FileItem) -> Option<MetadataSortValues> {
        if item.is_dir()
            || item.file_type == FileType::ParentDir
            || !item.path.is_absolute()
            || crate::infrastructure::win32_path::has_shell_unaddressable_component(&item.path)
        {
            return None;
        }
        let role_item = RoleItem {
            index: 0,
            path: item.path.clone(),
            file_type: item.file_type,
            name: item.name.clone(),
            is_virtual: false,
            thumb_size: 0,
            entry_fs: None,
            remote_icon_mime: None,
        };
        match self.resolver.resolve(&role_item, RoleKind::Metadata) {
            Ok(RoleValue::Metadata(Some(meta))) => Some(MetadataSortValues::from(meta)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::error::AppError;
    use crate::domain::item_metadata::ItemMetadata;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    /// A fake resolver that looks up a path -> width table. It records the paths that were called.
    #[derive(Default)]
    struct FakeResolver {
        widths: HashMap<PathBuf, u32>,
        asked: Mutex<Vec<PathBuf>>,
    }

    impl RoleResolver for FakeResolver {
        fn resolve(&self, item: &RoleItem, _kind: RoleKind) -> Result<RoleValue, AppError> {
            self.asked.lock().unwrap().push(item.path.clone());
            let meta = self.widths.get(&item.path).map(|w| {
                Arc::new(ItemMetadata {
                    width: Some(*w),
                    ..Default::default()
                })
            });
            Ok(RoleValue::Metadata(meta))
        }
    }

    impl FakeResolver {
        fn calls(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
    }

    fn file(path: &str) -> FileItem {
        let p = PathBuf::from(path);
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        FileItem::new(name, p, FileType::File, 1, None, 0)
    }

    #[test]
    fn cheap_conditions_short_circuit_before_reading() {
        let mut resolver = FakeResolver::default();
        resolver.widths.insert(PathBuf::from(r"C:\w\a.txt"), 4000);
        let mask = SubtreeMask::parse("*.jpg width:>1000");
        assert!(mask.reads_metadata());
        let matcher = mask.matcher(&resolver);
        assert!(!matcher.matches(&file(r"C:\w\a.txt")));
        assert_eq!(
            resolver.calls(),
            0,
            "an item that fails on name is not read"
        );
    }

    #[test]
    fn unaddressable_or_relative_paths_never_read() {
        let mut resolver = FakeResolver::default();
        for p in ["folder/a.jpg", "https://example.com/a.jpg", r"C:\w\a.jpg."] {
            resolver.widths.insert(PathBuf::from(p), 4000);
        }
        let mask = SubtreeMask::parse("*.jpg* width:>1000");
        let matcher = mask.matcher(&resolver);
        assert!(!matcher.matches(&file("folder/a.jpg")));
        assert!(!matcher.matches(&file("https://example.com/a.jpg")));
        assert!(!matcher.matches(&file(r"C:\w\a.jpg.")));
        let mut dir = file(r"C:\w\d.jpg");
        dir.file_type = FileType::Directory;
        assert!(!matcher.matches(&dir));
        assert_eq!(resolver.calls(), 0);
    }

    #[test]
    fn metadata_values_decide_the_match() {
        let mut resolver = FakeResolver::default();
        resolver.widths.insert(PathBuf::from(r"C:\w\big.jpg"), 4000);
        resolver
            .widths
            .insert(PathBuf::from(r"C:\w\small.jpg"), 800);
        let mask = SubtreeMask::parse("*.jpg width:>1000");
        let matcher = mask.matcher(&resolver);
        assert!(
            matcher.matches(&file(r"C:\w\big.jpg")),
            "value present, match"
        );
        assert!(
            !matcher.matches(&file(r"C:\w\small.jpg")),
            "value present, mismatch"
        );
        assert!(
            !matcher.matches(&file(r"C:\w\none.jpg")),
            "no value is a mismatch"
        );

        // A mask with no metadata conditions does not read.
        let before = resolver.calls();
        let plain = SubtreeMask::parse("*.jpg");
        assert!(!plain.reads_metadata());
        assert!(!plain.is_empty());
        let plain_matcher = plain.matcher(&resolver);
        assert!(plain_matcher.matches(&file(r"C:\w\none.jpg")));
        assert!(!plain_matcher.matches(&file(r"C:\w\none.png")));
        assert_eq!(resolver.calls(), before);
        assert!(SubtreeMask::parse("").is_empty());
    }
}
