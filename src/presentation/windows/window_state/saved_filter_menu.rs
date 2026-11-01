//! A popup that shows only the saved filters (#1451).
//!
//! The named conditions registered in `[[saved_filters]]` are chosen from a list of
//! `name — condition` and called on the spot (a popup of the same shape as [`mark_preset_menu`] /
//! [`filter_preset_menu`]). Registration is done in the "Filter > Presets" panel of the settings
//! dialog.
//!
//! # Difference from `filter_preset_menu`
//!
//! [`filter_preset_menu`] is the entrance for replacing the instant filter's input box, and lists
//! the saved filters in the lower section of the fixed table. This one is a separate popup that
//! shows **only the saved filters**, and what happens after choosing changes depending on the
//! caller ([`SavedFilterPurpose`]).
//!
//! # Division of the borrow into sections (#1725)
//!
//! The same 3 stages as [`filter_preset_menu`] / [`mark_preset_menu`] — before opening, the result
//! read by [`OmnibarController::resolve_saved_filters`] is carried by value
//! (`PopupRequest::with_data`), and the resolution of the choice is finished on the spot right
//! after closing.
//!
//! [`mark_preset_menu`]: super::mark_preset_menu
//! [`filter_preset_menu`]: super::filter_preset_menu
//! [`OmnibarController::resolve_saved_filters`]: super::OmnibarController::resolve_saved_filters

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::domain::config::SavedFilterConfig;
use crate::domain::named_presets::NamedPreset;
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use windows::Win32::Foundation::HWND;

/// The purpose per caller. Only how the choice is used afterwards differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavedFilterPurpose {
    /// Search with the chosen condition (`search-saved-filter`).
    Search,
    /// Copy / move only what matches the chosen condition (`copy-filtered` / `move-filtered`).
    Transfer {
        /// True for a move.
        is_move: bool,
    },
    /// Send only the files matching the chosen condition to the Recycle Bin (`delete-filtered`,
    /// #2240).
    Delete,
}

/// The maximum number of characters for one entry put on a label (characters are counted, not cut
/// by bytes. The same value as `mark_preset_menu`).
const MAX_LABEL_CHARS: usize = 64;

/// Opens the saved-filter popup (#1451).
///
/// # Safety
///
/// Call it from the UI thread. `window` is the main window, and `GWLP_USERDATA` must hold a valid
/// `WindowState` (or null).
pub unsafe fn open(window: HWND, purpose: SavedFilterPurpose) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let saved = super::OmnibarController::resolve_saved_filters(state);
                let Some(builder) = build_menu(state, &saved) else {
                    log::warn!("could not build the saved-filter popup");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor).with_data(saved))
            },
            move |state, cmd, saved: Vec<SavedFilterConfig>| {
                if let Some(preset) = chosen_preset(&saved, cmd) {
                    match purpose {
                        SavedFilterPurpose::Search => {
                            super::OmnibarController::search_with_query(
                                state,
                                window,
                                preset.query(),
                            );
                        }
                        SavedFilterPurpose::Transfer { is_move } => {
                            super::FileOperationController::handle_transfer_filtered(
                                state,
                                window,
                                is_move,
                                preset.query(),
                            );
                        }
                        SavedFilterPurpose::Delete => {
                            super::FileOperationController::handle_delete_filtered(
                                state,
                                window,
                                preset.query(),
                                preset.preset_name(),
                            );
                        }
                    }
                }
                // No purpose has cleanup that re-enters `wnd_proc` (a search is navigation, and a
                // transfer or deletion is a submission or a refusal notice, all of which finish on
                // the spot — the deletion's confirmation is opened by a post after the scan
                // completes).
                || {}
            },
        );
    }
}

/// The registration corresponding to the chosen id. **The index is meaningful only within the list
/// at the time of opening.**
fn chosen_preset(saved: &[SavedFilterConfig], cmd: usize) -> Option<&SavedFilterConfig> {
    let index = menu::saved_filter_cmd_index(cmd)?;
    saved.get(index)
}

/// Adds the candidates to the popup. With 0 items, one disabled row is shown (to tell that there is
/// nothing selectable).
fn build_menu(state: &WindowState, saved: &[SavedFilterConfig]) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    if saved.is_empty() {
        // The id of a disabled item is 0, the same as "nothing was chosen" (the same shape as
        // `mark_preset_menu`).
        builder = builder.add_disabled_item(0, &crate::fl!("saved-filter-menu-empty"));
        return Some(builder);
    }

    let (items, dropped) = menu_items(saved);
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

/// Builds from the candidates a sequence of (command id, label) and **the number dropped because
/// they did not fit in the band**.
fn menu_items(saved: &[SavedFilterConfig]) -> (Vec<(usize, String)>, usize) {
    let shown = saved.len().min(menu::SAVED_FILTER_CMD_CAPACITY);
    let items = saved[..shown]
        .iter()
        .enumerate()
        .map(|(index, preset)| {
            (
                menu::SAVED_FILTER_CMD_FIRST + index,
                numbered_label(index, &display_label(preset)),
            )
        })
        .collect();
    (items, saved.len() - shown)
}

/// Compresses the label of one entry (`name — condition`) to a length that fits
/// ([`MAX_LABEL_CHARS`]). The saved section of [`filter_preset_menu`] uses the same label.
pub(super) fn display_label(preset: &SavedFilterConfig) -> String {
    let label = format!("{} — {}", preset.preset_name(), preset.query());
    let chars: Vec<char> = label.chars().collect();
    if chars.len() <= MAX_LABEL_CHARS {
        return label;
    }
    let kept: String = chars[..MAX_LABEL_CHARS - 1].iter().collect();
    format!("{kept}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(name: &str, query: &str) -> SavedFilterConfig {
        SavedFilterConfig {
            name: Some(name.to_string()),
            query: Some(query.to_string()),
        }
    }

    /// With 0 items, build_menu adds only one disabled row (showing that nothing can be called).
    #[test]
    fn zero_presets_yield_no_selectable_ids() {
        let (items, dropped) = menu_items(&[]);
        assert!(items.is_empty());
        assert_eq!(dropped, 0);
    }

    /// N items are numbered consecutively from the head of the band, and the chosen id round-trips.
    #[test]
    fn presets_round_trip_from_the_start_of_the_band() {
        let list = vec![
            saved("大きい画像", "size:>=1MB"),
            saved("今日", "after:2026-09-22"),
        ];
        let (items, dropped) = menu_items(&list);
        assert_eq!(dropped, 0);
        assert_eq!(
            items,
            vec![
                (
                    menu::SAVED_FILTER_CMD_FIRST,
                    "&1 大きい画像 — size:>=1MB".to_string()
                ),
                (
                    menu::SAVED_FILTER_CMD_FIRST + 1,
                    "&2 今日 — after:2026-09-22".to_string()
                ),
            ]
        );
        assert_eq!(
            chosen_preset(&list, menu::SAVED_FILTER_CMD_FIRST).map(|p| p.preset_name()),
            Some("大きい画像")
        );
        assert_eq!(
            chosen_preset(&list, menu::SAVED_FILTER_CMD_FIRST + 1).map(|p| p.preset_name()),
            Some("今日")
        );
        // A position inside the band with no registration, and outside the band.
        assert!(chosen_preset(&list, menu::SAVED_FILTER_CMD_FIRST + 2).is_none());
        assert!(chosen_preset(&list, 0).is_none());
        assert!(chosen_preset(&list, menu::FILTER_PRESET_CMD_FIRST).is_none());
    }

    /// What does not fit in the band is dropped, and the dropped number is returned (no silent
    /// cutting).
    #[test]
    fn presets_beyond_the_band_are_reported_as_dropped() {
        let many: Vec<SavedFilterConfig> = (0..menu::SAVED_FILTER_CMD_CAPACITY + 3)
            .map(|i| saved(&format!("p{i}"), "*"))
            .collect();
        let (items, dropped) = menu_items(&many);
        assert_eq!(items.len(), menu::SAVED_FILTER_CMD_CAPACITY);
        assert_eq!(dropped, 3);
        assert_eq!(
            items.last().expect("the last").0,
            menu::SAVED_FILTER_CMD_LAST
        );
    }

    /// A long label is elided at the tail (by characters).
    #[test]
    fn a_long_label_is_truncated_at_a_character_boundary() {
        let long = saved(&"名".repeat(40), &"*".repeat(40));
        let label = display_label(&long);
        assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
        assert!(label.ends_with('…'));
        assert!(label.starts_with('名'));
    }

    /// A label that fits is not compressed.
    #[test]
    fn a_short_label_is_left_alone() {
        assert_eq!(display_label(&saved("a", "*.txt")), "a — *.txt");
    }
}
