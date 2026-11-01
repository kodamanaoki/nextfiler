//! A popup for choosing a named preset of pattern marks (#1487).
//!
//! The patterns registered in `[[mark_pattern_presets]]` are chosen from a list of
//! `name — pattern` and applied on the spot (it corresponds to AFxW's "call a registered mask from
//! the menu"). Registration is done in "Marks > Presets" of the settings dialog.
//!
//! # Why it is not an Omnibar dropdown
//!
//! The form of lining the candidates up in the COMBOBOX of `G`
//! ([`OmnibarController::activate_mark`]) cannot be adopted, for two reasons.
//!
//! 1. **It cannot be chosen from the keyboard.** The keys of mark mode are handled by
//!    [`FilterInputKeyHandler`](crate::presentation::keyboard::handlers::filter_input), and `F4` /
//!    `↑` / `↓` are swallowed before being passed to the COMBOBOX (#644; because scanning the path
//!    history collides with typing match terms). Opening this up would change the conventions of
//!    filter and search modes too.
//! 2. **They fight over the contents of the edit box.** The COMBOBOX copies the chosen **row's
//!    string** into the edit box by itself. If the row is `name — pattern`, the pattern one wrote
//!    can be overwritten with the heading (the same aspect as `batch_rename_dialog` concluding
//!    "do not write to the edit box while the dropdown is open"). Making the row the pattern alone
//!    would remove the collision, but then the very feature of **calling by name** would be gone.
//!
//! The popup has neither constraint.
//!
//! # The candidates are fixed "at the moment of activation" and carried
//!
//! [`MarkPresetRequest`] holds the candidates **by value**. If only an id were thrown with
//! `WM_COMMAND` and the receiving side looked the settings up again, then when the settings changed
//! in the gap while it was open, **marking would run with a pattern different from the chosen one**
//! (a form stepped on twice, in #1440 / #1358). The index in the band
//! ([`menu::MARK_PRESET_CMD_FIRST`]) is meaningful only within this `MarkPresetRequest`'s
//! sequence.
//!
//! [`OmnibarController::activate_mark`]: super::OmnibarController::activate_mark

use crate::domain::config::MarkPatternPresetConfig;
use crate::domain::named_presets::NamedPreset;
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle, numbered_label};
use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::windows::window_state::WindowState;
use crate::presentation::windows::window_state::popup_host::{self, PopupRequest};
use windows::Win32::Foundation::HWND;

/// Everything needed to show the popup (#1487).
///
/// It references `WindowState` not at all, so its meaning does not change even across a post
/// (`PostMessageW`).
pub struct MarkPresetRequest {
    /// The sequence of candidates. **As registered, unchanged**, and this becomes the popup's
    /// order. Registrations with no name have been dropped by the caller
    /// (`named_presets::sanitize`).
    pub presets: Vec<MarkPatternPresetConfig>,
}

/// The maximum number of characters for one entry put on a label (#1487).
///
/// Both the name and the pattern are free-form, so lining them up as they are would spread the
/// popup beyond the screen width. **The tail is elided** because, unlike the prefix of
/// [`open_with_menu`], **the information needed to tell them apart sits at the head** — the format
/// puts the name the user gave first (`name — pattern`), so reading from the head decides which
/// registration it is.
///
/// [`open_with_menu`]: super::open_with_menu
const MAX_LABEL_CHARS: usize = 64;

/// Opens the preset popup and marks with the chosen pattern (#1487).
///
/// # Safety
///
/// Call it from the UI thread. `window` is the main window, and `GWLP_USERDATA` must hold a valid
/// `WindowState` (or null).
pub unsafe fn open(window: HWND, request: MarkPresetRequest) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let anchor = popup_host::active_list_anchor(state, window);
                let Some(builder) = build_menu(state, &request) else {
                    log::warn!("could not build the pattern mark preset popup");
                    return None;
                };
                Some(PopupRequest::new(builder, window, anchor).with_data(request))
            },
            |state, cmd, request| {
                // An id outside the band (0 = nothing selected, the disabled item with the omitted
                // count) falls out here.
                if let Some(pattern) = chosen_pattern(&request, cmd) {
                    super::OmnibarController::apply_mark_pattern(state, &pattern);
                }
                // No branch re-enters `wnd_proc` (marking is an update of the selection state and
                // a redraw, and a format error is a toast = our own overlay).
                || {}
            },
        );
    }
}

/// The pattern corresponding to the chosen id (#1487). It does not mark.
///
/// **The index is meaningful only within `request.presets`.**
fn chosen_pattern(request: &MarkPresetRequest, cmd: usize) -> Option<String> {
    let index = menu::mark_preset_cmd_index(cmd)?;
    Some(request.presets.get(index)?.pattern().to_string())
}

/// Adds the candidates to the popup.
fn build_menu(state: &WindowState, request: &MarkPresetRequest) -> Option<MenuBuilder> {
    let theme = &state.ui.theme_state.theme;
    let mut builder = MenuBuilder::new_popup()
        .ok()?
        .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
        .with_style(MenuPopupStyle::from_theme(theme));

    let (items, dropped) = menu_items(&request.presets);
    for (id, label) in &items {
        builder = builder.add_item(*id, label);
    }
    if dropped > 0 {
        builder = builder
            .add_separator()
            // The id of a disabled item is 0, the same as "nothing was chosen".
            .add_disabled_item(0, &crate::fl!("mark-preset-truncated", count = dropped));
    }
    Some(builder)
}

/// Builds from the candidates a sequence of (command id, label) and **the number dropped because
/// they did not fit in the band**.
///
/// The dropped number is returned because cutting silently would be misread as "all are shown"
/// (the same convention as the user-command launcher and the choice of the app to open with).
fn menu_items(presets: &[MarkPatternPresetConfig]) -> (Vec<(usize, String)>, usize) {
    let shown = presets.len().min(menu::MARK_PRESET_CMD_CAPACITY);
    let items = presets[..shown]
        .iter()
        .enumerate()
        .map(|(index, preset)| {
            (
                menu::MARK_PRESET_CMD_FIRST + index,
                numbered_label(index, &display_label(preset)),
            )
        })
        .collect();
    (items, presets.len() - shown)
}

/// Compresses the label of one entry (`name — pattern`) to a length that fits
/// ([`MAX_LABEL_CHARS`]).
///
/// What is counted is **characters** (`char`), not bytes. Cutting by bytes would split a Japanese
/// name in the middle and panic.
fn display_label(preset: &MarkPatternPresetConfig) -> String {
    let label = format!("{} — {}", preset.preset_name(), preset.pattern());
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

    fn preset(name: &str, pattern: &str) -> MarkPatternPresetConfig {
        MarkPatternPresetConfig {
            name: Some(name.to_string()),
            pattern: Some(pattern.to_string()),
        }
    }

    fn request(presets: Vec<MarkPatternPresetConfig>) -> MarkPresetRequest {
        MarkPresetRequest { presets }
    }

    /// The id is a running number from the head of the band, and the label is `name — pattern`
    /// (the first 9 are numbered).
    #[test]
    fn presets_are_numbered_from_the_start_of_the_band() {
        let (items, dropped) =
            menu_items(&[preset("画像だけ", "-F *.jpg"), preset("古い", "*.bak")]);

        assert_eq!(dropped, 0);
        assert_eq!(
            items,
            vec![
                (
                    menu::MARK_PRESET_CMD_FIRST,
                    "&1 画像だけ — -F *.jpg".to_string()
                ),
                (
                    menu::MARK_PRESET_CMD_FIRST + 1,
                    "&2 古い — *.bak".to_string()
                ),
            ]
        );
    }

    /// What does not fit in the band is dropped, and **the dropped number is returned** (no silent
    /// cutting).
    #[test]
    fn presets_beyond_the_band_are_reported_as_dropped() {
        let many: Vec<MarkPatternPresetConfig> = (0..menu::MARK_PRESET_CMD_CAPACITY + 3)
            .map(|i| preset(&format!("p{i}"), "*"))
            .collect();

        let (items, dropped) = menu_items(&many);

        assert_eq!(items.len(), menu::MARK_PRESET_CMD_CAPACITY);
        assert_eq!(dropped, 3);
        assert_eq!(
            items.last().expect("the last").0,
            menu::MARK_PRESET_CMD_LAST
        );
    }

    /// The chosen id is meaningful as an index **only within this list**, and outside the band
    /// nothing is returned.
    #[test]
    fn only_ids_inside_the_band_resolve_to_a_pattern() {
        let req = request(vec![preset("a", "*.txt"), preset("b", "-D *")]);

        assert_eq!(
            chosen_pattern(&req, menu::MARK_PRESET_CMD_FIRST).as_deref(),
            Some("*.txt")
        );
        assert_eq!(
            chosen_pattern(&req, menu::MARK_PRESET_CMD_FIRST + 1).as_deref(),
            Some("-D *")
        );
        // A position with no registration (inside the band but out of range).
        assert_eq!(chosen_pattern(&req, menu::MARK_PRESET_CMD_FIRST + 2), None);
        // Outside the band (0 = nothing selected, the disabled item with the omitted count,
        // another command).
        assert_eq!(chosen_pattern(&req, 0), None);
        assert_eq!(chosen_pattern(&req, menu::MARK_PRESET_CMD_LAST + 1), None);
        assert_eq!(chosen_pattern(&req, menu::OPEN_WITH_CMD_FIRST), None);
    }

    /// A long label is elided at the tail. **It is cut by characters** (cutting by bytes would
    /// split Japanese).
    #[test]
    fn a_long_label_is_truncated_at_a_character_boundary() {
        let long = preset(&"名".repeat(40), &"*".repeat(40));

        let label = display_label(&long);

        assert_eq!(label.chars().count(), MAX_LABEL_CHARS);
        assert!(label.ends_with('…'));
        assert!(
            label.starts_with('名'),
            "the head = the name is left in a readable form"
        );
    }

    /// A label that fits is not compressed.
    #[test]
    fn a_short_label_is_left_alone() {
        assert_eq!(display_label(&preset("a", "*.txt")), "a — *.txt");
    }

    /// A registration with no pattern also appears, as a row of the name alone (choosing it just
    /// matches nothing).
    #[test]
    fn a_preset_without_a_pattern_still_gets_a_row() {
        let nameless_pattern = MarkPatternPresetConfig {
            name: Some("空".to_string()),
            pattern: None,
        };
        let (items, _) = menu_items(&[nameless_pattern]);
        assert_eq!(items[0].1, "&1 空 — ");
    }
}
