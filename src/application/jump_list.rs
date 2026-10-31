//! Assembly of the two categories shown in the Jump List (#799).
//!
//! "Recent" is based on the visit history of [`HistoryManager`](super::history_manager), and
//! "Pinned" on the list of [`PinnedFolderManager`](super::pinned_folder_manager). Both are received
//! as arrays of the canonical URL of `VirtualPath` (`to_canonical_url()`), and the display name,
//! tooltip and launch argument are decided and lowered into [`JumpListCategory`].
//!
//! This is pure assembly that never touches Win32, so it can be unit-tested as it is. Registration
//! with the OS is in [`infrastructure::jump_list`](crate::infrastructure::jump_list).

use crate::domain::jump_list::{JumpListCategory, JumpListItem};
use crate::domain::virtual_path::VirtualPath;

/// Upper limit on the number of items shown in one category.
///
/// The display frame of the Jump List depends on the user setting (the taskbar's "Number of recent
/// items to display in Jump Lists"), and what overflows is simply not shown. It is kept aligned
/// with the number the history side keeps (`MAX_HISTORY` of `HistoryManager`), so that it does not
/// pile up without limit.
const MAX_ITEMS_PER_CATEGORY: usize = 10;

/// Assembles the two categories "Pinned" and "Recent".
///
/// - `pinned` / `recent` are both strings of `VirtualPath::to_canonical_url()` (`recent` is
///   newest first).
/// - If `recent_enabled` is false, "Recent" is dropped altogether (a privacy setting. History that
///   has already been published also disappears by republishing with this applied).
///
/// **Pinned locations are removed from "Recent"**. A location that appears twice in the same menu
/// is hard to choose from, and Explorer's Jump List treats it the same way.
///
/// Headings (`pinned://` etc.) and the shell namespace are excluded by
/// [`is_real_location`](super::navigator::is_real_location). It shares the same decision as whether
/// something can be pinned, so "it could be pinned but does not appear in the Jump List" cannot
/// happen. If the same location appears more than once in a list, only the first is kept (to guard
/// against hand-edited config and history from before normalization).
pub fn build_categories(
    pinned: &[String],
    recent: &[String],
    recent_enabled: bool,
) -> Vec<JumpListCategory> {
    let pinned_items = build_items(pinned, &[]);
    let mut categories = Vec::new();
    if !pinned_items.is_empty() {
        categories.push(JumpListCategory {
            title: crate::fl!("jump-list-pinned"),
            items: pinned_items.clone(),
        });
    }
    if recent_enabled {
        let recent_items = build_items(recent, &pinned_items);
        if !recent_items.is_empty() {
            categories.push(JumpListCategory {
                title: crate::fl!("jump-list-recent"),
                items: recent_items,
            });
        }
    }
    categories
}

/// Converts an array of canonical URLs into a list of items. Drops those that duplicate `exclude`,
/// duplicates within itself, and locations that are out of scope, and cuts off at the limit.
fn build_items(urls: &[String], exclude: &[JumpListItem]) -> Vec<JumpListItem> {
    let mut items: Vec<JumpListItem> = Vec::new();
    for url in urls {
        if items.len() >= MAX_ITEMS_PER_CATEGORY {
            break;
        }
        let Some(item) = to_item(url) else {
            continue;
        };
        let duplicated = |existing: &JumpListItem| existing.argument == item.argument;
        if items.iter().any(duplicated) || exclude.iter().any(duplicated) {
            continue;
        }
        items.push(item);
    }
    items
}

/// Converts one canonical URL into an item. `None` for a location that is not put on the Jump List.
fn to_item(canonical_url: &str) -> Option<JumpListItem> {
    let vpath = VirtualPath::from_string(canonical_url);
    if !super::navigator::is_real_location(&vpath) {
        return None;
    }
    let description = vpath.address_bar_path();
    // The display name is the folder name. A location without a name, such as a drive root (`C:\`),
    // uses the full notation.
    let title = vpath.file_name().unwrap_or_else(|| description.clone());
    Some(JumpListItem {
        title,
        description,
        argument: argument_for(&vpath),
    })
}

/// The string for one argument passed to NextFiler when an item is clicked.
///
/// **A local / UNC path that exists is passed in native notation as it is**. `to_canonical_url()`
/// returns `file:///C:/foo`, but this can reach the user's eyes, for example in the item's
/// properties, and there is no need to put the raw URL form on the command line. Even in native
/// notation, [`classify_paths`](crate::infrastructure::single_instance::classify_paths) judges it
/// to be an "openable location" with `is_dir()` and it enters `ShowFolders`.
///
/// Anything else (cloud, archive, search results, cloud pseudo root) has no native notation, so the
/// canonical URL is passed. Because this contains `://`, the three predicates on the
/// [`is_non_physical_arg`](crate::infrastructure::single_instance) side (the exclusion of fully
/// qualified paths, the resolution by `from_string`, and the classification as an "openable
/// location") all take effect (#1078).
///
/// The branch condition is the same as the one `to_canonical_url()` holds internally (even for
/// `Physical`, a string containing `://` is returned as it is without being turned into `file://`).
/// A cloud pseudo root (`onedrive-root://` etc.) is stored in `Physical`, so it cannot be told
/// apart by whether it is `Physical` alone.
fn argument_for(vpath: &VirtualPath) -> String {
    match vpath {
        VirtualPath::Physical(path) => {
            let native = path.to_string_lossy();
            if native.contains("://") {
                vpath.to_canonical_url()
            } else {
                native.into_owned()
            }
        }
        other => other.to_canonical_url(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(categories: &[JumpListCategory]) -> Vec<Vec<&str>> {
        categories
            .iter()
            .map(|c| c.items.iter().map(|i| i.argument.as_str()).collect())
            .collect()
    }

    /// The argument of a local path is the native notation (it does not produce `file://`). The
    /// display name is the folder name, and the tooltip is the full notation.
    #[test]
    fn local_paths_use_native_notation() {
        let categories = build_categories(&[r"file:///C:/Users/foo".to_string()], &[], true);
        let item = &categories[0].items[0];
        assert_eq!(item.argument, r"C:\Users\foo");
        assert_eq!(item.title, "foo");
        assert_eq!(item.description, r"C:\Users\foo");
    }

    /// A UNC path is also passed in native notation as it is.
    #[test]
    fn unc_paths_use_native_notation() {
        let categories = build_categories(&[r"file://server/share/dir".to_string()], &[], true);
        assert_eq!(categories[0].items[0].argument, r"\\server\share\dir");
    }

    /// A drive root that has no name uses the full notation as the display name (it is not made an
    /// empty string. An empty title has no meaning as a menu item).
    #[test]
    fn drive_root_falls_back_to_full_notation_for_title() {
        let categories = build_categories(&[r"file:///C:/".to_string()], &[], true);
        let item = &categories[0].items[0];
        assert_eq!(item.argument, r"C:\");
        assert!(!item.title.is_empty(), "the title must not be empty");
    }

    /// A location that has no native notation (cloud) uses the canonical URL as the argument.
    /// Unless it is in a form that can be restored by `from_string`, it cannot be opened even when
    /// clicked.
    #[test]
    fn cloud_paths_use_canonical_url() {
        let url = "gdrive://root:Google%20Drive";
        let categories = build_categories(&[url.to_string()], &[], true);
        let argument = &categories[0].items[0].argument;
        assert_eq!(argument, url);
        assert_eq!(
            VirtualPath::from_string(argument),
            VirtualPath::from_string(url),
            "the argument should return to the original location via from_string"
        );
    }

    /// A cloud pseudo root is held in `Physical`, but it has no native notation, so the canonical
    /// URL is passed.
    #[test]
    fn cloud_pseudo_roots_use_canonical_url() {
        let categories = build_categories(&["onedrive-root://".to_string()], &[], true);
        assert_eq!(categories[0].items[0].argument, "onedrive-root://");
    }

    /// Section headings and the shell namespace are not put on the list (the same decision as
    /// whether something can be pinned).
    #[test]
    fn skips_section_roots_and_shell_paths() {
        let categories = build_categories(
            &[
                "pinned://".to_string(),
                "drives://".to_string(),
                "shell://::{645FF040-5081-101B-9F08-00AA002F954E}".to_string(),
            ],
            &[],
            true,
        );
        assert!(
            categories.is_empty(),
            "headings only should yield empty: {categories:?}"
        );
    }

    /// Pinned locations are not shown again on top of "Recent".
    #[test]
    fn recent_excludes_pinned_locations() {
        let categories = build_categories(
            &[r"file:///C:/a".to_string()],
            &[r"file:///C:/a".to_string(), r"file:///C:/b".to_string()],
            true,
        );
        assert_eq!(arguments(&categories), vec![vec![r"C:\a"], vec![r"C:\b"]]);
    }

    /// Duplicates within the same category keep only the first (the order is preserved).
    #[test]
    fn deduplicates_within_a_category() {
        let categories = build_categories(
            &[],
            &[
                r"file:///C:/a".to_string(),
                r"file:///C:/b".to_string(),
                r"file:///C:/a".to_string(),
            ],
            true,
        );
        assert_eq!(arguments(&categories), vec![vec![r"C:\a", r"C:\b"]]);
    }

    /// The order of the categories is "Pinned" then "Recent".
    #[test]
    fn pinned_category_comes_first() {
        let categories = build_categories(
            &[r"file:///C:/pin".to_string()],
            &[r"file:///C:/recent".to_string()],
            true,
        );
        assert_eq!(categories.len(), 2);
        assert_eq!(categories[0].items[0].argument, r"C:\pin");
        assert_eq!(categories[1].items[0].argument, r"C:\recent");
    }

    /// With the privacy setting off, "Recent" is dropped altogether. Pinned is kept (the user
    /// explicitly registered it, and it is not a matter of records).
    #[test]
    fn disabling_recent_drops_only_that_category() {
        let categories = build_categories(
            &[r"file:///C:/pin".to_string()],
            &[r"file:///C:/recent".to_string()],
            false,
        );
        assert_eq!(arguments(&categories), vec![vec![r"C:\pin"]]);
    }

    /// Cut off at the limit.
    #[test]
    fn caps_items_per_category() {
        let recent: Vec<String> = (0..MAX_ITEMS_PER_CATEGORY + 5)
            .map(|i| format!("file:///C:/dir{i}"))
            .collect();
        let categories = build_categories(&[], &recent, true);
        assert_eq!(categories[0].items.len(), MAX_ITEMS_PER_CATEGORY);
        assert_eq!(categories[0].items[0].argument, r"C:\dir0");
    }

    /// If there is nothing to put on, the category is not created (an empty heading is not
    /// published).
    #[test]
    fn produces_no_categories_when_nothing_to_show() {
        assert!(build_categories(&[], &[], true).is_empty());
    }
}
