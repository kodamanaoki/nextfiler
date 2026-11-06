//! The "Marks > When unmarked" panel (#2589).
//!
//! It chooses the default behavior (`confirmations.unmarked_action`) when an operation key is
//! pressed with not a single mark (check) set. Until #2589 it was in the lower half of the "Before
//! acting" panel ([`panel_confirm_before`](super::panel_confirm_before)). The config key is
//! unchanged.
//!
//! The single source is [`UnmarkedAction`], not the order of the choices; the display name is
//! looked up from the type with a `match`, and the stored value is written by `as_config_str` (the
//! same convention as the unattended-mode combo. If the order and the spelling were written
//! side by side separately, the moment one choice was inserted the labels and the stored values
//! would be crossed, and the "index ↔ config string round trip" test would still pass green
//! because both come from the same array).
//!
//! The write-back does a clone-modify-write on `[confirmations]`. The "Before acting" panel also
//! writes the same section, so whichever runs first, the other's keys are not collateral damage.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::domain::confirm_policy::{ConfirmationPolicy, UnmarkedAction};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;

use crate::presentation::dialogs::settings_dialog::layout::{CONTENT_W, scale_to_dpi as s};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into one band of 100 per panel (the 3600s are Layout).
pub const ID_UNMARKED_LABEL: i32 = 3700;
pub const ID_UNMARKED_COMBO: i32 = 3701;
pub const ID_UNMARKED_DESC: i32 = 3702;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// The order of the unmarked-action combo (the **single source**). The first is the current
/// behavior.
const UNMARKED_CHOICES: [UnmarkedAction; 3] = [
    UnmarkedAction::Operate,
    UnmarkedAction::Mark,
    UnmarkedAction::Nothing,
];

/// The display name of one choice of the unmarked-action combo. It is looked up from the action
/// itself, independently of the order.
fn unmarked_label(action: UnmarkedAction) -> String {
    match action {
        UnmarkedAction::Operate => crate::fl!("settings-confirm-before-unmarked-operate"),
        UnmarkedAction::Mark => crate::fl!("settings-confirm-before-unmarked-mark"),
        UnmarkedAction::Nothing => crate::fl!("settings-confirm-before-unmarked-nothing"),
    }
}

// The height of a label that wraps is taken as an integer multiple of [`LABEL_LINE_H`] (20px at
// 96dpi). **If too little is taken, the overflowing lines are silently cut off below the frame**,
// so the number of lines is pinned for both ja and en by `label_heights_fit_both_languages`. The
// height of the panel area is 446px (`layout::BUTTON_AREA_TOP`), and the bottom 12px is left as
// margin, so **the content goes up to 434px**. `every_control_fits_inside_the_panel` pins it.
//
// [`LABEL_LINE_H`]: crate::presentation::dialogs::layout_constants::LABEL_LINE_H
/// The heading takes 2 lines (1 line in both ja and en, but **with 0 lines of slack it is cut by a
/// single word of wording**).
const LABEL: (i32, i32, i32, i32) = (16, 12, CONTENT_W, LABEL_LINE_H * 2);
/// The combo's height includes the dropdown part (the `CBS_DROPDOWNLIST` convention; the closed
/// height is automatic).
const COMBO: (i32, i32, i32, i32) = (16, 56, CONTENT_W, 200);
/// The description goes below, leaving the **closed** height of the combo. It takes 5 lines (4 in
/// ja, 5 in en).
const DESC: (i32, i32, i32, i32) = (16, 84, CONTENT_W, LABEL_LINE_H * 5);

/// All the ids that font application and re-layout touch.
const UNMARKED_IDS: [i32; 3] = [ID_UNMARKED_LABEL, ID_UNMARKED_COMBO, ID_UNMARKED_DESC];

/// The panel of the "When unmarked" category.
pub struct UnmarkedPanel {
    container: HWND,
    combo: HWND,
}

/// Turns an action into the combo's selection index. A value not in the list falls to the first
/// (the current behavior).
///
/// The resolution spelling → action is held solely by [`UnmarkedAction::from_config_str`], so this
/// answers only "action → position in the list". If both were written here, the way an unknown
/// spelling is handled would be scattered over 2 places (the same convention as "one place to
/// read" in #1885).
fn unmarked_index(action: UnmarkedAction) -> usize {
    UNMARKED_CHOICES
        .iter()
        .position(|c| *c == action)
        .unwrap_or(0)
}

/// Creates the controls of the "When unmarked" panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    // **The default is resolved in the same one place as on the config side**
    // (`ConfirmationPolicy::from_config`).
    let policy = ConfirmationPolicy::from_config(config);

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-before-unmarked-label"))
        .rect(LABEL.0, LABEL.1, LABEL.2, LABEL.3)
        .id(ID_UNMARKED_LABEL)
        .build()?;

    let combo = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(COMBO.0, COMBO.1, COMBO.2, COMBO.3)
        .id(ID_UNMARKED_COMBO)
        .build()?;
    for choice in UNMARKED_CHOICES {
        let wide: Vec<u16> = unmarked_label(choice)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is NUL-terminated and stays alive during the `SendMessageW` call.
        unsafe {
            SendMessageW(
                combo,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    // SAFETY: `combo` is the valid combo box created just before.
    unsafe {
        SendMessageW(
            combo,
            CB_SETCURSEL,
            Some(WPARAM(unmarked_index(policy.unmarked))),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-confirm-before-unmarked-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_UNMARKED_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &UNMARKED_IDS, h_font);

    Ok(Box::new(UnmarkedPanel {
        container: parent,
        combo,
    }))
}

impl SettingsPanel for UnmarkedPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`).
        let mut confirmations = config.confirmations.clone().unwrap_or_default();
        // SAFETY: `self.combo` is the valid combo box this panel holds.
        let index =
            unsafe { SendMessageW(self.combo, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
        // Out of range (including -1 for no selection) falls to the first = the current behavior.
        let action = usize::try_from(index)
            .ok()
            .and_then(|i| UNMARKED_CHOICES.get(i))
            .copied()
            .unwrap_or_default();
        confirmations.unmarked_action = Some(action.as_config_str().to_string());
        config.confirmations = Some(confirmations);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        unsafe {
            for (id, r) in [
                (ID_UNMARKED_LABEL, LABEL),
                (ID_UNMARKED_COMBO, COMBO),
                (ID_UNMARKED_DESC, DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(r.0, dpi),
                        s(r.1, dpi),
                        s(r.2, dpi),
                        s(r.3, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &UNMARKED_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ConfirmationsConfig;

    /// The part taken by the dropdown arrow of a closed combo. **The effective width the text can
    /// occupy is narrower by this much**, so it is subtracted from the line-count estimate.
    const COMBO_ARROW_W: i32 = 24;

    /// Reading back a saved spelling returns the index of the same choice. If the order and the
    /// stored values were written separately, a different action would be saved the moment one
    /// choice was inserted.
    #[test]
    fn unmarked_index_and_config_string_round_trip() {
        for (index, choice) in UNMARKED_CHOICES.iter().enumerate() {
            let resolved = UnmarkedAction::from_config_str(Some(choice.as_config_str()));
            assert_eq!(unmarked_index(resolved), index, "{choice:?}");
        }
    }

    /// Unset and unknown spellings select the first (= the current behavior). **That the first is
    /// the current behavior itself** is pinned — swapping the order would silently make the
    /// operation keys stop working for users who never touched the settings.
    #[test]
    fn the_first_unmarked_choice_is_the_current_behaviour() {
        assert_eq!(unmarked_index(UnmarkedAction::from_config_str(None)), 0);
        assert_eq!(
            unmarked_index(UnmarkedAction::from_config_str(Some("bogus"))),
            0
        );
        assert_eq!(UNMARKED_CHOICES[0], UnmarkedAction::Operate);
    }

    /// The value already in the settings becomes the combo's initial selection. **It goes through
    /// the same [`ConfirmationPolicy`] the panel reads** — calling `from_config_str` directly here
    /// would not measure the route `create` actually looks at (config → policy → index).
    #[test]
    fn a_saved_unmarked_action_selects_its_own_entry() {
        let config = Config {
            confirmations: Some(ConfirmationsConfig {
                unmarked_action: Some(UnmarkedAction::Nothing.as_config_str().to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let policy = ConfirmationPolicy::from_config(&config);
        assert_eq!(unmarked_index(policy.unmarked), UNMARKED_CHOICES.len() - 1);
    }

    /// The display name differs per choice. If the same wording appeared twice, the user would save
    /// the settings without knowing which one was chosen (a miscopied i18n key shows up in this
    /// form).
    #[test]
    fn every_label_is_distinct() {
        crate::tests::i18n::init_i18n();
        let choices: Vec<String> = UNMARKED_CHOICES
            .iter()
            .map(|c| unmarked_label(*c))
            .collect();
        let unique: std::collections::BTreeSet<&String> = choices.iter().collect();
        assert_eq!(unique.len(), choices.len(), "{choices:?}");
    }

    /// A label that wraps fits in the reserved number of lines in **both ja and en** (the gauge of
    /// #1384).
    ///
    /// Overflowing lines are silently cut off below the frame — no error or warning appears, so it
    /// goes unnoticed until it is seen on a real machine. The number of lines needed differs by
    /// language, so measuring only one is meaningless.
    #[test]
    fn label_heights_fit_both_languages() {
        use crate::presentation::dialogs::layout_constants::{
            estimated_label_rows, ftl_message, reserved_label_rows,
        };

        // (i18n key, width, height, description)
        let labels = [
            (
                "settings-confirm-before-unmarked-label",
                LABEL.2,
                LABEL.3,
                "unmarked heading",
            ),
            (
                "settings-confirm-before-unmarked-description",
                DESC.2,
                DESC.3,
                "unmarked description",
            ),
        ];

        for locale in ["ja", "en"] {
            for (key, width, height, what) in &labels {
                let text = ftl_message(locale, key);
                let needed = estimated_label_rows(&text, *width);
                let reserved = reserved_label_rows(*height);
                assert!(
                    needed <= reserved,
                    "the {what} ({key}) in {locale} needs {needed} lines but only {reserved} \
                     reserved: {text}"
                );
            }
        }
    }

    /// The combo's choices also fit on one line. A closed combo does not wrap, and the part that
    /// sticks out is **simply invisible** (cut off sideways) rather than shown as "…".
    #[test]
    fn combo_choices_fit_on_one_line() {
        use crate::presentation::dialogs::layout_constants::{estimated_label_rows, ftl_message};

        for locale in ["ja", "en"] {
            for key in [
                "settings-confirm-before-unmarked-operate",
                "settings-confirm-before-unmarked-mark",
                "settings-confirm-before-unmarked-nothing",
            ] {
                let text = ftl_message(locale, key);
                // The effective width with the dropdown arrow subtracted.
                let rows = estimated_label_rows(&text, COMBO.2 - COMBO_ARROW_W);
                assert_eq!(rows, 1, "{key} in {locale} does not fit on 1 line: {text}");
            }
        }
    }

    /// All the controls fit inside the panel area (446px high in 96dpi units) and are lined up
    /// from top to bottom without overlapping. **A STATIC silently cuts off whatever height is
    /// lacking.** The bottom 12px is margin.
    #[test]
    fn every_control_fits_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::BUTTON_AREA_TOP;

        let bottom = BUTTON_AREA_TOP - 12;
        // The combo's rectangle height includes the dropdown part, so look at the closed height
        // (≈ 24px).
        let combo_closed = (COMBO.0, COMBO.1, COMBO.2, 24);
        for (name, r) in [("label", LABEL), ("combo", combo_closed), ("text", DESC)] {
            assert!(
                r.1 + r.3 <= bottom,
                "the bottom edge {} of the {name} exceeds the panel ({bottom})",
                r.1 + r.3
            );
        }
        assert!(LABEL.1 + LABEL.3 <= COMBO.1);
        assert!(combo_closed.1 + combo_closed.3 <= DESC.1);
    }
}
