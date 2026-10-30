//! The rules of visibility at enumeration time (#835 hidden attribute + #1457 always-hidden
//! patterns).
//!
//! It lives in domain because recursive enumerations (search, flattening; #2338) receive the same
//! rules via [`ListingSink`](crate::domain::file_system::ListingSink) — merely dropping rows from the
//! display would let a file system that does not know the rules descend under a hidden folder and
//! show its contents in the list. The application point and the resolving material
//! ([`VisibilitySource`](crate::application::visibility_filter::VisibilitySource)) stay in the
//! application layer.

use crate::domain::FileItem;
use crate::domain::file_system::FileType;
use crate::domain::name_matcher::NameMatcher;
use std::sync::Arc;

/// The set of enumeration filters.
#[derive(Clone, Default)]
pub struct VisibilityFilter {
    /// Whether to show items with the hidden attribute (`FILE_ATTRIBUTE_HIDDEN`) (#835).
    pub show_hidden: bool,
    /// The always-hidden patterns (#1457). `None` means "no patterns / temporarily lifted".
    pub hide: Option<Arc<NameMatcher>>,
}

impl VisibilityFilter {
    /// Whether to include `item` in the list.
    pub fn admits(&self, item: &FileItem) -> bool {
        if item.file_type == FileType::ParentDir {
            // `..` is the navigation route, so it is not removed.
            return true;
        }
        if !self.show_hidden && item.is_hidden() {
            return false;
        }
        if let Some(m) = &self.hide {
            let lower = item.name.to_lowercase();
            if m.matches(&item.name, &lower) {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const HIDDEN: u32 = 0x2;

    fn mk(name: &str, file_type: FileType, attrs: u32) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\dir\\{name}")),
            file_type,
            0,
            None,
            attrs,
        )
    }

    #[test]
    fn parent_dir_is_always_admitted() {
        let filter = VisibilityFilter {
            show_hidden: false,
            hide: NameMatcher::parse_masks("*").map(Arc::new),
        };
        assert!(filter.admits(&mk("..", FileType::ParentDir, 0)));
    }

    #[test]
    fn hidden_attribute_and_patterns_are_independent() {
        let hide = NameMatcher::parse_masks("thumbs.db").map(Arc::new);

        // Even with show_hidden = true, a match of the hide pattern is dropped.
        let filter = VisibilityFilter {
            show_hidden: true,
            hide: hide.clone(),
        };
        assert!(
            !filter.admits(&mk("Thumbs.db", FileType::File, 0)),
            "it should match ignoring case"
        );
        assert!(filter.admits(&mk("secret.txt", FileType::File, HIDDEN)));

        // With hide = None and show_hidden = false, only the hidden attribute is dropped.
        let filter = VisibilityFilter {
            show_hidden: false,
            hide: None,
        };
        assert!(!filter.admits(&mk("secret.txt", FileType::File, HIDDEN)));
        assert!(filter.admits(&mk("visible.txt", FileType::File, 0)));
    }
}
