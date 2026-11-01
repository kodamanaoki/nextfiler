//! A popup for choosing the criterion of the group display (#2570).
//!
//! Opened from "Group By" in the View menu (`IDM_VIEW_GROUP_MENU`) and from `group-menu` in the
//! command palette. It lines up the 12 items — "No Grouping", name, type, modified time, created
//! time, size, and the 6 metadata items (date taken, image dimensions, title, artist, album, page
//! count) — with a check on the current criterion. Laying the 12 items flat on the menu bar would
//! stretch the View menu and use up the access keys, so, like sorting (`sort_menu`), they are put
//! in a popup that opens on choosing.
//!
//! # The chosen item merges into the existing dispatch
//!
//! Grouping is not applied here. The chosen command id is posted as `WM_COMMAND` through
//! [`popup_host::forward_as_command`] and flows into the `IDM_VIEW_GROUP_*` arm of
//! `command_handler/view.rs` (→ `ViewSettingsController::set_group_role`), the same as the menu,
//! the palette and `[keybindings]`.
//!
//! # Division of the borrow into sections (#1725)
//!
//! The same as `sort_menu`. It is opened by the posting target of `AppMessage::ShowPopupMenu`; the
//! menu is assembled in the before-opening section by reading the current criterion by value, and
//! the after-closing section only posts.

use super::popup_host::{self, PopupRequest};
use super::{ViewSettingsController, WindowState};
use crate::application::item_model::SortRole;
use crate::presentation::command_registry::{self, CommandContext};
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use windows::Win32::Foundation::HWND;

/// One row of the popup.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    /// A selectable item.
    Item {
        /// The command id to post (`IDM_VIEW_GROUP_*`).
        id: usize,
        /// The i18n key of the label (the command registry's `name_key`).
        label_key: &'static str,
        /// Whether the current criterion is this item.
        checked: bool,
    },
    /// A separator line.
    Separator,
}

/// The layout order (clear → separator → the 5 file-attribute criteria → separator → the 6
/// metadata items). A separator is `None`.
const LAYOUT: [Option<usize>; 14] = [
    Some(menu::IDM_VIEW_GROUP_NONE),
    None,
    Some(menu::IDM_VIEW_GROUP_NAME),
    Some(menu::IDM_VIEW_GROUP_TYPE),
    Some(menu::IDM_VIEW_GROUP_MODIFIED),
    Some(menu::IDM_VIEW_GROUP_CREATED),
    Some(menu::IDM_VIEW_GROUP_SIZE),
    None,
    Some(menu::IDM_VIEW_GROUP_DATE_TAKEN),
    Some(menu::IDM_VIEW_GROUP_DIMENSIONS),
    Some(menu::IDM_VIEW_GROUP_TITLE),
    Some(menu::IDM_VIEW_GROUP_ARTIST),
    Some(menu::IDM_VIEW_GROUP_ALBUM),
    Some(menu::IDM_VIEW_GROUP_PAGES),
];

/// Builds the popup's rows from the current criterion (`None` is no grouping / an uninitialized
/// view).
///
/// The checks are decided by calling the command registry's `checked` predicate as it is, so that
/// they do not disagree with the menu / palette display (the comparison rule is not held in two
/// places).
fn entries(group_role: Option<SortRole>) -> Vec<Entry> {
    let ctx = CommandContext {
        group_role,
        ..Default::default()
    };
    LAYOUT
        .iter()
        .filter_map(|slot| {
            let Some(id) = *slot else {
                return Some(Entry::Separator);
            };
            let command = command_registry::by_id(id)?;
            Some(Entry::Item {
                id,
                label_key: command.name_key,
                checked: command.checked.is_some_and(|f| f(&ctx)),
            })
        })
        .collect()
}

/// Adds `rows` to `builder`. The numbers are running numbers excluding separators.
fn append_entries(mut builder: MenuBuilder, rows: Vec<Entry>) -> MenuBuilder {
    let mut number = 0;
    for entry in rows {
        match entry {
            Entry::Separator => builder = builder.add_separator(),
            Entry::Item {
                id,
                label_key,
                checked,
            } => {
                let label = numbered_label(number, &crate::infrastructure::i18n::tr(label_key));
                builder = builder.add_check_item(id, &label, checked, true);
                number += 1;
            }
        }
    }
    builder
}

/// Opens the grouping popup. The chosen item is posted as `WM_COMMAND`.
///
/// # Safety
///
/// Call it from the UI thread. `window` is the main window, and `GWLP_USERDATA` must hold a valid
/// `WindowState` (or null).
pub unsafe fn open(window: HWND) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let group_role = ViewSettingsController::current_group_role(state);
                let Some(builder) = build_menu(state, group_role) else {
                    log::warn!("could not build the grouping popup");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor))
            },
            |_state, cmd, ()| move || popup_host::forward_as_command(window, cmd),
        );
    }
}

fn build_menu(state: &WindowState, group_role: Option<SortRole>) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));
    Some(append_entries(builder, entries(group_role)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::item_metadata::MetadataField;

    fn items(rows: &[Entry]) -> Vec<(usize, bool)> {
        rows.iter()
            .filter_map(|e| match e {
                Entry::Item { id, checked, .. } => Some((*id, *checked)),
                Entry::Separator => None,
            })
            .collect()
    }

    fn checked_ids(role: Option<SortRole>) -> Vec<usize> {
        items(&entries(role))
            .into_iter()
            .filter(|(_, c)| *c)
            .map(|(id, _)| id)
            .collect()
    }

    /// Only the item of the current criterion gets a check, and with `None` only "No Grouping"
    /// does.
    ///
    /// Fails when: it was decided by a separate comparison without going through the predicate
    /// (disagreeing with the menu / palette) / `None` was treated as "no criterion = none gets a
    /// check".
    #[test]
    fn entries_check_the_current_group_role() {
        assert_eq!(
            checked_ids(Some(SortRole::Metadata(MetadataField::Artist))),
            vec![menu::IDM_VIEW_GROUP_ARTIST]
        );
        assert_eq!(
            checked_ids(Some(SortRole::Size)),
            vec![menu::IDM_VIEW_GROUP_SIZE]
        );
        assert_eq!(checked_ids(None), vec![menu::IDM_VIEW_GROUP_NONE]);
    }

    /// Role → grouping command id. **The `match` is exhaustive, so adding a `SortRole` or a
    /// metadata field makes this a compile error** (to prevent forgetting to put it in the
    /// popup).
    fn group_command_for(role: SortRole) -> usize {
        match role {
            SortRole::Name => menu::IDM_VIEW_GROUP_NAME,
            SortRole::Type => menu::IDM_VIEW_GROUP_TYPE,
            SortRole::ModifiedTime => menu::IDM_VIEW_GROUP_MODIFIED,
            SortRole::CreatedTime => menu::IDM_VIEW_GROUP_CREATED,
            SortRole::Size => menu::IDM_VIEW_GROUP_SIZE,
            SortRole::Metadata(MetadataField::DateTaken) => menu::IDM_VIEW_GROUP_DATE_TAKEN,
            SortRole::Metadata(MetadataField::Dimensions) => menu::IDM_VIEW_GROUP_DIMENSIONS,
            SortRole::Metadata(MetadataField::Title) => menu::IDM_VIEW_GROUP_TITLE,
            SortRole::Metadata(MetadataField::Artist) => menu::IDM_VIEW_GROUP_ARTIST,
            SortRole::Metadata(MetadataField::Album) => menu::IDM_VIEW_GROUP_ALBUM,
            SortRole::Metadata(MetadataField::PageCount) => menu::IDM_VIEW_GROUP_PAGES,
        }
    }

    /// Every `SortRole` (the 6 metadata items included) and "No Grouping" must be in the popup
    /// exactly once each.
    ///
    /// Fails when: a role was added but forgotten in `LAYOUT` / the same item was listed twice.
    #[test]
    fn every_sort_role_has_an_entry_in_the_group_popup() {
        let listed: Vec<usize> = items(&entries(None))
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let roles = [
            SortRole::Name,
            SortRole::Type,
            SortRole::ModifiedTime,
            SortRole::CreatedTime,
            SortRole::Size,
        ]
        .into_iter()
        .chain(MetadataField::ALL.into_iter().map(SortRole::Metadata));
        let mut expected = vec![menu::IDM_VIEW_GROUP_NONE];
        for role in roles {
            let id = group_command_for(role);
            assert!(
                listed.contains(&id),
                "{role:?} is not in the grouping popup"
            );
            expected.push(id);
        }
        let mut sorted_listed = listed.clone();
        sorted_listed.sort_unstable();
        expected.sort_unstable();
        assert_eq!(sorted_listed, expected, "each item is listed exactly once");
    }
}
