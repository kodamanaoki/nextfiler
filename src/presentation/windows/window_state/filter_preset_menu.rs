//! A popup for choosing a preset of the instant filter (#1356).
//!
//! Choosing a **built-in fixed condition** such as "Modified today", "Modified this week (from
//! Monday)", "Modified this month" or "1 MB or larger" from the list appends the corresponding
//! token (`after:2026-09-22 before:2026-09-23` / `size:>=1MB`) to the filter input box (it
//! corresponds to As/R's date and size preset menus; survey #1332). It is only a shortcut for a
//! grammar that can be typed by keystrokes, so after choosing, the input box keeps **the same
//! string as if it had been typed**, and one can go on adding or deleting by hand.
//!
//! # Why it is not an Omnibar dropdown
//!
//! The same two reasons as [`mark_preset_menu`](super::mark_preset_menu) — the key handling of
//! filter mode swallows `F4` / `↑` / `↓` (#644), so it cannot be chosen from the keyboard, and
//! the COMBOBOX copies the text of the chosen row into the edit box by itself, so a heading such
//! as "Modified today" turns into a match term. The popup has neither constraint.
//!
//! # Dates are resolved at the time of opening
//!
//! "Modified today" is appended as an **absolute date** (`after:YYYY-MM-DD before:YYYY-MM-DD`). A
//! relative-date token (`after:7d` etc.) would first need the semantics for the search URL, the
//! tab name and the saved condition (#1451 / #1455) to be decided, and the grammar is not
//! extended for the convenience of this popup. For a one-off narrowing, the date of the moment of
//! choosing is enough. "Modified this week (from Monday)" **starts on Monday** (the ISO week).
//!
//! # No `attr:hidden` preset
//!
//! Hidden items are dropped **before they are listed** when "Show Hidden Files" (#835) is OFF
//! (`VisibilityFilter` of `StreamingSink`). The default is OFF, so appending `attr:hidden` from a
//! preset would always give 0 results in the default state and make users misread it as "there
//! are no hidden files". Turning the toggle ON behind the scenes has the side effect of rewriting
//! the per-folder setting (`ViewProperties.show_hidden`), which is too heavy for a narrowing
//! operation to carry. `attr:hidden` itself can be typed (it works if the display is ON).
//!
//! # Saved filters (#1451) are the lower section of the same popup
//!
//! Below the fixed table, the user-defined conditions registered in `[[saved_filters]]` follow,
//! under headings of "name — condition" (aligned with the label style of [`mark_preset_menu`]).
//! The band ([`menu::FILTER_PRESET_CMD_FIRST`]) is assigned straight through the fixed table and
//! the saved section, and [`PresetChoice`] resolves the choice. The call is
//! [`OmnibarController::replace_filter_query`], which, unlike
//! [`OmnibarController::append_filter_token`], **replaces the input box** — the name of a saved
//! filter refers to the whole condition, so simply appending it to the remaining match terms
//! would make the name and the content disagree.
//!
//! # Division of the borrow into sections (#1725)
//!
//! It is opened by the command's posting target ([`AppMessage::ShowPopupMenu`]), and
//! [`popup_host::with_state`] divides the borrow across the menu's modal loop into "before
//! opening / during the menu / after closing". The fixed table has nothing to carry by value, but
//! the number and content of saved filters depend on the settings, so the result read by
//! [`OmnibarController::resolve_saved_filters`] is carried by value (`PopupRequest::with_data`).
//!
//! [`AppMessage::ShowPopupMenu`]: crate::presentation::windows::main_window::app_message::AppMessage::ShowPopupMenu
//! [`OmnibarController::replace_filter_query`]: super::OmnibarController::replace_filter_query
//! [`OmnibarController::append_filter_token`]: super::OmnibarController::append_filter_token
//! [`OmnibarController::resolve_saved_filters`]: super::OmnibarController::resolve_saved_filters
//! [`mark_preset_menu`]: super::mark_preset_menu

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::domain::config::SavedFilterConfig;
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use chrono::{Datelike, NaiveDate};
use windows::Win32::Foundation::HWND;

/// The built-in presets. **This order is the popup's order**, and the index in the band
/// ([`menu::FILTER_PRESET_CMD_FIRST`]) follows this order too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterPreset {
    /// Items modified today (`after:<today> before:<tomorrow>`).
    Today,
    /// Items modified this week, starting Monday (`after:<this Monday> before:<next Monday>`).
    ThisWeek,
    /// Items modified this month (`after:<1st of this month> before:<1st of next month>`).
    ThisMonth,
    /// 1 MB or larger (`size:>=1MB`).
    AtLeast1Mb,
    /// 10 MB or larger (`size:>=10MB`).
    AtLeast10Mb,
    /// 100 MB or larger (`size:>=100MB`).
    AtLeast100Mb,
}

impl FilterPreset {
    /// All of them, in display order.
    pub const ALL: [FilterPreset; 6] = [
        Self::Today,
        Self::ThisWeek,
        Self::ThisMonth,
        Self::AtLeast1Mb,
        Self::AtLeast10Mb,
        Self::AtLeast100Mb,
    ];

    /// The i18n key of the popup's row label.
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Today => "filter-preset-today",
            Self::ThisWeek => "filter-preset-this-week",
            Self::ThisMonth => "filter-preset-this-month",
            Self::AtLeast1Mb => "filter-preset-min-1mb",
            Self::AtLeast10Mb => "filter-preset-min-10mb",
            Self::AtLeast100Mb => "filter-preset-min-100mb",
        }
    }

    /// The token appended to the input box. The date kinds are resolved to absolute dates relative
    /// to `today`.
    ///
    /// A date is appended as **a pair of `after:` and `before:`** (the half-open interval
    /// `[start, end)`). With the start alone, "Modified today" would also match future
    /// modification times (clock skew, items extracted from an archive), which disagrees with the
    /// label (PR#2215 review). The end is the next day for "Modified today", the next Monday for
    /// "Modified this week", and the 1st of the next month for "Modified this month"; `before:`
    /// takes what is earlier than 00:00 of that day, so the edge fits exactly.
    pub fn token(self, today: NaiveDate) -> String {
        use crate::domain::virtual_path::format_date;
        let range = |start: NaiveDate, end: NaiveDate| {
            format!("after:{} before:{}", format_date(start), format_date(end))
        };
        match self {
            Self::Today => range(today, today + chrono::Days::new(1)),
            Self::ThisWeek => {
                let monday =
                    today - chrono::Days::new(u64::from(today.weekday().num_days_from_monday()));
                range(monday, monday + chrono::Days::new(7))
            }
            Self::ThisMonth => {
                // The 1st always exists, so `with_day(1)` does not fail. The 1st of the next month
                // carries the year only for December.
                let first = today.with_day(1).unwrap_or(today);
                let next_first = if first.month() == 12 {
                    first
                        .with_year(first.year() + 1)
                        .and_then(|d| d.with_month(1))
                } else {
                    first.with_month(first.month() + 1)
                }
                .unwrap_or(first);
                range(first, next_first)
            }
            Self::AtLeast1Mb => "size:>=1MB".to_string(),
            Self::AtLeast10Mb => "size:>=10MB".to_string(),
            Self::AtLeast100Mb => "size:>=100MB".to_string(),
        }
    }

    /// The command id within the band.
    fn cmd_id(self) -> usize {
        let index = Self::ALL
            .iter()
            .position(|p| *p == self)
            .expect("it is listed in ALL");
        menu::FILTER_PRESET_CMD_FIRST + index
    }

    /// Looks the chosen command id back up as a preset. Outside the band (0 = nothing selected /
    /// another command), and a position inside the band that is not in the table, give `None`.
    pub fn from_cmd(cmd: usize) -> Option<Self> {
        let index = menu::filter_preset_cmd_index(cmd)?;
        Self::ALL.get(index).copied()
    }
}

/// The resolution result of the chosen command id. It distinguishes the fixed table
/// ([`FilterPreset`]) from the saved-filter section (an index into the `saved` array).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PresetChoice {
    /// A built-in fixed preset.
    Builtin(FilterPreset),
    /// The index of the saved-filter section (meaningful only within the list at the time
    /// `resolve_choice` was called).
    Saved(usize),
}

/// The total capacity of the band (fixed table + saved section).
const CMD_CAPACITY: usize = menu::FILTER_PRESET_CMD_LAST - menu::FILTER_PRESET_CMD_FIRST + 1;

/// The maximum number that can be placed in the saved-filter section (what remains after the
/// fixed table's share).
const SAVED_SLOT_CAPACITY: usize = CMD_CAPACITY - FilterPreset::ALL.len();

/// Resolves the chosen command id into a [`PresetChoice`]. `saved_len` is the number of saved
/// filters read at the time of opening — an index that does not fit in the band (`saved_len` or
/// more) gives `None`. Outside the band (0 = nothing selected / another command) also gives
/// `None`.
fn resolve_choice(cmd: usize, saved_len: usize) -> Option<PresetChoice> {
    let index = menu::filter_preset_cmd_index(cmd)?;
    if let Some(preset) = FilterPreset::ALL.get(index) {
        return Some(PresetChoice::Builtin(*preset));
    }
    let saved_index = index - FilterPreset::ALL.len();
    let shown = saved_len.min(SAVED_SLOT_CAPACITY);
    (saved_index < shown).then_some(PresetChoice::Saved(saved_index))
}

/// Opens the preset popup and appends the chosen token to the filter input box (#1356 / #1451).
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
                let saved = super::OmnibarController::resolve_saved_filters(state);
                let Some(builder) = build_menu(state, &saved) else {
                    log::warn!("could not build the instant filter preset popup");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor).with_data(saved))
            },
            |state, cmd, saved: Vec<SavedFilterConfig>| {
                match resolve_choice(cmd, saved.len()) {
                    Some(PresetChoice::Builtin(preset)) => {
                        let token = preset.token(chrono::Local::now().date_naive());
                        super::OmnibarController::append_filter_token(state, window, &token);
                    }
                    Some(PresetChoice::Saved(index)) => {
                        if let Some(preset) = saved.get(index) {
                            super::OmnibarController::replace_filter_query(
                                state,
                                window,
                                preset.query(),
                            );
                        }
                    }
                    None => {}
                }
                // The re-entry where the `SetFocus` of `activate` synchronously returns
                // `CBN_SETFOCUS` is the same as in the `/` key's route, and that handler only
                // reads the mode. Applying the narrowing itself is a model rebuild and a redraw,
                // and nothing is left to defer.
                || {}
            },
        );
    }
}

/// Adds the candidates to the popup. After the fixed table, if there is at least one, a separator
/// is put in and the saved filters follow.
fn build_menu(state: &WindowState, saved: &[SavedFilterConfig]) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));
    for (index, preset) in FilterPreset::ALL.iter().enumerate() {
        // Put a separator between the dates and the sizes (a band per kind).
        if matches!(preset, FilterPreset::AtLeast1Mb) {
            builder = builder.add_separator();
        }
        let label = numbered_label(index, &crate::infrastructure::i18n::tr(preset.label_key()));
        builder = builder.add_item(preset.cmd_id(), &label);
    }

    let (items, dropped) = saved_menu_items(saved);
    if !items.is_empty() || dropped > 0 {
        builder = builder.add_separator();
    }
    for (id, label) in &items {
        builder = builder.add_item(*id, label);
    }
    if dropped > 0 {
        builder = builder
            .add_separator()
            // The id of a disabled item is 0, the same as "nothing was chosen" (the same shape as
            // `mark_preset_menu`).
            .add_disabled_item(0, &crate::fl!("mark-preset-truncated", count = dropped));
    }
    Some(builder)
}

/// Builds from the saved filters a sequence of (command id, label) and **the number dropped
/// because they did not fit in the band**. The numbering continues straight on from the fixed
/// table (it starts at `FilterPreset::ALL.len()`).
fn saved_menu_items(saved: &[SavedFilterConfig]) -> (Vec<(usize, String)>, usize) {
    let shown = saved.len().min(SAVED_SLOT_CAPACITY);
    let items = saved[..shown]
        .iter()
        .enumerate()
        .map(|(i, preset)| {
            let index = FilterPreset::ALL.len() + i;
            (
                menu::FILTER_PRESET_CMD_FIRST + index,
                numbered_label(index, &super::saved_filter_menu::display_label(preset)),
            )
        })
        .collect();
    (items, saved.len() - shown)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("test date")
    }

    /// "Modified today" runs from that day to the next day, "Modified this week" from Monday to the
    /// next Monday, and "Modified this month" from the 1st to the 1st of the next month (all are
    /// half-open intervals that exclude `before:`; a future modification time does not match).
    #[test]
    fn date_presets_resolve_against_the_given_day() {
        // 2026-09-22 is a Tuesday.
        let today = date("2026-09-22");
        assert_eq!(
            FilterPreset::Today.token(today),
            "after:2026-09-22 before:2026-09-23"
        );
        assert_eq!(
            FilterPreset::ThisWeek.token(today),
            "after:2026-09-21 before:2026-09-28"
        );
        assert_eq!(
            FilterPreset::ThisMonth.token(today),
            "after:2026-09-01 before:2026-10-01"
        );
        // On a Monday, "Modified this week" starts today.
        assert_eq!(
            FilterPreset::ThisWeek.token(date("2026-09-21")),
            "after:2026-09-21 before:2026-09-28"
        );
        // On a Sunday it goes back to the previous Monday (across the week, across the month). The
        // end is the next day.
        assert_eq!(
            FilterPreset::ThisWeek.token(date("2026-11-01")),
            "after:2026-10-26 before:2026-11-02"
        );
        // Year end: the end of "Modified today" and "Modified this month" carries the year.
        assert_eq!(
            FilterPreset::Today.token(date("2026-12-31")),
            "after:2026-12-31 before:2027-01-01"
        );
        assert_eq!(
            FilterPreset::ThisMonth.token(date("2026-12-31")),
            "after:2026-12-01 before:2027-01-01"
        );
    }

    /// A date preset does not let a future modification time through (`before:` takes effect).
    #[test]
    fn date_presets_exclude_future_timestamps() {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::domain::virtual_path::SearchQuery;
        let today = date("2026-09-22");
        let query = SearchQuery::parse_omnibar_text(&FilterPreset::Today.token(today));
        let matcher = query.matcher();
        let at = |d: &str| {
            let naive = date(d).and_hms_opt(12, 0, 0).expect("noon");
            let local = chrono::TimeZone::from_local_datetime(&chrono::Local, &naive)
                .earliest()
                .expect("local noon");
            std::time::SystemTime::from(local)
        };
        let item = |d: &str| {
            let mut item = FileItem::new(
                "a.txt".to_string(),
                std::path::PathBuf::from(r"C:\work\a.txt"),
                FileType::File,
                0,
                None,
                0,
            );
            item.last_modified = Some(at(d));
            item
        };
        assert!(matcher.matches(&item("2026-09-22")));
        assert!(
            !matcher.matches(&item("2026-09-23")),
            "the next day is not \"Modified today\""
        );
        assert!(!matcher.matches(&item("2026-09-21")));
    }

    /// A size preset is a fixed token that does not depend on the date.
    #[test]
    fn size_presets_are_fixed_tokens() {
        let today = date("2026-09-22");
        assert_eq!(FilterPreset::AtLeast1Mb.token(today), "size:>=1MB");
        assert_eq!(FilterPreset::AtLeast10Mb.token(today), "size:>=10MB");
        assert_eq!(FilterPreset::AtLeast100Mb.token(today), "size:>=100MB");
    }

    /// There is no `attr:hidden` preset (with the default "Show Hidden Files" OFF they are already
    /// dropped at listing time and the result is always 0).
    #[test]
    fn no_preset_emits_attr_hidden() {
        let today = date("2026-09-22");
        assert!(
            FilterPreset::ALL
                .iter()
                .all(|p| !p.token(today).starts_with("attr:")),
            "no attr: preset, since it needs the side effect of the display toggle"
        );
    }

    /// The token of every preset can be read as search grammar and remains as a condition (it is
    /// not silently dropped).
    #[test]
    fn every_preset_token_parses_into_a_condition() {
        use crate::domain::virtual_path::SearchQuery;
        let today = date("2026-09-22");
        for preset in FilterPreset::ALL {
            let query = SearchQuery::parse_omnibar_text(&preset.token(today));
            assert!(!query.is_empty(), "{preset:?}");
            assert!(
                query.term.is_empty(),
                "{preset:?} fell into the search term"
            );
        }
    }

    /// The ids of the band round-trip 1:1 with the table's order, and outside the band nothing is
    /// returned.
    #[test]
    fn cmd_ids_round_trip_through_the_band() {
        for (index, preset) in FilterPreset::ALL.iter().enumerate() {
            assert_eq!(preset.cmd_id(), menu::FILTER_PRESET_CMD_FIRST + index);
            assert_eq!(FilterPreset::from_cmd(preset.cmd_id()), Some(*preset));
        }
        assert_eq!(FilterPreset::from_cmd(0), None);
        assert_eq!(
            FilterPreset::from_cmd(menu::FILTER_PRESET_CMD_FIRST + FilterPreset::ALL.len()),
            None
        );
        assert_eq!(FilterPreset::from_cmd(menu::MARK_PRESET_CMD_FIRST), None);
        assert!(
            FilterPreset::ALL.len()
                <= menu::FILTER_PRESET_CMD_LAST - menu::FILTER_PRESET_CMD_FIRST + 1
        );
    }

    fn saved(name: &str, query: &str) -> SavedFilterConfig {
        SavedFilterConfig {
            name: Some(name.to_string()),
            query: Some(query.to_string()),
        }
    }

    /// An index in the fixed table resolves to `Builtin`, and the ones after it to `Saved(i)`. An
    /// index beyond `saved_len`, or outside the band, is `None` (it fails when the boundary
    /// between the fixed table and the saved section is off).
    #[test]
    fn resolve_choice_splits_builtin_and_saved() {
        assert_eq!(
            resolve_choice(FilterPreset::Today.cmd_id(), 2),
            Some(PresetChoice::Builtin(FilterPreset::Today))
        );
        assert_eq!(
            resolve_choice(FilterPreset::AtLeast100Mb.cmd_id(), 2),
            Some(PresetChoice::Builtin(FilterPreset::AtLeast100Mb))
        );
        let saved_first = menu::FILTER_PRESET_CMD_FIRST + FilterPreset::ALL.len();
        assert_eq!(resolve_choice(saved_first, 2), Some(PresetChoice::Saved(0)));
        assert_eq!(
            resolve_choice(saved_first + 1, 2),
            Some(PresetChoice::Saved(1))
        );
        // An index beyond saved_len is None even inside the band.
        assert_eq!(resolve_choice(saved_first + 2, 2), None);
        // Outside the band / nothing selected.
        assert_eq!(resolve_choice(0, 2), None);
        assert_eq!(resolve_choice(menu::MARK_PRESET_CMD_FIRST, 2), None);
        assert_eq!(resolve_choice(menu::FILTER_PRESET_CMD_LAST + 1, 2), None);
    }

    /// Saved filters continue the numbering straight on from the fixed table, and those beyond the
    /// band's capacity are dropped.
    #[test]
    fn saved_menu_items_continue_numbering_and_drop_overflow() {
        let (items, dropped) = saved_menu_items(&[saved("大きい画像", "*.jpg size:>=1MB")]);
        assert_eq!(dropped, 0);
        let expected_index = FilterPreset::ALL.len();
        assert_eq!(
            items,
            vec![(
                menu::FILTER_PRESET_CMD_FIRST + expected_index,
                format!("&{} 大きい画像 — *.jpg size:>=1MB", expected_index + 1)
            )]
        );

        let many: Vec<SavedFilterConfig> = (0..SAVED_SLOT_CAPACITY + 3)
            .map(|i| saved(&format!("p{i}"), "*"))
            .collect();
        let (items, dropped) = saved_menu_items(&many);
        assert_eq!(items.len(), SAVED_SLOT_CAPACITY);
        assert_eq!(dropped, 3);
        assert_eq!(
            items.last().expect("the last").0,
            menu::FILTER_PRESET_CMD_LAST
        );
    }
}
