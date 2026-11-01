//! A popup that shows only the saved tab sets (#1396).
//!
//! Pick a named tab layout registered in `tab_sets.toml` from the list of names and open or
//! delete it on the spot (a popup of the same type as
//! [`saved_filter_menu`](super::saved_filter_menu)). Registration is done from the tab's
//! right-click menu and from `tab-set-save` of the command palette.
//!
//! # The division of borrow sections (#1725)
//!
//! The same 3 stages as [`saved_filter_menu`](super::saved_filter_menu) — carry the list read
//! with `repo.load()` before opening by value (`PopupRequest::with_data`), and finish resolving
//! the selection on the spot right after closing.

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use super::tab_set_controller::{TabSetController, TabSetMode};
use crate::infrastructure::tab_set_repository::TabSet;
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use windows::Win32::Foundation::HWND;

/// The purpose per caller. Only what is done after choosing differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabSetPurpose {
    /// **Replace** with the chosen tab set (`tab-set-open`).
    Open,
    /// **Append** the chosen tab set (`tab-set-append`).
    Append,
    /// Delete the chosen tab set (`tab-set-delete`).
    Delete,
}

/// The maximum number of characters for one entry in the label (counted in characters, not cut at
/// bytes. The same value as `saved_filter_menu`).
const MAX_LABEL_CHARS: usize = 64;

/// Opens the tab set popup (#1396).
///
/// # Safety
///
/// Call this from the UI thread. `window` is the main window, and `GWLP_USERDATA` must hold a
/// valid `WindowState` (or null).
pub unsafe fn open(window: HWND, purpose: TabSetPurpose) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let sets = loaded_sets(state);
                let Some(builder) = build_menu(state, &sets) else {
                    log::warn!("could not build the tab set popup");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor).with_data(sets))
            },
            move |state, cmd, sets: Vec<TabSet>| {
                if let Some(set) = chosen(&sets, cmd) {
                    match purpose {
                        TabSetPurpose::Open => {
                            TabSetController::apply(state, window, set, TabSetMode::Replace);
                        }
                        TabSetPurpose::Append => {
                            TabSetController::apply(state, window, set, TabSetMode::Append);
                        }
                        TabSetPurpose::Delete => {
                            // The delete confirmation is posted (#1940) — this is in the middle
                            // of holding `&mut WindowState`, and the modal loop of the
                            // confirmation dialog would overlap with that borrow.
                            use crate::presentation::windows::main_window::app_message::{
                                AppMessage, ModalDialogKind, post_app_message,
                            };
                            post_app_message(
                                window,
                                AppMessage::ShowModalDialog(ModalDialogKind::TabSetDelete(
                                    set.name.clone(),
                                )),
                            );
                        }
                    }
                }
                || {}
            },
        );
    }
}

/// Reads the list of saved tab sets. Empty if there is no repository.
fn loaded_sets(state: &WindowState) -> Vec<TabSet> {
    state
        .services
        .tab_set_repository
        .as_ref()
        .map(|repo| repo.load().0)
        .unwrap_or_default()
}

/// The tab set corresponding to the chosen id. **The index has meaning only within the list at the
/// time it was opened.**
fn chosen(sets: &[TabSet], cmd: usize) -> Option<&TabSet> {
    let index = menu::tab_set_cmd_index(cmd)?;
    sets.get(index)
}

/// Adds the candidates to the popup. With 0 entries it shows one disabled row (to tell that there
/// is nothing to choose).
fn build_menu(state: &WindowState, sets: &[TabSet]) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    if sets.is_empty() {
        // The id of the disabled item is 0, the same as "nothing was chosen" (the same type as
        // `saved_filter_menu`).
        builder = builder.add_disabled_item(0, &crate::fl!("tab-set-menu-empty"));
        return Some(builder);
    }

    let (items, dropped) = menu_items(sets);
    for (id, label) in &items {
        builder = builder.add_item(*id, label);
    }
    if dropped > 0 {
        builder = builder
            .add_separator()
            .add_disabled_item(0, &crate::fl!("mark-preset-truncated", count = dropped));
    }
    Some(builder)
}

/// Builds from the candidates the sequence of (command id, label) and **the number dropped because
/// they did not fit in the band**.
fn menu_items(sets: &[TabSet]) -> (Vec<(usize, String)>, usize) {
    let shown = sets.len().min(menu::TAB_SET_CMD_CAPACITY);
    let items = sets[..shown]
        .iter()
        .enumerate()
        .map(|(index, set)| {
            (
                menu::TAB_SET_CMD_BASE + index,
                numbered_label(index, &display_label(set)),
            )
        })
        .collect();
    (items, sets.len() - shown)
}

/// Shortens the label of one entry (the name of the tab set) to a length that fits
/// ([`MAX_LABEL_CHARS`]).
fn display_label(set: &TabSet) -> String {
    let chars: Vec<char> = set.name.chars().collect();
    if chars.len() <= MAX_LABEL_CHARS {
        return set.name.clone();
    }
    let kept: String = chars[..MAX_LABEL_CHARS - 1].iter().collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(name: &str) -> TabSet {
        TabSet {
            name: name.to_string(),
            dual: false,
            active_pane: 0,
            panes: vec![],
        }
    }

    /// With 0 entries, build_menu adds only one disabled row (showing that nothing can be called).
    #[test]
    fn zero_sets_yield_no_selectable_ids() {
        let (items, dropped) = menu_items(&[]);
        assert!(items.is_empty());
        assert_eq!(dropped, 0);
    }

    /// N entries are numbered consecutively from the start of the band, and the chosen id
    /// round-trips.
    #[test]
    fn sets_round_trip_from_the_start_of_the_band() {
        let list = vec![set("作業用"), set("調査")];
        let (items, dropped) = menu_items(&list);
        assert_eq!(dropped, 0);
        assert_eq!(
            items,
            vec![
                (menu::TAB_SET_CMD_BASE, "&1 作業用".to_string()),
                (menu::TAB_SET_CMD_BASE + 1, "&2 調査".to_string()),
            ]
        );
        assert_eq!(
            chosen(&list, menu::TAB_SET_CMD_BASE).map(|s| s.name.as_str()),
            Some("作業用")
        );
        assert_eq!(
            chosen(&list, menu::TAB_SET_CMD_BASE + 1).map(|s| s.name.as_str()),
            Some("調査")
        );
        // A position inside the band with no registration, and positions outside the band.
        assert!(chosen(&list, menu::TAB_SET_CMD_BASE + 2).is_none());
        assert!(chosen(&list, 0).is_none());
        assert!(chosen(&list, menu::SAVED_FILTER_CMD_FIRST).is_none());
    }

    /// The entries that do not fit in the band are dropped, and the dropped count is returned (they
    /// are not silently cut).
    #[test]
    fn sets_beyond_the_band_are_reported_as_dropped() {
        let many: Vec<TabSet> = (0..menu::TAB_SET_CMD_CAPACITY + 3)
            .map(|i| set(&format!("s{i}")))
            .collect();
        let (items, dropped) = menu_items(&many);
        assert_eq!(items.len(), menu::TAB_SET_CMD_CAPACITY);
        assert_eq!(dropped, 3);
        assert_eq!(items.last().expect("last").0, menu::TAB_SET_CMD_LAST);
    }

    /// A long name is truncated at the end (in units of characters).
    #[test]
    fn a_long_label_is_truncated_at_a_character_boundary() {
        let long = set(&"名".repeat(80));
        let label = display_label(&long);
        assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
        assert!(label.ends_with('…'));
        assert!(label.starts_with('名'));
    }
}
