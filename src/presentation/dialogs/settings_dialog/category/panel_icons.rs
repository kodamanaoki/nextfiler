//! The "View > Icons" panel (#1374). It chooses the trade-off between speed and quality of icon
//! retrieval.
//!
//! A blank means "default". Numbers are clamped to the same constants of
//! [`icon_tuning`](crate::application::icon_tuning) on both read and write — if the stored value
//! and the value that actually takes effect drift apart, the behavior can no longer be explained
//! from the settings (the same shape as #1420 / #1375).
//!
//! The single source for the mode choices is [`MODES`], not the order of the combo, and
//! `write_to_config` writes the [`IconMode::as_config_str`] looked up from it. If the order and the
//! config strings were written separately, the stored value would drift the moment one choice was
//! inserted (the same shape as #1344).

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_MULTILINE, ES_NUMBER, ES_WANTRETURN, GetWindowTextLengthW, GetWindowTextW,
    SendMessageW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::application::icon_tuning::{IconMode, MAX_TIMEOUT_MS, MIN_TIMEOUT_MS};
use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into one band of 100 per panel (the 1400s are Auto Update).
pub const ID_ICONS_DESC_LABEL: i32 = 1500;
pub const ID_ICONS_MODE_LABEL: i32 = 1501;
pub const ID_ICONS_MODE_COMBO: i32 = 1502;
pub const ID_ICONS_TIMEOUT_LABEL: i32 = 1503;
pub const ID_ICONS_TIMEOUT_EDIT: i32 = 1504;
pub const ID_ICONS_EXTENSIONS_LABEL: i32 = 1505;
pub const ID_ICONS_EXTENSIONS_EDIT: i32 = 1506;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_SETCURSEL: u32 = 0x014E;
const CB_GETCURSEL: u32 = 0x0147;

/// The order of the combo (the **single source**). Both the display names and the stored values
/// are derived from here.
const MODES: [IconMode; 3] = [IconMode::Normal, IconMode::NetworkSimple, IconMode::Simple];

/// The display name of one mode.
///
/// **It is looked up from the mode itself, independently of the order.** If the display names were
/// written in an array separate from [`MODES`], the moment the order of one was swapped the labels
/// and the stored values would be crossed, and the "index ↔ config string round trip" test would
/// still pass green because both come from the same array (it actually slipped through in the
/// mutation check). With a `match`, a mix-up cannot happen.
fn mode_label(mode: IconMode) -> String {
    match mode {
        IconMode::Normal => crate::fl!("settings-icons-mode-normal"),
        IconMode::NetworkSimple => crate::fl!("settings-icons-mode-network-simple"),
        IconMode::Simple => crate::fl!("settings-icons-mode-simple"),
    }
}

// The line pitch is 20px in 96dpi units (30px measured at 144dpi, #867). The heights are the
// smallest multiples of it that hold every catalog (`the_labels_fit_in_every_catalog` measures
// them), so a longer text is caught by the test instead of being cut off on a real machine.
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 120);
const MODE_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 140, CONTENT_W, 20);
// The combo's height includes the dropdown part (the `CBS_DROPDOWNLIST` convention; the closed
// height is automatic).
const MODE_COMBO: (i32, i32, i32, i32) = (CONTENT_X, 162, 300, 200);
const TIMEOUT_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 194, CONTENT_W, 60);
const TIMEOUT_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 258, 120, 24);
const EXTENSIONS_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 290, CONTENT_W, 40);
// A multi-line input, one extension per line. It ends at the bottom of the content frame
// (`CONTENT_BOTTOM`).
const EXTENSIONS_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 332, CONTENT_W, 122);

const ALL_IDS: [i32; 7] = [
    ID_ICONS_DESC_LABEL,
    ID_ICONS_MODE_LABEL,
    ID_ICONS_MODE_COMBO,
    ID_ICONS_TIMEOUT_LABEL,
    ID_ICONS_TIMEOUT_EDIT,
    ID_ICONS_EXTENSIONS_LABEL,
    ID_ICONS_EXTENSIONS_EDIT,
];

/// The panel of the Icons category.
pub struct IconsPanel {
    container: HWND,
    mode: HWND,
    timeout: HWND,
    extensions: HWND,
}

/// The initial value shown in a numeric input field. `None` (left at the default) is blank.
fn number_text(value: Option<u32>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// Turns the extensions into text with one entry per line. The lines of a multi-line `EDIT` are
/// separated by CRLF.
fn extensions_to_text(extensions: Option<&Vec<String>>) -> String {
    extensions.map(|v| v.join("\r\n")).unwrap_or_default()
}

/// Turns text with one entry per line back into an array of extensions. Empty lines and leading
/// and trailing whitespace are dropped.
///
/// Even when nothing is left, it writes out `Some(vec![])`. With `None`,
/// `skip_serializing_if = "Option::is_none"` removes the key altogether, and "everything was
/// deleted" can no longer be told from "never written" (the same convention as the exclusions of
/// the Auto Update panel).
fn text_to_extensions(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Rounds the typed threshold into the stored value.
///
/// To make the stored value match the value that actually takes effect, it clamps on the write
/// side as well (it looks at the same constants as the read side's
/// [`IconTuning::from_config`](crate::application::icon_tuning::IconTuning::from_config)). The
/// clamp on the read side stays too, to protect a hand-written config.
///
/// **`0` is passed through without clamping.** It declares "disabled", so rounding it up to the
/// lower bound would make a 50ms threshold take effect for a user who wrote 0.
///
/// It is put in a function instead of being written directly inside `write_to_config` because
/// `write_to_config` requires an HWND and cannot be called from a test. If left inside, the test
/// would have to copy the rounding, and **the copy would stay green even with the implementation's
/// clamp removed** (it actually slipped through in the mutation check).
fn clamp_timeout(typed: Option<u32>) -> Option<u32> {
    typed.map(|ms| {
        if ms == 0 {
            0
        } else {
            ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS)
        }
    })
}

/// Turns the stored mode string into the combo's selection index. An unknown string falls to the
/// default (normal) (handled the same as [`IconMode::from_config_str`]).
fn mode_index(mode: Option<&str>) -> usize {
    let resolved = mode.map(IconMode::from_config_str).unwrap_or_default();
    MODES.iter().position(|m| *m == resolved).unwrap_or(0)
}

/// Creates the controls of the icons panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let icons = config.icons.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-icons-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_ICONS_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-icons-mode-label"))
        .rect(MODE_LABEL.0, MODE_LABEL.1, MODE_LABEL.2, MODE_LABEL.3)
        .id(ID_ICONS_MODE_LABEL)
        .build()?;

    let mode = ControlBuilder::new(parent, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(CBS_DROPDOWNLIST))
        .rect(MODE_COMBO.0, MODE_COMBO.1, MODE_COMBO.2, MODE_COMBO.3)
        .id(ID_ICONS_MODE_COMBO)
        .build()?;

    // The display names are added in the order of `MODES` (`write_to_config` looks them up again by
    // index).
    for label in MODES.map(mode_label) {
        let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SendMessageW(
                mode,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(wide.as_ptr() as isize)),
            );
        }
    }
    unsafe {
        SendMessageW(
            mode,
            CB_SETCURSEL,
            Some(WPARAM(mode_index(icons.mode.as_deref()))),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-icons-timeout-label",
            min = MIN_TIMEOUT_MS.to_string(),
            max = MAX_TIMEOUT_MS.to_string()
        ))
        .rect(
            TIMEOUT_LABEL.0,
            TIMEOUT_LABEL.1,
            TIMEOUT_LABEL.2,
            TIMEOUT_LABEL.3,
        )
        .id(ID_ICONS_TIMEOUT_LABEL)
        .build()?;

    let timeout = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&number_text(icons.timeout_ms))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            TIMEOUT_EDIT.0,
            TIMEOUT_EDIT.1,
            TIMEOUT_EDIT.2,
            TIMEOUT_EDIT.3,
        )
        .id(ID_ICONS_TIMEOUT_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-icons-extensions-label"))
        .rect(
            EXTENSIONS_LABEL.0,
            EXTENSIONS_LABEL.1,
            EXTENSIONS_LABEL.2,
            EXTENSIONS_LABEL.3,
        )
        .id(ID_ICONS_EXTENSIONS_LABEL)
        .build()?;

    let extensions = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&extensions_to_text(icons.simple_extensions.as_ref()))
        // Without ES_WANTRETURN, Enter goes to the default button (OK) and a line break cannot be
        // typed.
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_VSCROLL
                | WINDOW_STYLE(ES_MULTILINE as u32)
                | WINDOW_STYLE(ES_WANTRETURN as u32),
        )
        .rect(
            EXTENSIONS_EDIT.0,
            EXTENSIONS_EDIT.1,
            EXTENSIONS_EDIT.2,
            EXTENSIONS_EDIT.3,
        )
        .id(ID_ICONS_EXTENSIONS_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(IconsPanel {
        container: parent,
        mode,
        timeout,
        extensions,
    }))
}

impl SettingsPanel for IconsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`).
        let mut icons = config.icons.clone().unwrap_or_default();
        let index =
            unsafe { SendMessageW(self.mode, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0 };
        let mode = usize::try_from(index)
            .ok()
            .and_then(|i| MODES.get(i))
            .copied()
            .unwrap_or_default();
        icons.mode = Some(mode.as_config_str().to_string());
        icons.timeout_ms = clamp_timeout(read_number(self.timeout));
        icons.simple_extensions = Some(text_to_extensions(&read_edit(self.extensions)));
        config.icons = Some(icons);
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
                (ID_ICONS_DESC_LABEL, DESC),
                (ID_ICONS_MODE_LABEL, MODE_LABEL),
                (ID_ICONS_TIMEOUT_LABEL, TIMEOUT_LABEL),
                (ID_ICONS_EXTENSIONS_LABEL, EXTENSIONS_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.mode, MODE_COMBO);
        place(self.timeout, TIMEOUT_EDIT);
        place(self.extensions, EXTENSIONS_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

/// Reads a numeric input field. A blank field is `None` (left at the default), and input that
/// cannot be read as a number also falls to `None`.
///
/// `ES_NUMBER` rejects anything but digits, so the only non-numeric input that gets here is
/// effectively "blank" and overflow. Overflow falls to the default because **discarding the input
/// and running on the default** is easier to explain than running on a half-read number (the same
/// judgment as the Auto Update panel).
fn read_number(hwnd: HWND) -> Option<u32> {
    let text = read_edit(hwnd);
    if text.is_empty() {
        return None;
    }
    text.parse::<u32>().ok()
}

/// Reads the text of an edit control with leading and trailing whitespace dropped. A blank is an
/// empty string.
fn read_edit(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf: Vec<u16> = vec![0u16; (len + 1) as usize];
        GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..len as usize])
            .trim()
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::IconConfig;
    use std::sync::Arc;
    use std::time::Duration;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_label_fits_in_every_catalog("settings-icons-description", DESC.2, DESC.3);
        lc::assert_line_fits_in_every_catalog("settings-icons-mode-label", MODE_LABEL.2, 0);
        lc::assert_label_fits_in_every_catalog(
            "settings-icons-timeout-label",
            TIMEOUT_LABEL.2,
            TIMEOUT_LABEL.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-icons-extensions-label",
            EXTENSIONS_LABEL.2,
            EXTENSIONS_LABEL.3,
        );
        lc::assert_combo_item_fits_in_every_catalog("settings-icons-mode-normal", MODE_COMBO.2);
        lc::assert_combo_item_fits_in_every_catalog(
            "settings-icons-mode-network-simple",
            MODE_COMBO.2,
        );
        lc::assert_combo_item_fits_in_every_catalog("settings-icons-mode-simple", MODE_COMBO.2);
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC,
            MODE_LABEL,
            (MODE_COMBO.0, MODE_COMBO.1, MODE_COMBO.2, 24),
            TIMEOUT_LABEL,
            TIMEOUT_EDIT,
            EXTENSIONS_LABEL,
            EXTENSIONS_EDIT,
        ]);
    }
    use crate::application::icon_tuning::{IconTuning, NeverNetwork};

    fn tuning_of(icons: IconConfig) -> IconTuning {
        IconTuning::from_config(
            &Config {
                icons: Some(icons),
                ..Default::default()
            },
            Arc::new(NeverNetwork),
        )
    }

    /// A blank means "left at the default". Writing 0 or any other value would lose the meaning of
    /// "not set".
    #[test]
    fn blank_fields_mean_default() {
        assert_eq!(number_text(None), "");
        assert_eq!(extensions_to_text(None), "");
        assert!(text_to_extensions("").is_empty());
    }

    /// Extensions round-trip with one entry per line. Empty lines and leading and trailing
    /// whitespace are dropped.
    #[test]
    fn extensions_round_trip_one_per_line() {
        let list = vec!["exe".to_string(), ".dll".to_string()];
        let text = extensions_to_text(Some(&list));
        assert_eq!(text, "exe\r\n.dll");
        assert_eq!(text_to_extensions(&text), list);
        assert_eq!(
            text_to_extensions("  exe  \r\n\r\n   \r\n.dll"),
            vec!["exe".to_string(), ".dll".to_string()]
        );
    }

    /// The order of the combo and the config strings round-trip one to one. If the order and the
    /// stored values were written separately, a different mode would be saved the moment one choice
    /// was inserted.
    #[test]
    fn mode_index_and_config_string_round_trip() {
        for (index, mode) in MODES.iter().enumerate() {
            assert_eq!(mode_index(Some(mode.as_config_str())), index, "{mode:?}");
        }
        // Unset and unknown strings select the first (normal).
        assert_eq!(mode_index(None), 0);
        assert_eq!(mode_index(Some("bogus")), 0);
        assert_eq!(MODES[0], IconMode::Normal);
    }

    /// Each mode shows a different label.
    ///
    /// The i18n loader is uninitialized in tests, so [`crate::fl!`] returns the message ID as it is
    /// — that is, what is compared here is the **i18n key actually used**, and it catches as it is
    /// a copy-paste slip when the arms of the `match` were copied (two modes pointing at the same
    /// key).
    #[test]
    fn every_mode_has_its_own_label() {
        let labels: Vec<String> = MODES.iter().map(|m| mode_label(*m)).collect();
        for label in &labels {
            assert!(!label.trim().is_empty());
        }
        let unique: std::collections::BTreeSet<&String> = labels.iter().collect();
        assert_eq!(unique.len(), MODES.len(), "{labels:?}");
    }

    /// When the value the panel wrote out is passed through the resolver as it is, **the value seen
    /// on screen takes effect as it is**.
    ///
    /// If the clamp were placed on one side only, it would end in the unexplainable state where a
    /// stored 99999 actually takes effect as 60000 (the same shape as #1420 / #1375). That `0`
    /// (disabled) is not rounded up to the lower bound is also pinned here — rounding it would
    /// mean "I disabled it but it takes effect at 50ms".
    #[test]
    fn written_timeout_is_the_effective_timeout() {
        for (typed, expected) in [
            (Some(0u32), None),
            (Some(1), Some(MIN_TIMEOUT_MS)),
            (Some(800), Some(800)),
            (Some(MAX_TIMEOUT_MS + 1), Some(MAX_TIMEOUT_MS)),
            (None, None),
        ] {
            let written = clamp_timeout(typed);
            let effective = tuning_of(IconConfig {
                timeout_ms: written,
                ..Default::default()
            })
            .timeout();
            assert_eq!(
                effective,
                expected.map(|ms| Duration::from_millis(ms as u64)),
                "input {typed:?} goes through the stored value {written:?} and takes effect as {expected:?}"
            );
        }
    }

    /// The controls do not overlap vertically and fit above the button area (the same type as
    /// #867 / Auto Update).
    ///
    /// Only the combo's height includes the dropdown part, so the overlap check uses the closed
    /// height (1 row).
    #[test]
    fn controls_do_not_overlap_and_fit_above_the_buttons() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        const COMBO_CLOSED_HEIGHT: i32 = 24;
        let rows = [
            ("description", DESC),
            ("retrieval-method label", MODE_LABEL),
            (
                "retrieval-method combo",
                (
                    MODE_COMBO.0,
                    MODE_COMBO.1,
                    MODE_COMBO.2,
                    COMBO_CLOSED_HEIGHT,
                ),
            ),
            ("timeout label", TIMEOUT_LABEL),
            ("timeout input", TIMEOUT_EDIT),
            ("extensions label", EXTENSIONS_LABEL),
            ("extensions input", EXTENSIONS_EDIT),
        ];
        for pair in rows.windows(2) {
            let (upper_name, upper) = pair[0];
            let (lower_name, lower) = pair[1];
            assert!(
                upper.1 + upper.3 <= lower.1,
                "{upper_name} (y={}..{}) cuts into {lower_name} (y={})",
                upper.1,
                upper.1 + upper.3,
                lower.1
            );
        }

        let bottom = EXTENSIONS_EDIT.1 + EXTENSIONS_EDIT.3;
        assert!(
            bottom <= CONTENT_BOTTOM,
            "the bottom edge {bottom} sticks out past the bottom of the content frame ({CONTENT_BOTTOM})"
        );
    }
}
