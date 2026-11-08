//! The "External apps > Diff tool" panel (#1382). It decides the command that
//! "Compare with diff tool" launches.
//!
//! What is held is not the path of an executable but the **prefix of a command line**, and the
//! convention is the same as the editor (#1490) and the viewer (#855) — the handling of
//! "Browse..." and the reading of the input field are shared through
//! [`executable_prefix`](super::executable_prefix).
//!
//! The input field is left empty when unset (the detected WinMerge path is not written into the
//! field). If it were written, it would turn into an "explicit specification" on every save, and
//! the old path would remain even after WinMerge is replaced. The detection result is shown in the
//! label below the field. Detection happens **only once, when the panel is created** (once per
//! dialog opening is enough; it is not run on every redraw).

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, SetWindowTextW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{AppConfig as Config, DiffConfig};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use super::executable_prefix::{browse_executable, quote_if_needed, read_edit};
use crate::presentation::dialogs::settings_dialog::layout::{
    BROWSE_FIELD_W, BROWSE_W, BROWSE_X, CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into a band per panel. The 2900s (2900 to 2999) are dedicated to this
// panel (the existing panels use up to the 2800s).
pub const ID_DIFF_DESC_LABEL: i32 = 2900;
pub const ID_DIFF_COMMAND_LABEL: i32 = 2901;
pub const ID_DIFF_COMMAND_EDIT: i32 = 2902;
pub const ID_DIFF_BTN_BROWSE: i32 = 2903;
pub const ID_DIFF_HINT_LABEL: i32 = 2904;
pub const ID_DIFF_DETECTED_LABEL: i32 = 2905;

// The line pitch is 20px at 96dpi.
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 80);
const COMMAND_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 100, 300, 20);
const COMMAND_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 124, BROWSE_FIELD_W, 24);
// Right next to the input field: 16 + BROWSE_FIELD_W + 8 = BROWSE_X. The right edge is
// CONTENT_RIGHT, aligned with the input field.
const BROWSE: (i32, i32, i32, i32) = (BROWSE_X, 124, BROWSE_W, 24);
const HINT_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 156, CONTENT_W, 20);
const DETECTED_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 178, CONTENT_W, 40);

const ALL_IDS: [i32; 6] = [
    ID_DIFF_DESC_LABEL,
    ID_DIFF_COMMAND_LABEL,
    ID_DIFF_COMMAND_EDIT,
    ID_DIFF_BTN_BROWSE,
    ID_DIFF_HINT_LABEL,
    ID_DIFF_DETECTED_LABEL,
];

/// The panel of the Diff tool category.
pub struct DiffPanel {
    container: HWND,
    command: HWND,
}

/// Turns the string in the input field into the value to save. If it is only whitespace, `None`
/// (the whole `[diff]` is not written).
///
/// It does not leave a `Some("")` behind as the editor panel does because `[diff]` here has only
/// one value, `command`, and `config.diff = None` also erases the old config's setting along with
/// it. It is split out into a function because `write_to_config` requires an HWND and cannot be
/// called from a test.
fn diff_from_input(typed: &str) -> Option<DiffConfig> {
    let typed = typed.trim();
    (!typed.is_empty()).then(|| DiffConfig {
        command: Some(typed.to_string()),
    })
}

/// The description text of the detection result.
fn detected_text(detected: Option<&std::path::Path>) -> String {
    match detected {
        Some(path) => crate::fl!("settings-diff-detected", path = path.display().to_string()),
        None => crate::fl!("settings-diff-not-detected"),
    }
}

/// Creates the controls of the Diff tool panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let diff = config.diff.clone().unwrap_or_default();
    let detected = crate::infrastructure::diff_tool::detect_winmerge();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-diff-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_DIFF_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-diff-command"))
        .rect(
            COMMAND_LABEL.0,
            COMMAND_LABEL.1,
            COMMAND_LABEL.2,
            COMMAND_LABEL.3,
        )
        .id(ID_DIFF_COMMAND_LABEL)
        .build()?;

    let command = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(diff.command.as_deref().unwrap_or_default())
        // ES_AUTOHSCROLL: lets a long path plus arguments be typed and shown with horizontal
        // scrolling.
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(
            COMMAND_EDIT.0,
            COMMAND_EDIT.1,
            COMMAND_EDIT.2,
            COMMAND_EDIT.3,
        )
        .id(ID_DIFF_COMMAND_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-diff-browse"))
        .rect(BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3)
        .id(ID_DIFF_BTN_BROWSE)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-diff-hint"))
        .rect(HINT_LABEL.0, HINT_LABEL.1, HINT_LABEL.2, HINT_LABEL.3)
        .id(ID_DIFF_HINT_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&detected_text(detected.as_deref()))
        .rect(
            DETECTED_LABEL.0,
            DETECTED_LABEL.1,
            DETECTED_LABEL.2,
            DETECTED_LABEL.3,
        )
        .id(ID_DIFF_DETECTED_LABEL)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(DiffPanel {
        container: parent,
        command,
    }))
}

impl SettingsPanel for DiffPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        config.diff = diff_from_input(&read_edit(self.command));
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
                (ID_DIFF_DESC_LABEL, DESC),
                (ID_DIFF_COMMAND_LABEL, COMMAND_LABEL),
                (ID_DIFF_BTN_BROWSE, BROWSE),
                (ID_DIFF_HINT_LABEL, HINT_LABEL),
                (ID_DIFF_DETECTED_LABEL, DETECTED_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.command, COMMAND_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        if id != ID_DIFF_BTN_BROWSE {
            return false;
        }
        if let Some(path) = browse_executable(window, &crate::fl!("settings-diff-browse-title")) {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_label_fits_in_every_catalog("settings-diff-description", DESC.2, DESC.3);
        lc::assert_line_fits_in_every_catalog("settings-diff-command", COMMAND_LABEL.2, 0);
        lc::assert_button_fits_in_every_catalog("settings-diff-browse", BROWSE.2);
        lc::assert_line_fits_in_every_catalog("settings-diff-hint", HINT_LABEL.2, 0);
        lc::assert_label_fits_in_every_catalog(
            "settings-diff-not-detected",
            DETECTED_LABEL.2,
            DETECTED_LABEL.3,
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
            HINT_LABEL,
            DETECTED_LABEL,
        ]);
    }

    /// A blank or whitespace-only input erases the whole `[diff]` (the old config's setting is not
    /// left behind).
    #[test]
    fn blank_command_clears_diff() {
        assert_eq!(diff_from_input(""), None);
        assert_eq!(diff_from_input("   "), None);
        let mut config = Config {
            diff: Some(DiffConfig {
                command: Some("old.exe".to_string()),
            }),
            ..Default::default()
        };
        config.diff = diff_from_input("");
        assert_eq!(config.diff_command(), None);
    }

    /// The input is saved with leading and trailing whitespace dropped.
    #[test]
    fn typed_command_is_trimmed_and_kept() {
        assert_eq!(
            diff_from_input("  \"C:\\x\\d.exe\" /u  "),
            Some(DiffConfig {
                command: Some("\"C:\\x\\d.exe\" /u".to_string())
            })
        );
    }

    /// The detection result text contains the path only when it was found.
    #[test]
    fn detected_text_differs_by_detection() {
        let found = detected_text(Some(std::path::Path::new(r"C:\WinMerge\WinMergeU.exe")));
        let missing = detected_text(None);
        assert_ne!(found, missing);
    }
}
