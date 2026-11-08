//! The "View > Auto Update" panel (#1375). It tunes how directory watching takes effect.
//!
//! What it handles is only the **4 that are saved**; pausing Auto Update is a session-only state,
//! so it is not shown here (it is switched from "Pause Auto Update" on the View menu). If one
//! could restart with it left paused, the list would keep silently staying stale, so it is not
//! saved.
//!
//! Only the 4th (#1991, whether to close the tab when the folder being viewed disappears) is not
//! tuning but a **choice of behavior**. It is still placed here because the mechanism that folds
//! away a vanished folder is itself part of Auto Update, and while paused nothing happens whether
//! the default or close-tab is chosen.
//!
//! A blank means "default". Numbers are clamped to the same constants of
//! [`watch_tuning`](crate::application::watch_tuning) on both read and write — if the stored value
//! and the value that actually takes effect drift apart, the behavior can no longer be explained
//! from the settings (the same shape as #1420).

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_MULTILINE, ES_NUMBER, ES_WANTRETURN, GetWindowTextLengthW, GetWindowTextW,
    SendMessageW, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::application::watch_tuning::{MAX_DEBOUNCE_MS, MIN_DEBOUNCE_MS};
use crate::domain::config::{
    AppConfig as Config, WATCH_ON_FOLDER_GONE_ANCESTOR, WATCH_ON_FOLDER_GONE_CLOSE_TAB,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into one band of 100 per panel (the 1300s are settings export/import).
pub const ID_WATCH_DESC_LABEL: i32 = 1400;
pub const ID_WATCH_DEBOUNCE_LABEL: i32 = 1401;
pub const ID_WATCH_DEBOUNCE_EDIT: i32 = 1402;
pub const ID_WATCH_MAX_ITEMS_LABEL: i32 = 1403;
pub const ID_WATCH_MAX_ITEMS_EDIT: i32 = 1404;
pub const ID_WATCH_EXCLUDES_LABEL: i32 = 1405;
pub const ID_WATCH_EXCLUDES_EDIT: i32 = 1406;
pub const ID_WATCH_CLOSE_TAB_CHECK: i32 = 1407;

// The line pitch is 20px in 96dpi units (30px measured at 144dpi, #867).
//
// The description takes **4 lines**. When it was cut at 3 lines (68), in the Japanese on a real
// machine the 4th line ("… use Pause Auto Update on the View menu (not saved)." in the English
// catalog) was cut at the bottom edge of the frame and cut into the next label (the same estimate
// error as the migemo panel stepped on in #867). The wording has been shortened too, but the
// height is decided by the **bulkiest language** — English has more characters per line, so its
// line count tends to grow.
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 100);
const DEBOUNCE_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 120, CONTENT_W, 20);
const DEBOUNCE_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 142, 120, 24);
const MAX_ITEMS_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 174, CONTENT_W, 40);
const MAX_ITEMS_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 218, 120, 24);
// **Takes 2 lines** (with `BS_MULTILINE`). The text is flowed into a width narrower by the check
// box's box, so it does not fit in a single line. If it were cut at one line, the 2nd line would
// silently vanish (the same estimate error as stepped on in #1384). The height is decided by the
// **bulkiest language**, and `the_labels_fit_in_every_catalog` measures every catalog.
const CLOSE_TAB_CHECK: (i32, i32, i32, i32) = (CONTENT_X, 250, CONTENT_W, 40);
const EXCLUDES_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 298, CONTENT_W, 40);
// A multi-line input, one pattern per line. It ends at the bottom of the content frame
// (`CONTENT_BOTTOM`).
const EXCLUDES_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 342, CONTENT_W, 112);

const ALL_IDS: [i32; 8] = [
    ID_WATCH_DESC_LABEL,
    ID_WATCH_DEBOUNCE_LABEL,
    ID_WATCH_DEBOUNCE_EDIT,
    ID_WATCH_MAX_ITEMS_LABEL,
    ID_WATCH_MAX_ITEMS_EDIT,
    ID_WATCH_CLOSE_TAB_CHECK,
    ID_WATCH_EXCLUDES_LABEL,
    ID_WATCH_EXCLUDES_EDIT,
];

/// The Win32 constants used to create and read the check box (the same values as `panel_layout`).
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BS_MULTILINE: u32 = 0x2000;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The panel of the Auto Update category.
pub struct WatchPanel {
    container: HWND,
    debounce: HWND,
    max_items: HWND,
    close_tab: HWND,
    excludes: HWND,
}

/// The initial value shown in a numeric input field. `None` (left at the default) is blank.
fn number_text(value: Option<impl ToString>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// Turns the exclude patterns into text with one entry per line. The lines of a multi-line `EDIT`
/// are separated by CRLF.
fn excludes_to_text(excludes: Option<&Vec<String>>) -> String {
    excludes.map(|v| v.join("\r\n")).unwrap_or_default()
}

/// Turns text with one entry per line back into an array of exclude patterns. Empty lines and
/// leading and trailing whitespace are dropped.
///
/// Even when nothing is left, it writes out `Some(vec![])`. With `None`,
/// `skip_serializing_if = "Option::is_none"` removes the key altogether, and "everything was
/// deleted" can no longer be told from "never written".
fn text_to_excludes(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Reads a numeric input field. A blank field is `None` (left at the default), and input that
/// cannot be read as a number also falls to `None`.
///
/// `ES_NUMBER` rejects anything but digits, so the only non-numeric input that gets here is
/// effectively "blank" and overflow (outside the range of `u32`/`usize`). Overflow falls to the
/// default because **discarding the input and running on the default** is easier to explain than
/// running on a half-read number.
fn read_number<T: std::str::FromStr>(hwnd: HWND) -> Option<T> {
    let text = read_edit(hwnd);
    if text.is_empty() {
        return None;
    }
    text.parse::<T>().ok()
}

/// Creates the controls of the Auto Update panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let watch = config.watch.clone().unwrap_or_default();

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-watch-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_WATCH_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-watch-debounce-label",
            min = MIN_DEBOUNCE_MS.to_string(),
            max = MAX_DEBOUNCE_MS.to_string()
        ))
        .rect(
            DEBOUNCE_LABEL.0,
            DEBOUNCE_LABEL.1,
            DEBOUNCE_LABEL.2,
            DEBOUNCE_LABEL.3,
        )
        .id(ID_WATCH_DEBOUNCE_LABEL)
        .build()?;

    let debounce = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&number_text(watch.debounce_ms))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            DEBOUNCE_EDIT.0,
            DEBOUNCE_EDIT.1,
            DEBOUNCE_EDIT.2,
            DEBOUNCE_EDIT.3,
        )
        .id(ID_WATCH_DEBOUNCE_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-watch-max-items-label"))
        .rect(
            MAX_ITEMS_LABEL.0,
            MAX_ITEMS_LABEL.1,
            MAX_ITEMS_LABEL.2,
            MAX_ITEMS_LABEL.3,
        )
        .id(ID_WATCH_MAX_ITEMS_LABEL)
        .build()?;

    let max_items = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&number_text(watch.max_items))
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            MAX_ITEMS_EDIT.0,
            MAX_ITEMS_EDIT.1,
            MAX_ITEMS_EDIT.2,
            MAX_ITEMS_EDIT.3,
        )
        .id(ID_WATCH_MAX_ITEMS_EDIT)
        .build()?;

    // **The creation order is the Tab order as it is** (the main loop has no `IsDialogMessage`, and
    // the order is the z-order), so it is created before the exclude label.
    let close_tab = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-watch-close-tab-label"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX) | WINDOW_STYLE(BS_MULTILINE))
        .rect(
            CLOSE_TAB_CHECK.0,
            CLOSE_TAB_CHECK.1,
            CLOSE_TAB_CHECK.2,
            CLOSE_TAB_CHECK.3,
        )
        .id(ID_WATCH_CLOSE_TAB_CHECK)
        .build()?;

    // #1991: off by default. An old config without a `[watch]` section also opens unchecked.
    unsafe {
        SendMessageW(
            close_tab,
            BM_SETCHECK,
            Some(WPARAM(if config.closes_tab_when_folder_gone() {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            })),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-watch-excludes-label"))
        .rect(
            EXCLUDES_LABEL.0,
            EXCLUDES_LABEL.1,
            EXCLUDES_LABEL.2,
            EXCLUDES_LABEL.3,
        )
        .id(ID_WATCH_EXCLUDES_LABEL)
        .build()?;

    let excludes = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&excludes_to_text(watch.excludes.as_ref()))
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
            EXCLUDES_EDIT.0,
            EXCLUDES_EDIT.1,
            EXCLUDES_EDIT.2,
            EXCLUDES_EDIT.3,
        )
        .id(ID_WATCH_EXCLUDES_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(WatchPanel {
        container: parent,
        debounce,
        max_items,
        close_tab,
        excludes,
    }))
}

impl SettingsPanel for WatchPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`). For now this is
        // the only panel that touches `[watch]` and it holds all the fields, but if it were
        // rebuilt from scratch, then when fields not shown in this panel are added later they
        // would silently vanish just by pressing OK.
        let mut watch = config.watch.clone().unwrap_or_default();
        // To make the stored value match the value that actually takes effect, clamp here too (it
        // looks at the same constants as the read side's `WatchTuning::from_config`). The clamp on
        // the read side stays too, to protect a hand-written config.
        watch.debounce_ms =
            read_number::<u32>(self.debounce).map(|ms| ms.clamp(MIN_DEBOUNCE_MS, MAX_DEBOUNCE_MS));
        watch.max_items = read_number::<usize>(self.max_items);
        watch.excludes = Some(text_to_excludes(&read_edit(self.excludes)));
        // Write out the default side explicitly too (#1991). Otherwise, turning closing off would
        // not return to `None` and `"close-tab"` would remain (the same reason as #1261 / #1712).
        watch.on_folder_gone = Some(
            if is_checked(self.close_tab) {
                WATCH_ON_FOLDER_GONE_CLOSE_TAB
            } else {
                WATCH_ON_FOLDER_GONE_ANCESTOR
            }
            .to_string(),
        );
        config.watch = Some(watch);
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
                (ID_WATCH_DESC_LABEL, DESC),
                (ID_WATCH_DEBOUNCE_LABEL, DEBOUNCE_LABEL),
                (ID_WATCH_MAX_ITEMS_LABEL, MAX_ITEMS_LABEL),
                (ID_WATCH_EXCLUDES_LABEL, EXCLUDES_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.debounce, DEBOUNCE_EDIT);
        place(self.max_items, MAX_ITEMS_EDIT);
        place(self.close_tab, CLOSE_TAB_CHECK);
        place(self.excludes, EXCLUDES_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

/// Whether the check box is checked.
fn is_checked(hwnd: HWND) -> bool {
    let checked =
        unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    checked == BST_CHECKED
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
    use crate::domain::config::WatchConfig;
    use std::time::Duration;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_label_fits_in_every_catalog("settings-watch-description", DESC.2, DESC.3);
        lc::assert_line_fits_in_every_catalog("settings-watch-debounce-label", DEBOUNCE_LABEL.2, 0);
        lc::assert_label_fits_in_every_catalog(
            "settings-watch-max-items-label",
            MAX_ITEMS_LABEL.2,
            MAX_ITEMS_LABEL.3,
        );
        lc::assert_wrapping_check_fits_in_every_catalog(
            "settings-watch-close-tab-label",
            CLOSE_TAB_CHECK.2,
            CLOSE_TAB_CHECK.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-watch-excludes-label",
            EXCLUDES_LABEL.2,
            EXCLUDES_LABEL.3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC,
            DEBOUNCE_LABEL,
            DEBOUNCE_EDIT,
            MAX_ITEMS_LABEL,
            MAX_ITEMS_EDIT,
            CLOSE_TAB_CHECK,
            EXCLUDES_LABEL,
            EXCLUDES_EDIT,
        ]);
    }
    use crate::application::watch_tuning::{DEFAULT_DEBOUNCE_MS, WatchTuning};

    /// A blank means "left at the default". Writing 0 or any other value would lose the meaning of
    /// "not set".
    #[test]
    fn blank_fields_mean_default() {
        assert_eq!(number_text(None::<u32>), "");
        assert_eq!(excludes_to_text(None), "");
        assert!(text_to_excludes("").is_empty());
    }

    /// Exclude patterns round-trip with one entry per line. Empty lines and leading and trailing
    /// whitespace are dropped.
    #[test]
    fn excludes_round_trip_one_per_line() {
        let list = vec![r"\\server\share".to_string(), r"Z:\*".to_string()];
        let text = excludes_to_text(Some(&list));
        assert_eq!(text, "\\\\server\\share\r\nZ:\\*");
        assert_eq!(text_to_excludes(&text), list);
        assert_eq!(
            text_to_excludes("  Z:\\*  \r\n\r\n   \r\nC:\\tmp"),
            vec![r"Z:\*".to_string(), r"C:\tmp".to_string()]
        );
    }

    /// When the value the panel wrote out is passed through the resolver as it is, **the value seen
    /// on screen takes effect as it is**.
    ///
    /// If the clamp were placed on one side only, it would end in the unexplainable state where a
    /// stored 99999 actually takes effect as 10000 (the same shape as #1420). Here, a round trip of
    /// values pins that the write-side clamp looks at the same constants as the read side.
    #[test]
    fn written_debounce_is_the_effective_debounce() {
        for (typed, expected) in [
            (Some(0u32), MIN_DEBOUNCE_MS),
            (Some(400), 400),
            (Some(MAX_DEBOUNCE_MS + 1), MAX_DEBOUNCE_MS),
            (None, DEFAULT_DEBOUNCE_MS),
        ] {
            let written = typed.map(|ms| ms.clamp(MIN_DEBOUNCE_MS, MAX_DEBOUNCE_MS));
            let config = Config {
                watch: Some(WatchConfig {
                    debounce_ms: written,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(
                WatchTuning::from_config(&config).debounce(),
                Duration::from_millis(expected as u64),
                "input {typed:?} goes through the stored value {written:?} and takes effect as {expected}ms"
            );
        }
    }

    /// The controls do not overlap vertically and fit above the button area (the same type as
    /// #867 / migemo).
    #[test]
    fn controls_do_not_overlap_and_fit_above_the_buttons() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        let rows = [
            ("description", DESC),
            ("debounce label", DEBOUNCE_LABEL),
            ("debounce input", DEBOUNCE_EDIT),
            ("threshold label", MAX_ITEMS_LABEL),
            ("threshold input", MAX_ITEMS_EDIT),
            ("close-tab check", CLOSE_TAB_CHECK),
            ("exclude label", EXCLUDES_LABEL),
            ("exclude input", EXCLUDES_EDIT),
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

        let bottom = EXCLUDES_EDIT.1 + EXCLUDES_EDIT.3;
        assert!(
            bottom <= CONTENT_BOTTOM,
            "the bottom edge {bottom} sticks out past the bottom of the content frame ({CONTENT_BOTTOM})"
        );
    }
}
