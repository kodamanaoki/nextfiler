//! The "File operations > Timestamps" panel (#1486 / #1485). It decides whether the modification
//! time of a carried folder is preserved, and the tolerance within which modification times
//! compared are regarded as the "same time".
//!
//! It touches the **same `[file_operations]` section** as
//! [`panel_file_operations`](super::panel_file_operations), so the write-back is
//! clone-modify-write (the convention of [`SettingsPanel::write_to_config`]) and rewrites only the
//! keys this panel owns.
//!
//! # The two defaults point in different directions
//!
//! - **The folder modification time** (#1486) defaults to off = the current behavior. When a
//!   folder is merged into an existing one while carrying, even the destination folder's own times
//!   would become those of the source, so it is rewritten only when the user chooses it.
//! - **The tolerance** (#1485) is blank = the default of 2 seconds, and this one is not
//!   "disabled". The granularity of FAT/exFAT and DOS time is 2 seconds to begin with, and the
//!   comparison mark (#861) and folder synchronization (#940) had applied the same 2 seconds
//!   since before #1485. Only writing `0` makes the comparison exact.
//!
//! The numeric field rejects non-digits with `ES_NUMBER` and clamps to [`MAX_TOLERANCE_SECS`]
//! when read (the same convention as the `watch` / `icons` panels — **never let the saved value
//! and the value that actually takes effect drift apart**).

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_NUMBER, GetWindowTextLengthW, GetWindowTextW, SendMessageW, WINDOW_STYLE,
    WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::domain::timestamp_tolerance::MAX_TOLERANCE_SECS;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_RIGHT, CONTENT_W, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into a band of one hundred per panel (the 2000s are the confirmations
// before an operation).
pub const ID_TIMESTAMPS_DIR_TIMES_CHECK: i32 = 2100;
pub const ID_TIMESTAMPS_DIR_TIMES_DESC: i32 = 2101;
pub const ID_TIMESTAMPS_TOLERANCE_LABEL: i32 = 2102;
pub const ID_TIMESTAMPS_TOLERANCE_EDIT: i32 = 2103;
pub const ID_TIMESTAMPS_TOLERANCE_DESC: i32 = 2104;

// The `windows` crate does not expose the button style and message constants, so they are
// defined here as in the other panels (the values are from winuser.h).
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

// The line pitch is 20px at 96dpi. **No description for the whole page is placed** — both of the
// two settings have their own description label, and stacking an overview above would leave no
// room for the tolerance's description in the 446px frame.
//
// The description of the folder modification time (#1486) gets room for **7 lines**. A width of
// 442 is about 27 full-width characters, and the ja text measured 5 lines while en is longer than
// that (the same estimate as when it sat in the Permissions panel).
const DIR_TIMES: (i32, i32, i32, i32) = (16, 12, CONTENT_W, 20);
const DIR_TIMES_DESC: (i32, i32, i32, i32) = (34, 34, CONTENT_RIGHT - 34, 140);
// The tolerance (#1485). The description is 10 lines high. **Do not decide by looking only at ja**
// — even for the same text en overflows first (a shape stepped on twice in #1448), so
// `the_labels_fit_in_every_catalog` measures every catalog with the real fonts.
// Details such as "0 means exact" and "3600 means daylight saving time" are left to the docs, and
// this text is not made longer.
// It stops short of the OK/Cancel area (446).
const TOLERANCE_LABEL: (i32, i32, i32, i32) = (16, 186, CONTENT_W, 20);
const TOLERANCE_EDIT: (i32, i32, i32, i32) = (16, 208, 120, 24);
const TOLERANCE_DESC: (i32, i32, i32, i32) = (16, 238, CONTENT_W, 200);

const ALL_IDS: [i32; 5] = [
    ID_TIMESTAMPS_DIR_TIMES_CHECK,
    ID_TIMESTAMPS_DIR_TIMES_DESC,
    ID_TIMESTAMPS_TOLERANCE_LABEL,
    ID_TIMESTAMPS_TOLERANCE_EDIT,
    ID_TIMESTAMPS_TOLERANCE_DESC,
];

/// The panel of the Timestamps category.
pub struct TimestampsPanel {
    container: HWND,
    dir_times: HWND,
    tolerance: HWND,
}

/// The initial value shown in the numeric input field. `None` (left at the default) is blank.
fn number_text(value: Option<u32>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// Whether the check box is checked.
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` is the valid check box this panel holds.
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// Turns the entered number of seconds into the form to be saved.
///
/// A blank (`None`) writes no key at all = the default of 2 seconds. An overflow also falls to
/// `None` — **discarding the input and running with the default** is easier to explain than
/// running with a partially read number (the same convention as the `watch` panel). A value in
/// range is clamped to the upper limit and saved, so the saved value and the value that actually
/// takes effect do not drift apart.
fn clamp_tolerance(typed: Option<u32>) -> Option<u32> {
    typed.map(|secs| secs.min(MAX_TOLERANCE_SECS))
}

/// Reads the numeric input field. A blank, or input that cannot be read as a number, is `None`.
fn read_number(hwnd: HWND) -> Option<u32> {
    let text = read_edit(hwnd);
    if text.is_empty() {
        return None;
    }
    text.parse::<u32>().ok()
}

/// Takes out the contents of the EDIT (leading and trailing whitespace is dropped).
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

/// Creates the controls of the Timestamps panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    let dir_times = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!(
            "settings-file-operations-preserve-dir-timestamps"
        ))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(DIR_TIMES.0, DIR_TIMES.1, DIR_TIMES.2, DIR_TIMES.3)
        .id(ID_TIMESTAMPS_DIR_TIMES_CHECK)
        .build()?;
    // SAFETY: `dir_times` is the valid check box created just above.
    unsafe {
        let check = if file_operations.preserve_dir_timestamps.unwrap_or(false) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(dir_times, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-file-operations-preserve-dir-timestamps-description"
        ))
        .rect(
            DIR_TIMES_DESC.0,
            DIR_TIMES_DESC.1,
            DIR_TIMES_DESC.2,
            DIR_TIMES_DESC.3,
        )
        .id(ID_TIMESTAMPS_DIR_TIMES_DESC)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-timestamps-tolerance-label"))
        .rect(
            TOLERANCE_LABEL.0,
            TOLERANCE_LABEL.1,
            TOLERANCE_LABEL.2,
            TOLERANCE_LABEL.3,
        )
        .id(ID_TIMESTAMPS_TOLERANCE_LABEL)
        .build()?;

    let tolerance = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&number_text(file_operations.timestamp_tolerance_secs))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            TOLERANCE_EDIT.0,
            TOLERANCE_EDIT.1,
            TOLERANCE_EDIT.2,
            TOLERANCE_EDIT.3,
        )
        .id(ID_TIMESTAMPS_TOLERANCE_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-timestamps-tolerance-description"))
        .rect(
            TOLERANCE_DESC.0,
            TOLERANCE_DESC.1,
            TOLERANCE_DESC.2,
            TOLERANCE_DESC.3,
        )
        .id(ID_TIMESTAMPS_TOLERANCE_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(TimestampsPanel {
        container: parent,
        dir_times,
        tolerance,
    }))
}

impl SettingsPanel for TimestampsPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`). The permission
        // keys belong to `panel_file_operations`, so they are not touched here.
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        file_operations.preserve_dir_timestamps = Some(is_checked(self.dir_times));
        file_operations.timestamp_tolerance_secs = clamp_tolerance(read_number(self.tolerance));
        config.file_operations = Some(file_operations);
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
                (ID_TIMESTAMPS_DIR_TIMES_DESC, DIR_TIMES_DESC),
                (ID_TIMESTAMPS_TOLERANCE_LABEL, TOLERANCE_LABEL),
                (ID_TIMESTAMPS_TOLERANCE_DESC, TOLERANCE_DESC),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.dir_times, DIR_TIMES);
        place(self.tolerance, TOLERANCE_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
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

        lc::assert_check_fits_in_every_catalog(
            "settings-file-operations-preserve-dir-timestamps",
            DIR_TIMES.2,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-file-operations-preserve-dir-timestamps-description",
            DIR_TIMES_DESC.2,
            DIR_TIMES_DESC.3,
        );
        lc::assert_line_fits_in_every_catalog(
            "settings-timestamps-tolerance-label",
            TOLERANCE_LABEL.2,
            0,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-timestamps-tolerance-description",
            TOLERANCE_DESC.2,
            TOLERANCE_DESC.3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DIR_TIMES,
            DIR_TIMES_DESC,
            TOLERANCE_LABEL,
            TOLERANCE_EDIT,
            TOLERANCE_DESC,
        ]);
    }
    use crate::domain::timestamp_tolerance::{DEFAULT_TOLERANCE_SECS, TimestampTolerance};

    /// A blank means "write no key" = the default. `0` **is written** — an exact comparison is a
    /// choice separate from the default, so folding it into the same `None` would leave the user
    /// unable to choose it.
    #[test]
    fn an_empty_field_is_absent_but_zero_is_saved() {
        assert_eq!(clamp_tolerance(None), None);
        assert_eq!(clamp_tolerance(Some(0)), Some(0));
        assert_eq!(
            TimestampTolerance::from_config_secs(clamp_tolerance(None)).as_secs(),
            DEFAULT_TOLERANCE_SECS
        );
        assert_eq!(
            TimestampTolerance::from_config_secs(clamp_tolerance(Some(0))),
            TimestampTolerance::STRICT
        );
    }

    /// The saved value is also clamped to the upper limit. If the saved value and the value that
    /// actually takes effect drift apart, the behavior cannot be explained even by looking at the
    /// settings (the same shape as #1420).
    #[test]
    fn the_saved_value_is_clamped_like_the_resolved_one() {
        assert_eq!(clamp_tolerance(Some(u32::MAX)), Some(MAX_TOLERANCE_SECS));
        assert_eq!(
            clamp_tolerance(Some(MAX_TOLERANCE_SECS)),
            Some(MAX_TOLERANCE_SECS)
        );
        assert_eq!(clamp_tolerance(Some(3600)), Some(3600));
    }

    /// The initial display is the saved value as it is. If a blank and `0` cannot be told apart,
    /// merely opening and closing returns the exact comparison to the default.
    #[test]
    fn the_field_shows_the_saved_value_verbatim() {
        assert_eq!(number_text(None), "");
        assert_eq!(number_text(Some(0)), "0");
        assert_eq!(number_text(Some(3600)), "3600");
    }
}
