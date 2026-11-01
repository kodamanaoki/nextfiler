//! Assembly of the taskbar tray right-click menu (#1441). A pure model that does not touch Win32.
//!
//! The order is "Open / New Window / (Pinned ▸) / (Recent locations ▸) / Exit". The middle two
//! are built from the **same material** as the taskbar Jump List (#799) (the result of
//! [`build_categories`](crate::application::jump_list::build_categories)), and the launch argument
//! of the chosen item uses the Jump List's `argument` as is — the receiving side is
//! `IpcCommand::ShowFolders`, entered in the same form through the same mouth as a Jump List
//! click.
//!
//! An item id has meaning **only inside this menu** (a space separate from the main window's
//! `IDM_*`; it is used only in the host window's `WM_COMMAND` and the return value of
//! `TrackPopupMenuEx`). The location items are numbered consecutively from [`ID_LOCATION_BASE`],
//! and [`TrayMenuModel::action_for`] maps them back to the `argument`.

use crate::domain::jump_list::JumpListCategory;

/// "Open" — shows the hidden windows and brings them to the front.
pub const ID_OPEN: u32 = 1;
/// "New Window" — builds one window, cascaded from the most recently active window.
pub const ID_NEW_WINDOW: u32 = 2;
/// "Exit" — closes all windows and ends the process (destroys them rather than hiding, even while
/// stored in the tray).
pub const ID_EXIT: u32 = 3;
/// The first id of the location items. After it come consecutive numbers in the order
/// [`TrayMenuModel::build`] lined them up.
pub const ID_LOCATION_BASE: u32 = 100;

/// One row of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayMenuEntry {
    Item {
        id: u32,
        label: String,
    },
    Separator,
    /// A submenu. Its contents are only `Item`s (no nesting).
    Submenu {
        label: String,
        items: Vec<TrayMenuEntry>,
    },
}

/// The operation that the chosen item means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    NewWindow,
    Exit,
    /// One launch argument, the same as the Jump List (in a form `virtual_path_from_arg` can
    /// interpret).
    OpenLocation(String),
}

/// The assembled menu. `entries` is mapped onto a Win32 menu, and the id that comes back is
/// returned to an operation with [`Self::action_for`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuModel {
    pub entries: Vec<TrayMenuEntry>,
    /// The launch arguments of the location items. Index + [`ID_LOCATION_BASE`] is that item's id.
    locations: Vec<String>,
}

impl TrayMenuModel {
    /// Builds the menu from the Jump List categories (empty categories are presumed to have been
    /// dropped by the caller, but they are not added here either if empty).
    pub fn build(categories: &[JumpListCategory]) -> Self {
        let mut entries = vec![
            TrayMenuEntry::Item {
                id: ID_OPEN,
                label: crate::fl!("tray-menu-open"),
            },
            TrayMenuEntry::Item {
                id: ID_NEW_WINDOW,
                label: crate::fl!("tray-menu-new-window"),
            },
        ];
        let mut locations: Vec<String> = Vec::new();
        let mut submenus = Vec::new();
        for category in categories {
            if category.items.is_empty() {
                continue;
            }
            let items = category
                .items
                .iter()
                .map(|item| {
                    let id = ID_LOCATION_BASE + locations.len() as u32;
                    locations.push(item.argument.clone());
                    TrayMenuEntry::Item {
                        id,
                        label: item.title.clone(),
                    }
                })
                .collect();
            submenus.push(TrayMenuEntry::Submenu {
                label: category.title.clone(),
                items,
            });
        }
        if !submenus.is_empty() {
            entries.push(TrayMenuEntry::Separator);
            entries.extend(submenus);
        }
        entries.push(TrayMenuEntry::Separator);
        entries.push(TrayMenuEntry::Item {
            id: ID_EXIT,
            label: crate::fl!("tray-menu-exit"),
        });
        Self { entries, locations }
    }

    /// Maps a `TrackPopupMenuEx` / `WM_COMMAND` id to an operation. 0 (nothing chosen) and
    /// out-of-range ids give `None`.
    pub fn action_for(&self, id: u32) -> Option<TrayAction> {
        match id {
            ID_OPEN => Some(TrayAction::Open),
            ID_NEW_WINDOW => Some(TrayAction::NewWindow),
            ID_EXIT => Some(TrayAction::Exit),
            id if id >= ID_LOCATION_BASE => self
                .locations
                .get((id - ID_LOCATION_BASE) as usize)
                .cloned()
                .map(TrayAction::OpenLocation),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::jump_list::JumpListItem;

    fn category(title: &str, args: &[&str]) -> JumpListCategory {
        JumpListCategory {
            title: title.to_string(),
            items: args
                .iter()
                .map(|a| JumpListItem {
                    title: format!("title of {a}"),
                    description: a.to_string(),
                    argument: a.to_string(),
                })
                .collect(),
        }
    }

    fn ids(entries: &[TrayMenuEntry]) -> Vec<u32> {
        entries
            .iter()
            .flat_map(|e| match e {
                TrayMenuEntry::Item { id, .. } => vec![*id],
                TrayMenuEntry::Separator => vec![],
                TrayMenuEntry::Submenu { items, .. } => ids(items),
            })
            .collect()
    }

    /// Of the fixed items, "Open / New Window" come first and "Exit" last. With no locations, the
    /// separator is only the one before Exit (no empty submenu or consecutive separators).
    #[test]
    fn fixed_items_come_first_and_exit_last() {
        let model = TrayMenuModel::build(&[]);
        assert_eq!(model.entries.len(), 4);
        assert!(matches!(
            model.entries[0],
            TrayMenuEntry::Item { id: ID_OPEN, .. }
        ));
        assert!(matches!(
            model.entries[1],
            TrayMenuEntry::Item {
                id: ID_NEW_WINDOW,
                ..
            }
        ));
        assert_eq!(model.entries[2], TrayMenuEntry::Separator);
        assert!(matches!(
            model.entries[3],
            TrayMenuEntry::Item { id: ID_EXIT, .. }
        ));
        assert_eq!(model.action_for(ID_OPEN), Some(TrayAction::Open));
        assert_eq!(model.action_for(ID_NEW_WINDOW), Some(TrayAction::NewWindow));
        assert_eq!(model.action_for(ID_EXIT), Some(TrayAction::Exit));
        assert_eq!(model.action_for(0), None, "nothing was chosen");
        assert_eq!(
            model.action_for(ID_LOCATION_BASE),
            None,
            "there are no locations"
        );
    }

    /// A category becomes a submenu only when it has contents, and is sandwiched by separators
    /// between the fixed items and Exit.
    #[test]
    fn categories_become_submenus_only_when_non_empty() {
        let model = TrayMenuModel::build(&[
            category("Pinned", &[r"C:\pin"]),
            category("Empty", &[]),
            category("Recent", &[r"C:\a", r"C:\b"]),
        ]);
        // Open / New Window / --- / Pinned ▸ / Recent ▸ / --- / Exit
        assert_eq!(model.entries.len(), 7);
        assert_eq!(model.entries[2], TrayMenuEntry::Separator);
        let TrayMenuEntry::Submenu { label, items } = &model.entries[3] else {
            panic!("the 3rd is a submenu: {:?}", model.entries[3]);
        };
        assert_eq!(label, "Pinned");
        assert_eq!(items.len(), 1);
        let TrayMenuEntry::Submenu { label, items } = &model.entries[4] else {
            panic!("the 4th is a submenu: {:?}", model.entries[4]);
        };
        assert_eq!(label, "Recent");
        assert_eq!(items.len(), 2);
        assert_eq!(model.entries[5], TrayMenuEntry::Separator);
        assert!(matches!(
            model.entries[6],
            TrayMenuEntry::Item { id: ID_EXIT, .. }
        ));
    }

    /// Location ids are consecutive across categories and map back to the `argument`. The display
    /// name is the `title`.
    #[test]
    fn location_ids_map_back_to_their_argument() {
        let model = TrayMenuModel::build(&[
            category("Pinned", &[r"C:\pin"]),
            category("Recent", &["gdrive://root/abc", r"\\nas\share"]),
        ]);
        assert_eq!(
            model.action_for(ID_LOCATION_BASE),
            Some(TrayAction::OpenLocation(r"C:\pin".into()))
        );
        assert_eq!(
            model.action_for(ID_LOCATION_BASE + 1),
            Some(TrayAction::OpenLocation("gdrive://root/abc".into()))
        );
        assert_eq!(
            model.action_for(ID_LOCATION_BASE + 2),
            Some(TrayAction::OpenLocation(r"\\nas\share".into()))
        );
        assert_eq!(model.action_for(ID_LOCATION_BASE + 3), None);
        let TrayMenuEntry::Submenu { items, .. } = &model.entries[3] else {
            panic!();
        };
        assert_eq!(
            items[0],
            TrayMenuEntry::Item {
                id: ID_LOCATION_BASE,
                label: r"title of C:\pin".into()
            }
        );
    }

    /// The ids of fixed items and locations never collide (location ids start above the band of
    /// the fixed items).
    #[test]
    fn ids_never_collide() {
        let many: Vec<String> = (0..50).map(|i| format!(r"C:\d{i}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let model = TrayMenuModel::build(&[category("Recent", &refs)]);
        let all = ids(&model.entries);
        let mut sorted = all.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(all.len(), sorted.len(), "ids are duplicated: {all:?}");
        const { assert!(ID_LOCATION_BASE > ID_EXIT) };
    }
}
