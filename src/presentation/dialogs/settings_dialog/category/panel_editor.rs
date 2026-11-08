//! The "External apps > Editor" panel (#1490). It decides the editor that `E` opens and how a
//! multiple selection is handled.
//!
//! What it holds is not the path of an executable but the **prefix of a command line**, and the
//! convention is exactly the same as the viewer (#855) — the handling of "Browse..." and the
//! reading of the input field are shared through [`executable_prefix`](super::executable_prefix).
//!
//! The single source for the choices on multiple selection is [`MODES`], and `write_to_config`
//! writes the [`EditorMultiple::as_config_value`] looked up from it. If the order and the config
//! strings were written separately, the stored value would drift the moment one choice was
//! inserted (the same shape as `panel_icons`).

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_NUMBER, SendMessageW, SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD,
    WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, DEFAULT_LAUNCH_CONFIRM_THRESHOLD, EditorMultiple,
    MAX_LAUNCH_CONFIRM_THRESHOLD,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::executable_prefix::{browse_executable, quote_if_needed, read_edit};
use crate::presentation::dialogs::settings_dialog::layout::{
    BROWSE_FIELD_W, BROWSE_W, BROWSE_X, CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into one band per panel (in use up to the 1700s).
pub const ID_EDITOR_DESC_LABEL: i32 = 1800;
pub const ID_EDITOR_COMMAND_LABEL: i32 = 1801;
pub const ID_EDITOR_COMMAND_EDIT: i32 = 1802;
pub const ID_EDITOR_BTN_BROWSE: i32 = 1803;
pub const ID_EDITOR_MULTIPLE_LABEL: i32 = 1804;
pub const ID_EDITOR_MULTIPLE_COMBO: i32 = 1805;
pub const ID_EDITOR_THRESHOLD_LABEL: i32 = 1806;
pub const ID_EDITOR_THRESHOLD_EDIT: i32 = 1807;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// The order of the combo (the **single source**). Both the display names and the stored values
/// are derived from here.
const MODES: [EditorMultiple; 3] = [
    EditorMultiple::Focused,
    EditorMultiple::Together,
    EditorMultiple::Separate,
];

/// The display name of one choice.
///
/// **It is looked up from the value itself, independently of the order.** If the display names
/// were written in an array separate from [`MODES`], the moment the order of one was swapped the
/// labels and the stored values would be crossed, and the "index ↔ config string round trip" test
/// would still pass green because both come from the same array (the shape `panel_icons` stepped
/// on in the mutation check).
fn mode_label(mode: EditorMultiple) -> String {
    match mode {
        EditorMultiple::Focused => crate::fl!("settings-editor-multiple-focused"),
        EditorMultiple::Together => crate::fl!("settings-editor-multiple-together"),
        EditorMultiple::Separate => crate::fl!("settings-editor-multiple-separate"),
    }
}

// The line pitch is 20px in 96dpi units (30px measured at 144dpi). The description takes 4 lines.
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 88);
const COMMAND_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 108, 200, 20);
const COMMAND_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 132, BROWSE_FIELD_W, 24);
// Right next to the input field: 16 + BROWSE_FIELD_W + 8 = BROWSE_X. The right edge is
// CONTENT_RIGHT, aligned with the input field.
const BROWSE: (i32, i32, i32, i32) = (BROWSE_X, 132, BROWSE_W, 24);
const MULTIPLE_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 168, CONTENT_W, 40);
// The combo's height includes the dropdown part (the `CBS_DROPDOWNLIST` convention; the closed
// height is automatic).
const MULTIPLE_COMBO: (i32, i32, i32, i32) = (CONTENT_X, 212, CONTENT_W, 200);
const THRESHOLD_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 244, CONTENT_W, 40);
const THRESHOLD_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 288, 120, 24);

const ALL_IDS: [i32; 8] = [
    ID_EDITOR_DESC_LABEL,
    ID_EDITOR_COMMAND_LABEL,
    ID_EDITOR_COMMAND_EDIT,
    ID_EDITOR_BTN_BROWSE,
    ID_EDITOR_MULTIPLE_LABEL,
    ID_EDITOR_MULTIPLE_COMBO,
    ID_EDITOR_THRESHOLD_LABEL,
    ID_EDITOR_THRESHOLD_EDIT,
];

/// The panel of the Editor category.
pub struct EditorPanel {
    container: HWND,
    command: HWND,
    multiple: HWND,
    threshold: HWND,
}

/// Turns the stored mode string into the combo's selection index. An unknown string falls to the
/// default (handled the same as [`EditorMultiple::from_config_value`]).
fn mode_index(mode: Option<&str>) -> usize {
    let resolved = EditorMultiple::from_config_value(mode);
    MODES.iter().position(|m| *m == resolved).unwrap_or(0)
}

/// The initial value shown in the confirmation threshold input field. `None` (left at the default)
/// is blank.
fn threshold_text(value: Option<i64>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// Rounds the typed threshold into the stored value. A blank is `None` (= default).
///
/// To make the stored value match the value that actually takes effect, it clamps on the write
/// side as well (the same upper bound as
/// [`AppConfig::editor_confirm_threshold`](Config::editor_confirm_threshold)). The clamp on the
/// read side stays too, to protect a hand-written config.
///
/// It is put in a function instead of being written directly inside `write_to_config` because
/// `write_to_config` requires an HWND and cannot be called from a test. If left inside, the test
/// would have to copy the rounding, and **the copy would stay green even with the implementation's
/// clamp removed** (the shape `panel_icons` stepped on in the mutation check).
fn clamp_threshold(typed: Option<i64>) -> Option<i64> {
    typed.map(|count| count.clamp(0, MAX_LAUNCH_CONFIRM_THRESHOLD))
}

/// Creates the controls of the editor panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let editor = config.editor.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-editor-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_EDITOR_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-editor-command-label"))
        .rect(
            COMMAND_LABEL.0,
            COMMAND_LABEL.1,
            COMMAND_LABEL.2,
            COMMAND_LABEL.3,
        )
        .id(ID_EDITOR_COMMAND_LABEL)
        .build()?;

    let command = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(editor.command.as_deref().unwrap_or_default())
        // ES_AUTOHSCROLL: lets a long path + arguments be typed and shown with horizontal
        // scrolling.
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(
            COMMAND_EDIT.0,
            COMMAND_EDIT.1,
            COMMAND_EDIT.2,
            COMMAND_EDIT.3,
        )
        .id(ID_EDITOR_COMMAND_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-editor-browse"))
        .rect(BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3)
        .id(ID_EDITOR_BTN_BROWSE)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-editor-multiple-label"))
        .rect(
            MULTIPLE_LABEL.0,
            MULTIPLE_LABEL.1,
            MULTIPLE_LABEL.2,
            MULTIPLE_LABEL.3,
        )
        .id(ID_EDITOR_MULTIPLE_LABEL)
        .build()?;

    let multiple = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(
            MULTIPLE_COMBO.0,
            MULTIPLE_COMBO.1,
            MULTIPLE_COMBO.2,
            MULTIPLE_COMBO.3,
        )
        .id(ID_EDITOR_MULTIPLE_COMBO)
        .build()?;

    // The display names are added in the order of `MODES` (`write_to_config` looks them up again by
    // index).
    for label in MODES.map(mode_label) {
        let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SendMessageW(
                multiple,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    unsafe {
        SendMessageW(
            multiple,
            CB_SETCURSEL,
            Some(WPARAM(mode_index(editor.multiple.as_deref()))),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-editor-threshold-label",
            default = DEFAULT_LAUNCH_CONFIRM_THRESHOLD.to_string()
        ))
        .rect(
            THRESHOLD_LABEL.0,
            THRESHOLD_LABEL.1,
            THRESHOLD_LABEL.2,
            THRESHOLD_LABEL.3,
        )
        .id(ID_EDITOR_THRESHOLD_LABEL)
        .build()?;

    let threshold = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&threshold_text(editor.confirm_threshold))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            THRESHOLD_EDIT.0,
            THRESHOLD_EDIT.1,
            THRESHOLD_EDIT.2,
            THRESHOLD_EDIT.3,
        )
        .id(ID_EDITOR_THRESHOLD_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(EditorPanel {
        container: parent,
        command,
        multiple,
        threshold,
    }))
}

impl SettingsPanel for EditorPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`).
        let mut editor = config.editor.clone().unwrap_or_default();
        // A blank is also written out as `Some("")`. Collapsing it to `None` would make serde's
        // `skip_serializing_if` remove the key altogether, leaving **the old config's value in
        // place** ("I removed the setting but E still opens that app"). The "not specified"
        // decision is made in one place by `AppConfig::editor_command` with a whitespace trim.
        editor.command = Some(read_edit(self.command));
        let index = unsafe {
            SendMessageW(
                self.multiple,
                CB_GETCURSEL,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0
        };
        let mode = usize::try_from(index)
            .ok()
            .and_then(|i| MODES.get(i))
            .copied()
            .unwrap_or_default();
        editor.multiple = Some(mode.as_config_value().to_string());
        editor.confirm_threshold = clamp_threshold(read_number(self.threshold));
        config.editor = Some(editor);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        let place = |ctrl: HWND, r: (i32, i32, i32, i32)| unsafe {
            let _ = SetWindowPos(
                ctrl,
                None,
                s(r.0, dpi),
                s(r.1, dpi),
                s(r.2, dpi),
                s(r.3, dpi),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        };
        unsafe {
            for (id, rect) in [
                (ID_EDITOR_DESC_LABEL, DESC),
                (ID_EDITOR_COMMAND_LABEL, COMMAND_LABEL),
                (ID_EDITOR_BTN_BROWSE, BROWSE),
                (ID_EDITOR_MULTIPLE_LABEL, MULTIPLE_LABEL),
                (ID_EDITOR_THRESHOLD_LABEL, THRESHOLD_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.command, COMMAND_EDIT);
        place(self.multiple, MULTIPLE_COMBO);
        place(self.threshold, THRESHOLD_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        if id != ID_EDITOR_BTN_BROWSE {
            return false;
        }
        if let Some(path) = browse_executable(window, &crate::fl!("settings-editor-browse-title")) {
            let text: Vec<u16> = quote_if_needed(&path)
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = SetWindowTextW(self.command, windows::core::PCWSTR(text.as_ptr()));
            }
        }
        true
    }
}

/// Reads a numeric input field. A blank field is `None` (left at the default), and input that
/// cannot be read as a number also falls to `None`.
///
/// `ES_NUMBER` rejects anything but digits, so the only non-numeric input that gets here is
/// effectively "blank" and overflow. Overflow falls to the default because **discarding the input
/// and running on the default** is easier to explain than running on a half-read number (the same
/// judgment as `panel_icons` / `panel_watch`).
fn read_number(hwnd: HWND) -> Option<i64> {
    let text = read_edit(hwnd);
    if text.is_empty() {
        return None;
    }
    text.parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::EditorConfig;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_label_fits_in_every_catalog("settings-editor-description", DESC.2, DESC.3);
        lc::assert_line_fits_in_every_catalog("settings-editor-command-label", COMMAND_LABEL.2, 0);
        lc::assert_button_fits_in_every_catalog("settings-editor-browse", BROWSE.2);
        lc::assert_label_fits_in_every_catalog(
            "settings-editor-multiple-label",
            MULTIPLE_LABEL.2,
            MULTIPLE_LABEL.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-editor-threshold-label",
            THRESHOLD_LABEL.2,
            THRESHOLD_LABEL.3,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-editor-multiple-focused",
            MULTIPLE_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-editor-multiple-together",
            MULTIPLE_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-editor-multiple-separate",
            MULTIPLE_COMBO.2,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC,
            COMMAND_LABEL,
            COMMAND_EDIT,
            BROWSE,
            MULTIPLE_LABEL,
            (MULTIPLE_COMBO.0, MULTIPLE_COMBO.1, MULTIPLE_COMBO.2, 24),
            THRESHOLD_LABEL,
            THRESHOLD_EDIT,
        ]);
    }

    /// The round trip between the order of the combo and the config strings. The stored value does
    /// not drift even if a choice is inserted.
    ///
    /// The display names are looked up with a `match` separately from `MODES`, so this round trip
    /// passing and "the labels corresponding to the values" are independent (the lesson of
    /// `panel_icons`).
    #[test]
    fn the_combo_index_round_trips_through_the_config_value() {
        for (index, mode) in MODES.iter().enumerate() {
            assert_eq!(
                mode_index(Some(mode.as_config_value())),
                index,
                "{mode:?} should correspond to index {index}"
            );
        }
    }

    /// Unset and unknown strings fall to the index of the default (the single cursor row).
    ///
    /// That **the behavior of an environment that never touched the settings does not change** is
    /// the acceptance condition of this row itself.
    #[test]
    fn unknown_and_missing_values_fall_back_to_the_default_index() {
        let default_index = MODES
            .iter()
            .position(|m| *m == EditorMultiple::default())
            .expect("the default is included in the order");
        assert_eq!(mode_index(None), default_index);
        assert_eq!(mode_index(Some("")), default_index);
        assert_eq!(mode_index(Some("parallel")), default_index);
    }

    /// The threshold is clamped on the write side too. A blank means "left at the default", and `0`
    /// means "no confirmation".
    ///
    /// `0` is not rounded up to the lower bound because it is the user's explicit "do not ask for
    /// confirmation" (handled the same as the timeout of `panel_icons`).
    #[test]
    fn the_threshold_is_clamped_on_write() {
        assert_eq!(clamp_threshold(None), None, "a blank stays at the default");
        assert_eq!(clamp_threshold(Some(0)), Some(0), "0 means no confirmation");
        assert_eq!(clamp_threshold(Some(25)), Some(25));
        assert_eq!(
            clamp_threshold(Some(-5)),
            Some(0),
            "a negative value is pulled to 0 (no confirmation)"
        );
        assert_eq!(
            clamp_threshold(Some(MAX_LAUNCH_CONFIRM_THRESHOLD + 1)),
            Some(MAX_LAUNCH_CONFIRM_THRESHOLD)
        );
    }

    /// The prefix the panel writes out is `Some("")` even for a blank. With `None`,
    /// `skip_serializing_if = "Option::is_none"` would remove the key altogether and the old
    /// config's specification would survive (i.e. `E` still opens that app even though it was
    /// cleared in the settings).
    #[test]
    fn cleared_command_is_written_as_empty_not_absent() {
        let mut config = Config {
            editor: Some(EditorConfig {
                command: Some("code.exe".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };

        // Reproduce the write with the input field emptied, without creating controls.
        let mut editor = config.editor.clone().unwrap_or_default();
        editor.command = Some(String::new());
        config.editor = Some(editor);

        assert_eq!(config.editor.as_ref().unwrap().command.as_deref(), Some(""));
        assert_eq!(
            config.editor_command(),
            None,
            "an empty string should resolve as not specified"
        );
    }
}
