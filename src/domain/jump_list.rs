//! The item model and public abstraction of the taskbar Jump List (#799).
//!
//! Puts two categories, "Recent" and "Pinned", on the Windows taskbar. Assembly (which paths go in
//! which order) belongs to the application layer, and the actual registration
//! (`ICustomDestinationList`) belongs to the infrastructure layer; this module defines only the
//! **data and contract** that the two exchange (the same kind of type as
//! [`shortcut`](crate::domain::shortcut)).
//!
//! Each item is registered as a shortcut that "launches NextFiler with an argument". The argument
//! is one path string that `virtual_path_from_arg` (#1078) can interpret, and the assembling side
//! decides it ([`JumpListItem::argument`]).

/// One item of the Jump List.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpListItem {
    /// The item name shown in the menu. Holds a short display name such as a folder name.
    pub title: String,
    /// The full notation of the location shown in the tooltip (native notation for local, a URL
    /// for cloud).
    pub description: String,
    /// The string for one launch argument (before quoting for the command line).
    ///
    /// It must be in a form the receiving side (`command_from_args` → `virtual_path_from_arg`)
    /// can interpret. This string is also used to decide identity (matching items the user
    /// removed).
    pub argument: String,
}

/// One category of the Jump List (a heading + items).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpListCategory {
    /// The heading (already localized).
    pub title: String,
    pub items: Vec<JumpListItem>,
}

/// The backend that publishes an assembled Jump List to the OS.
///
/// Implemented in the infrastructure layer (`ICustomDestinationList`). Publishing involves
/// inter-process calls to the shell and disk writes, so the implementation may assume it moves
/// them off the UI thread. **The call does not return a failure** (even if registering the Jump
/// List fails, the file manager's operations should be able to continue, and it is not worth
/// forcing error handling on the caller. Failures are written to the log).
pub trait JumpListPublisher: Send + Sync {
    /// Replaces the Jump List with the contents of `categories`. The implementation drops empty
    /// categories.
    fn publish(&self, categories: Vec<JumpListCategory>);
}

/// A [`JumpListPublisher`] that does nothing. For tests and for configurations without a Jump List.
pub struct NoopJumpListPublisher;

impl JumpListPublisher for NoopJumpListPublisher {
    fn publish(&self, _categories: Vec<JumpListCategory>) {}
}

/// Removes the items that the user removed from the Jump List (`GetRemovedDestinations`).
///
/// By the contract of `ICustomDestinationList`, **putting a removed item back makes
/// `AppendCategory` fail, and the whole category stops being shown**. The exclusion must be done
/// before every publish (because the removed items stay in our history and pin list).
///
/// Matching is done by **exact match** of the launch argument. What the shell returns is the very
/// `IShellLink` we registered, and the argument is always built as the same string from the same
/// place (a local path is normalized to its real spelling at enumeration time, and a cloud one is
/// the canonical URL), so nothing is missed this way.
///
/// **Case must not be ignored.** The opaque IDs of Google Drive / Box distinguish case, so
/// `gdrive://AbC` and `gdrive://abc` are different places. Removing just one of them would drop
/// the other too.
///
/// Conversely, even if our spelling happened to vary and failed to match a removed item, the
/// shell side also sees that item as "another destination", so `AppendCategory` does not fail (the
/// item merely reappears).
///
/// A category left with no items is discarded so that only its heading does not remain.
pub fn retain_not_removed(
    categories: Vec<JumpListCategory>,
    removed_arguments: &[String],
) -> Vec<JumpListCategory> {
    categories
        .into_iter()
        .filter_map(|mut category| {
            category
                .items
                .retain(|item| !removed_arguments.contains(&item.argument));
            (!category.items.is_empty()).then_some(category)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(argument: &str) -> JumpListItem {
        JumpListItem {
            title: argument.to_string(),
            description: argument.to_string(),
            argument: argument.to_string(),
        }
    }

    fn category(title: &str, arguments: &[&str]) -> JumpListCategory {
        JumpListCategory {
            title: title.to_string(),
            items: arguments.iter().copied().map(item).collect(),
        }
    }

    /// Only the removed items are dropped, and the rest keep their order.
    #[test]
    fn drops_removed_items_and_keeps_order() {
        let categories = vec![category("最近", &[r"C:\a", r"C:\b", r"C:\c"])];
        let filtered = retain_not_removed(categories, &[r"C:\b".to_string()]);
        assert_eq!(
            filtered,
            vec![category("最近", &[r"C:\a", r"C:\c"])],
            "only the removed items should be dropped"
        );
    }

    /// **A difference in case is kept as a distinct location.** The opaque IDs of Google Drive /
    /// Box distinguish case, so ignoring case would drop another location merely by removing one.
    #[test]
    fn treats_case_differences_as_distinct_destinations() {
        let categories = vec![category("ピン留め", &["gdrive://AbC", "gdrive://abc"])];
        let filtered = retain_not_removed(categories, &["gdrive://AbC".to_string()]);
        assert_eq!(filtered, vec![category("ピン留め", &["gdrive://abc"])]);
    }

    /// A category whose items were all removed is dropped together with its heading (a lone empty
    /// heading would look bad, and it would also mean passing an empty collection to
    /// `AppendCategory`).
    #[test]
    fn drops_categories_that_became_empty() {
        let categories = vec![
            category("最近", &[r"C:\a"]),
            category("ピン留め", &[r"C:\b"]),
        ];
        let filtered = retain_not_removed(categories, &[r"C:\a".to_string()]);
        assert_eq!(filtered, vec![category("ピン留め", &[r"C:\b"])]);
    }

    /// If nothing was removed, everything passes through as is.
    #[test]
    fn keeps_everything_when_nothing_was_removed() {
        let categories = vec![category("最近", &[r"C:\a"])];
        assert_eq!(retain_not_removed(categories.clone(), &[]), categories);
    }
}
