//! The "Filter > Always Hidden" panel (#1457 M3). It edits the names that are left out of the list
//! and the tree in every folder.
//!
//! The temporary suspension (from the View menu) is a session-only state that is not saved, so it
//! is not shown here (see the documentation of
//! [`GlobalHideState`](crate::presentation::windows::window_state::global_hide_state::GlobalHideState)).
//! What is handled here is only the list of `[filter] hide_patterns`, one pattern per line.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_MULTILINE, ES_WANTRETURN, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::settings_dialog::category::executable_prefix::read_edit;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into a band of one hundred per panel. Up to the 2600s is used, so this is
// the 2700s.
pub const ID_GLOBAL_HIDE_DESC_LABEL: i32 = 2700;
pub const ID_GLOBAL_HIDE_PATTERNS_LABEL: i32 = 2701;
pub const ID_GLOBAL_HIDE_PATTERNS_EDIT: i32 = 2702;

// The description gets room for **6 lines** (decided by the language that takes the most space,
// as `the_labels_fit_in_every_catalog` measures).
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 120);
const PATTERNS_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 140, CONTENT_W, 40);
// Multi-line input with one pattern per line. The bottom edge is at the bottom of the
// content frame (`CONTENT_BOTTOM`).
const PATTERNS_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 188, CONTENT_W, 266);

const ALL_IDS: [i32; 3] = [
    ID_GLOBAL_HIDE_DESC_LABEL,
    ID_GLOBAL_HIDE_PATTERNS_LABEL,
    ID_GLOBAL_HIDE_PATTERNS_EDIT,
];

/// Turns the always-hidden patterns into text with one entry per line. The lines of a multi-line
/// `EDIT` are separated by CRLF.
fn patterns_to_text(patterns: &[String]) -> String {
    patterns.join("\r\n")
}

/// Turns text with one entry per line back into the array of always-hidden patterns. Empty lines
/// and leading and trailing whitespace are dropped.
fn text_to_patterns(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// The panel of the Always Hidden category.
pub struct GlobalHidePanel {
    container: HWND,
    patterns: HWND,
}

/// Creates the panel of the Always Hidden category.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-global-hide-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_GLOBAL_HIDE_DESC_LABEL)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-global-hide-patterns-label"))
        .rect(
            PATTERNS_LABEL.0,
            PATTERNS_LABEL.1,
            PATTERNS_LABEL.2,
            PATTERNS_LABEL.3,
        )
        .id(ID_GLOBAL_HIDE_PATTERNS_LABEL)
        .build()?;

    let patterns = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&patterns_to_text(config.global_hide_patterns()))
        // Without ES_WANTRETURN, Enter goes to the default button (OK) and a line break cannot be
        // entered.
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_VSCROLL
                | WINDOW_STYLE(ES_MULTILINE as u32)
                | WINDOW_STYLE(ES_WANTRETURN as u32),
        )
        .rect(
            PATTERNS_EDIT.0,
            PATTERNS_EDIT.1,
            PATTERNS_EDIT.2,
            PATTERNS_EDIT.3,
        )
        .id(ID_GLOBAL_HIDE_PATTERNS_EDIT)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(GlobalHidePanel {
        container: parent,
        patterns,
    }))
}

impl SettingsPanel for GlobalHidePanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`). The
        // "Navigation › Cursor" panel (`panel_navigation.rs`) also writes `clear_on_go_up` of the
        // same `[filter]` section, so replacing the whole section here would erase that panel's
        // value depending on the scan order.
        let mut filter = config.filter.clone().unwrap_or_default();
        // Write `Some(vec![])` even when empty. With `None`, toml omits the key altogether, and
        // "everything was cleared" could no longer be told apart from "never written" (the same
        // reason as `excludes` in `panel_watch`).
        filter.hide_patterns = Some(text_to_patterns(&read_edit(self.patterns)));
        config.filter = Some(filter);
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
                (ID_GLOBAL_HIDE_DESC_LABEL, DESC),
                (ID_GLOBAL_HIDE_PATTERNS_LABEL, PATTERNS_LABEL),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.patterns, PATTERNS_EDIT);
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

        lc::assert_label_fits_in_every_catalog("settings-global-hide-description", DESC.2, DESC.3);
        lc::assert_label_fits_in_every_catalog(
            "settings-global-hide-patterns-label",
            PATTERNS_LABEL.2,
            PATTERNS_LABEL.3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC,
            PATTERNS_LABEL,
            PATTERNS_EDIT,
        ]);
    }

    /// A blank means "no patterns".
    #[test]
    fn blank_text_means_no_patterns() {
        assert!(text_to_patterns("").is_empty());
    }

    /// The always-hidden patterns round-trip with one entry per line. Empty lines and leading and
    /// trailing whitespace are dropped.
    #[test]
    fn patterns_round_trip_one_per_line() {
        let list = vec!["desktop.ini".to_string(), "*.tmp".to_string()];
        let text = patterns_to_text(&list);
        assert_eq!(text, "desktop.ini\r\n*.tmp");
        assert_eq!(text_to_patterns(&text), list);
        assert_eq!(
            text_to_patterns("  Thumbs.db  \r\n\r\n   \r\n*.bak"),
            vec!["Thumbs.db".to_string(), "*.bak".to_string()]
        );
    }

    /// The controls do not overlap vertically and fit above the button area (the same shape as
    /// #867 / migemo).
    #[test]
    fn controls_do_not_overlap_and_fit_above_the_buttons() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        let rows = [
            ("description", DESC),
            ("patterns label", PATTERNS_LABEL),
            ("patterns input", PATTERNS_EDIT),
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

        let bottom = PATTERNS_EDIT.1 + PATTERNS_EDIT.3;
        assert!(
            bottom <= CONTENT_BOTTOM,
            "the bottom edge {bottom} sticks past the bottom of the content frame ({CONTENT_BOTTOM})"
        );
    }
}
