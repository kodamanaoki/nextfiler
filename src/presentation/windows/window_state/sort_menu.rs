//! A popup for choosing the sort criterion and the direction (#1480).
//!
//! Opened from "Sort By" in the View menu (`IDM_VIEW_SORT_MENU`) and from `sort-menu` in the
//! command palette. It lines up the 5 criteria (name, size, modified time, created time, type) and
//! the 2 directions, with a check on the current order. Laying the candidates flat on the menu bar
//! would stretch the View menu, so, like the character-encoding choice (#1361), they are put in a
//! popup that opens on choosing. The 6 criteria of the metadata (#1385) (date taken, image
//! dimensions, title, artist, album, page count) go into the submenu "Metadata" (#2571), because
//! laid flat the `&1` to `&9` of the numbered labels (`numbered_label`) would run short. At the
//! end comes the multi-level sort (#1462) submenu "Then Sort By" (the 5 criteria of the secondary
//! key + the metadata submenu + a separator + clear). The criteria included in the secondary key
//! get a check.
//!
//! # The chosen item merges into the existing dispatch
//!
//! Sorting is not applied here. The chosen command id is posted as `WM_COMMAND` through
//! [`popup_host::forward_as_command`] and flows into the `IDM_VIEW_SORT_*` arm of
//! `command_handler/view.rs` (→ `ViewSettingsController::request_sort`, shared with the column
//! header), the same as the menu bar, the palette and `[keybindings]`. The choice is made so as not
//! to add a route.
//!
//! # Division of the borrow into sections (#1725)
//!
//! It is opened by the command's posting target (`AppMessage::ShowPopupMenu`), and
//! [`popup_host::with_state`] divides the borrow across the menu's modal loop into "before
//! opening / during the menu / after closing". The menu is assembled in the before-opening section
//! by reading the current sort by value, and the after-closing section only posts.

use super::popup_host::{self, PopupRequest};
use super::{ViewSettingsController, WindowState};
use crate::application::item_model::SortSpec;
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
        /// The command id to post (`IDM_VIEW_SORT_*`).
        id: usize,
        /// The i18n key of the label (the command registry's `name_key`).
        label_key: &'static str,
        /// Whether the current order is this item.
        checked: bool,
    },
    /// A separator line.
    Separator,
    /// A submenu ("Metadata" of #2571, "Then Sort By" of #1462). The numbers of the rows inside are
    /// restarted from 1.
    Submenu {
        /// The i18n key of the heading.
        label_key: &'static str,
        entries: Vec<Entry>,
    },
}

/// One element of the layout table.
enum Slot {
    /// An item of a command id (`IDM_VIEW_SORT_*`).
    Item(usize),
    /// A separator line.
    Separator,
    /// A submenu (the i18n key of the heading, the layout inside).
    Submenu(&'static str, &'static [Slot]),
}

/// The metadata criteria (in the order of `MetadataField::ALL` = the column order).
const METADATA_LAYOUT: [Slot; 6] = [
    Slot::Item(menu::IDM_VIEW_SORT_DATE_TAKEN),
    Slot::Item(menu::IDM_VIEW_SORT_DIMENSIONS),
    Slot::Item(menu::IDM_VIEW_SORT_TITLE),
    Slot::Item(menu::IDM_VIEW_SORT_ARTIST),
    Slot::Item(menu::IDM_VIEW_SORT_ALBUM),
    Slot::Item(menu::IDM_VIEW_SORT_PAGES),
];

/// The metadata secondary keys (in the order of `MetadataField::ALL`).
const THEN_METADATA_LAYOUT: [Slot; 6] = [
    Slot::Item(menu::IDM_VIEW_SORT_THEN_DATE_TAKEN),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_DIMENSIONS),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_TITLE),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_ARTIST),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_ALBUM),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_PAGES),
];

/// The layout order (5 criteria → the metadata submenu → a separator → the directions).
const LAYOUT: [Slot; 9] = [
    Slot::Item(menu::IDM_VIEW_SORT_NAME),
    Slot::Item(menu::IDM_VIEW_SORT_SIZE),
    Slot::Item(menu::IDM_VIEW_SORT_MODIFIED),
    Slot::Item(menu::IDM_VIEW_SORT_CREATED),
    Slot::Item(menu::IDM_VIEW_SORT_TYPE),
    Slot::Submenu("sort-menu-metadata", &METADATA_LAYOUT),
    Slot::Separator,
    Slot::Item(menu::IDM_VIEW_SORT_ASCENDING),
    Slot::Item(menu::IDM_VIEW_SORT_DESCENDING),
];

/// The layout of the secondary-key submenu (5 criteria → the metadata submenu → a separator →
/// clear).
const THEN_LAYOUT: [Slot; 8] = [
    Slot::Item(menu::IDM_VIEW_SORT_THEN_NAME),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_SIZE),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_MODIFIED),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_CREATED),
    Slot::Item(menu::IDM_VIEW_SORT_THEN_TYPE),
    Slot::Submenu("sort-menu-metadata", &THEN_METADATA_LAYOUT),
    Slot::Separator,
    Slot::Item(menu::IDM_VIEW_SORT_CLEAR_SECONDARY),
];

/// Expands `layout` into rows whose checks are decided by the command registry's `checked`
/// predicate against `ctx`. Submenus are expanded recursively.
fn layout_entries(layout: &[Slot], ctx: &CommandContext) -> Vec<Entry> {
    layout
        .iter()
        .filter_map(|slot| match slot {
            Slot::Separator => Some(Entry::Separator),
            Slot::Item(id) => {
                let command = command_registry::by_id(*id)?;
                Some(Entry::Item {
                    id: *id,
                    label_key: command.name_key,
                    checked: command.checked.is_some_and(|f| f(ctx)),
                })
            }
            Slot::Submenu(label_key, inner) => Some(Entry::Submenu {
                label_key,
                entries: layout_entries(inner, ctx),
            }),
        })
        .collect()
}

/// Builds the popup's rows from the current sort (`None` is an uninitialized view).
///
/// The checks are decided by calling the command registry's `checked` predicate as it is, so that
/// they do not disagree with the menu / palette display (the comparison rule is not held in two
/// places).
fn entries(sort: Option<SortSpec>) -> Vec<Entry> {
    let ctx = CommandContext {
        sort,
        ..Default::default()
    };
    let mut rows = layout_entries(&LAYOUT, &ctx);
    // The multi-level sort (#1462). After the criteria and directions, a separator is put in and
    // the submenu is placed.
    rows.push(Entry::Separator);
    rows.push(Entry::Submenu {
        label_key: "sort-menu-then",
        entries: layout_entries(&THEN_LAYOUT, &ctx),
    });
    rows
}

/// Adds `rows` to `builder`. The numbers are running numbers excluding separators, and inside a
/// submenu they restart from 1. A submenu's look uses the parent's style
/// (`MenuBuilder::add_submenu`).
fn append_entries(mut builder: MenuBuilder, rows: Vec<Entry>) -> Option<MenuBuilder> {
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
            Entry::Submenu { label_key, entries } => {
                let label = numbered_label(number, &crate::infrastructure::i18n::tr(label_key));
                let sub = append_entries(MenuBuilder::new_popup().ok()?, entries)?;
                builder = builder.add_submenu(sub, &label);
                number += 1;
            }
        }
    }
    Some(builder)
}

/// Opens the sort popup. The chosen item is posted as `WM_COMMAND`.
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
                let sort = ViewSettingsController::current_sort(state);
                let Some(builder) = build_menu(state, sort) else {
                    log::warn!("could not build the sort popup");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor))
            },
            |_state, cmd, ()| move || popup_host::forward_as_command(window, cmd),
        );
    }
}

/// Adds the rows to the popup. The numbers are running numbers excluding separators.
fn build_menu(state: &WindowState, sort: Option<SortSpec>) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));
    append_entries(builder, entries(sort))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::SortRole;

    use crate::domain::item_metadata::MetadataField;

    const ALL_ROLES: [SortRole; 11] = [
        SortRole::Name,
        SortRole::Size,
        SortRole::ModifiedTime,
        SortRole::CreatedTime,
        SortRole::Type,
        SortRole::Metadata(MetadataField::DateTaken),
        SortRole::Metadata(MetadataField::Dimensions),
        SortRole::Metadata(MetadataField::Title),
        SortRole::Metadata(MetadataField::Artist),
        SortRole::Metadata(MetadataField::Album),
        SortRole::Metadata(MetadataField::PageCount),
    ];

    /// Only the direct items (the inside of submenus is not looked at).
    fn top_items(entries: &[Entry]) -> Vec<(usize, bool)> {
        entries
            .iter()
            .filter_map(|e| match e {
                Entry::Item { id, checked, .. } => Some((*id, *checked)),
                Entry::Separator | Entry::Submenu { .. } => None,
            })
            .collect()
    }

    /// All the items, collected recursively including the inside of submenus.
    fn items(entries: &[Entry]) -> Vec<(usize, bool)> {
        entries
            .iter()
            .flat_map(|e| match e {
                Entry::Item { id, checked, .. } => vec![(*id, *checked)],
                Entry::Separator => Vec::new(),
                Entry::Submenu { entries, .. } => items(entries),
            })
            .collect()
    }

    /// The submenu directly under `entries` (looked up by the heading key).
    fn submenu_of(entries: &[Entry], key: &str) -> Vec<Entry> {
        entries
            .iter()
            .find_map(|e| match e {
                Entry::Submenu { label_key, entries } if *label_key == key => Some(entries.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("the submenu {key} exists"))
    }

    /// With (size, descending), only "Size" and "Descending" get a check.
    #[test]
    fn entries_check_the_current_role_and_direction() {
        let checked: Vec<usize> = items(&entries(Some(SortSpec::single(SortRole::Size, true))))
            .into_iter()
            .filter(|(_, c)| *c)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            checked,
            vec![menu::IDM_VIEW_SORT_SIZE, menu::IDM_VIEW_SORT_DESCENDING]
        );
    }

    /// With an uninitialized view (`None`), no item gets a check.
    #[test]
    fn entries_are_unchecked_without_a_view() {
        assert!(items(&entries(None)).iter().all(|(_, checked)| !*checked));
    }

    /// Over all criteria × directions, the checks match the registry's `checked` predicates (the
    /// menu / palette display).
    #[test]
    fn entries_match_the_registry_check_predicates() {
        for role in ALL_ROLES {
            for descending in [false, true] {
                let sort = Some(SortSpec::single(role, descending));
                let ctx = CommandContext {
                    sort,
                    ..Default::default()
                };
                for (id, checked) in items(&entries(sort)) {
                    if id == menu::IDM_VIEW_SORT_CLEAR_SECONDARY {
                        // Clear is a verb and has no check state.
                        continue;
                    }
                    let predicate = command_registry::by_id(id)
                        .and_then(|c| c.checked)
                        .expect("a sort item has a checked predicate");
                    assert_eq!(
                        checked,
                        predicate(&ctx),
                        "{role:?} descending={descending} id={id}"
                    );
                }
            }
        }
    }

    /// The 13 radio items on the top side (including those inside the metadata submenu; the
    /// secondary-key submenu is excluded) are listed exactly once each, and separators go between
    /// the metadata and the directions, and between the directions and the submenu.
    #[test]
    fn entries_list_every_sort_radio_once() {
        let listed = entries(None);
        let mut top = top_items(&listed);
        top.extend(items(&submenu_of(&listed, "sort-menu-metadata")));
        let mut ids: Vec<usize> = top.into_iter().map(|(id, _)| id).collect();
        ids.sort_unstable();
        let mut expected = vec![
            menu::IDM_VIEW_SORT_DATE_TAKEN,
            menu::IDM_VIEW_SORT_DIMENSIONS,
            menu::IDM_VIEW_SORT_TITLE,
            menu::IDM_VIEW_SORT_ARTIST,
            menu::IDM_VIEW_SORT_ALBUM,
            menu::IDM_VIEW_SORT_PAGES,
            menu::IDM_VIEW_SORT_NAME,
            menu::IDM_VIEW_SORT_SIZE,
            menu::IDM_VIEW_SORT_MODIFIED,
            menu::IDM_VIEW_SORT_CREATED,
            menu::IDM_VIEW_SORT_TYPE,
            menu::IDM_VIEW_SORT_ASCENDING,
            menu::IDM_VIEW_SORT_DESCENDING,
        ];
        expected.sort_unstable();
        assert_eq!(ids, expected);
        assert_eq!(
            listed.iter().filter(|e| **e == Entry::Separator).count(),
            2,
            "between the metadata and the directions, and between the directions and the submenu"
        );
    }

    /// The metadata submenu lists the 6 fields in column order (`MetadataField::ALL`).
    #[test]
    fn metadata_submenu_lists_six_fields_in_column_order() {
        let ids: Vec<usize> = top_items(&submenu_of(&entries(None), "sort-menu-metadata"))
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let expected: Vec<usize> = MetadataField::ALL
            .iter()
            .map(|f| match f {
                MetadataField::DateTaken => menu::IDM_VIEW_SORT_DATE_TAKEN,
                MetadataField::Dimensions => menu::IDM_VIEW_SORT_DIMENSIONS,
                MetadataField::Title => menu::IDM_VIEW_SORT_TITLE,
                MetadataField::Artist => menu::IDM_VIEW_SORT_ARTIST,
                MetadataField::Album => menu::IDM_VIEW_SORT_ALBUM,
                MetadataField::PageCount => menu::IDM_VIEW_SORT_PAGES,
            })
            .collect();
        assert_eq!(ids, expected);
    }

    /// The top level's numbered rows (items and submenus) are 9 or fewer. From the 10th row on,
    /// `numbered_label` attaches no number, so they could no longer be chosen from the keyboard.
    #[test]
    fn top_level_numbered_rows_fit_in_nine() {
        let numbered = entries(None)
            .iter()
            .filter(|e| !matches!(e, Entry::Separator))
            .count();
        assert!(numbered <= 9, "there are {numbered} numbered rows");
    }

    /// The rows of the "Then Sort By" submenu (fails if they cannot be taken out).
    fn then_rows(sort: Option<SortSpec>) -> Vec<Entry> {
        submenu_of(&entries(sort), "sort-menu-then")
    }

    /// The submenu goes in the order 5 criteria → the metadata submenu (6 items) → a separator →
    /// clear, and only two submenus, "Metadata" and "Then Sort By", appear on the top side.
    #[test]
    fn then_submenu_lists_five_roles_separator_and_clear() {
        let rows = then_rows(None);
        let ids: Vec<Option<usize>> = rows
            .iter()
            .filter(|e| !matches!(e, Entry::Submenu { .. }))
            .map(|e| match e {
                Entry::Item { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        let then_meta: Vec<usize> = items(&submenu_of(&rows, "sort-menu-metadata"))
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            then_meta,
            vec![
                menu::IDM_VIEW_SORT_THEN_DATE_TAKEN,
                menu::IDM_VIEW_SORT_THEN_DIMENSIONS,
                menu::IDM_VIEW_SORT_THEN_TITLE,
                menu::IDM_VIEW_SORT_THEN_ARTIST,
                menu::IDM_VIEW_SORT_THEN_ALBUM,
                menu::IDM_VIEW_SORT_THEN_PAGES,
            ]
        );
        assert!(
            matches!(rows.get(5), Some(Entry::Submenu { .. })),
            "the metadata submenu follows the 5 criteria"
        );
        assert_eq!(
            ids,
            vec![
                Some(menu::IDM_VIEW_SORT_THEN_NAME),
                Some(menu::IDM_VIEW_SORT_THEN_SIZE),
                Some(menu::IDM_VIEW_SORT_THEN_MODIFIED),
                Some(menu::IDM_VIEW_SORT_THEN_CREATED),
                Some(menu::IDM_VIEW_SORT_THEN_TYPE),
                None,
                Some(menu::IDM_VIEW_SORT_CLEAR_SECONDARY),
            ]
        );
        let submenus = entries(None)
            .iter()
            .filter(|e| matches!(e, Entry::Submenu { .. }))
            .count();
        assert_eq!(submenus, 2, "Metadata and Then Sort By");
    }

    /// Only the criteria included in the secondary key are checked, and the primary key's
    /// criterion and the checks of the existing 7 items do not change.
    #[test]
    fn then_submenu_checks_only_secondary_roles() {
        let spec = SortSpec::single(SortRole::Type, true)
            .toggled_secondary(SortRole::Size)
            .toggled_secondary(SortRole::ModifiedTime);
        let checked: Vec<usize> = items(&then_rows(Some(spec)))
            .into_iter()
            .filter(|(_, c)| *c)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            checked,
            vec![
                menu::IDM_VIEW_SORT_THEN_SIZE,
                menu::IDM_VIEW_SORT_THEN_MODIFIED
            ],
            "the primary key (type) does not appear in the secondary-key checks"
        );
        let top: Vec<usize> = top_items(&entries(Some(spec)))
            .into_iter()
            .filter(|(_, c)| *c)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            top,
            vec![menu::IDM_VIEW_SORT_TYPE, menu::IDM_VIEW_SORT_DESCENDING],
            "the checks of the existing 7 items are decided by the primary key alone"
        );
    }

    /// When the secondary key is metadata, the check appears inside the metadata submenu.
    #[test]
    fn then_submenu_checks_metadata_secondary_inside_its_submenu() {
        let spec = SortSpec::single(SortRole::Name, false)
            .toggled_secondary(SortRole::Metadata(MetadataField::Artist));
        let rows = then_rows(Some(spec));
        assert!(
            top_items(&rows).iter().all(|(_, c)| !*c),
            "the 5 basic criteria directly under get no check"
        );
        let checked: Vec<usize> = items(&submenu_of(&rows, "sort-menu-metadata"))
            .into_iter()
            .filter(|(_, c)| *c)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(checked, vec![menu::IDM_VIEW_SORT_THEN_ARTIST]);
    }
}
