//! The "Search > Index" panel (#651). Whether to use the voidtools Everything index when
//! running `search://`.
//!
//! As with [`panel_migemo`](super::panel_migemo), so that the user is not left unable to tell
//! whether a setting has any effect, the version of the resident Everything is read at run time
//! and shown on the status line
//! ([`crate::infrastructure::everything_search::probe_version`]). The presence of the index does
//! not change the results — if Everything is not there, it just falls back to the scan as before,
//! so the default is on (see the doc of [`initial_check`]).

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE};
use windows::core::w;

use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_RIGHT, CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into a band of one hundred per panel (up to the 2600s is used).
pub const ID_SEARCH_EVERYTHING_CHECK: i32 = 2600;
pub const ID_SEARCH_EVERYTHING_DESC: i32 = 2601;
pub const ID_SEARCH_EVERYTHING_STATUS: i32 = 2602;

// The `windows` crate does not expose the button style and message constants, so they are
// defined here as in the other panels (the values are from winuser.h).
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

// 96dpi-based.
const CHECK: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 20);
// Two rows: the "Everything is not running" message wraps in some catalogs.
const STATUS: (i32, i32, i32, i32) = (34, 34, CONTENT_RIGHT - 34, 40);
const DESC: (i32, i32, i32, i32) = (34, 80, CONTENT_RIGHT - 34, 200);

const ALL_IDS: [i32; 3] = [
    ID_SEARCH_EVERYTHING_CHECK,
    ID_SEARCH_EVERYTHING_DESC,
    ID_SEARCH_EVERYTHING_STATUS,
];

/// The panel of the Search category.
pub struct SearchPanel {
    container: HWND,
    check: HWND,
}

/// Whether the check box is checked.
fn is_checked(ctrl: HWND) -> bool {
    // SAFETY: `ctrl` is the valid check box this panel holds.
    let state =
        unsafe { SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    state == BST_CHECKED
}

/// The initial check state on load.
///
/// `None` is made **checked** (default on) — the opposite of `panel_parallel`'s "default off".
/// Parallel execution is an active change that can make things worse depending on the medium,
/// whereas using Everything's index does not change the results (the set of rows is the same as
/// the scan) and, if it is not resident, nothing happens and it just falls back to the scan as
/// before, so a harmless default can be on.
fn initial_check(value: Option<bool>) -> bool {
    value.unwrap_or(true)
}

/// The status text according to the version of the resident Everything.
fn status_text(version: Option<&str>) -> String {
    match version {
        Some(version) => crate::fl!(
            "settings-search-everything-status-running",
            version = version
        ),
        None => crate::fl!("settings-search-everything-status-missing"),
    }
}

/// Creates the controls of the Search panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let search = config.search.clone().unwrap_or_default();

    let check = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-search-everything-check"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(CHECK.0, CHECK.1, CHECK.2, CHECK.3)
        .id(ID_SEARCH_EVERYTHING_CHECK)
        .build()?;
    // SAFETY: `check` is the valid check box created just above.
    unsafe {
        let state = if initial_check(search.everything) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(check, BM_SETCHECK, Some(WPARAM(state)), Some(LPARAM(0)));
    }

    // Query synchronously on the UI thread (all panels are built together before the dialog is
    // opened). The wait is capped by the total budget (300ms) on the `probe_version` side, so it
    // does not warrant a background thread and a status cell as migemo has — if exceeded, the
    // display just falls to the "not running" side.
    let version = crate::infrastructure::everything_search::probe_version();
    ControlBuilder::new(parent, dpi)
        .text(&status_text(version.as_deref()))
        .rect(STATUS.0, STATUS.1, STATUS.2, STATUS.3)
        .id(ID_SEARCH_EVERYTHING_STATUS)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-search-everything-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_SEARCH_EVERYTHING_DESC)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(SearchPanel {
        container: parent,
        check,
    }))
}

impl SettingsPanel for SearchPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`).
        let mut search = config.search.clone().unwrap_or_default();
        search.everything = Some(is_checked(self.check));
        config.search = Some(search);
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
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_SEARCH_EVERYTHING_STATUS) {
                place(ctrl, STATUS);
            }
            if let Ok(ctrl) = GetDlgItem(Some(self.container), ID_SEARCH_EVERYTHING_DESC) {
                place(ctrl, DESC);
            }
        }
        place(self.check, CHECK);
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

        lc::assert_check_fits_in_every_catalog("settings-search-everything-check", CHECK.2);
        lc::assert_label_fits_in_every_catalog(
            "settings-search-everything-description",
            DESC.2,
            DESC.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-search-everything-status-missing",
            STATUS.2,
            STATUS.3,
        );
        lc::assert_label_with_samples_fits_in_every_catalog(
            "settings-search-everything-status-running",
            &[("version", "1.4.1.1024")],
            STATUS.2,
            STATUS.3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            CHECK, STATUS, DESC,
        ]);
    }

    /// The initial display on load follows the saved value. `None` is default on, so it is
    /// checked — if this drifts, merely opening and closing writes back a value different from the
    /// default.
    #[test]
    fn initial_check_follows_the_saved_value() {
        assert!(initial_check(None));
        assert!(!initial_check(Some(false)));
        assert!(initial_check(Some(true)));
    }

    /// If Everything is resident, the text names the version; if not, it says that it "falls back
    /// to scanning".
    ///
    /// The i18n loader is one per process, and another test in the same test binary may initialize
    /// it midway (#1663). The expected value is looked up **twice, before and after** the
    /// production, and matching either is enough (the same shape as `i18n::resolved_like`; a key
    /// with arguments cannot be looked up with `tr`, so it is looked up twice by hand).
    #[test]
    fn status_text_names_the_version_when_running() {
        crate::tests::i18n::init_i18n();
        let expect_running = || {
            crate::fl!(
                "settings-search-everything-status-running",
                version = "1.4.1.1032"
            )
        };
        let before = expect_running();
        let running = status_text(Some("1.4.1.1032"));
        let after = expect_running();
        assert!(
            running == before || running == after,
            "{running:?} is not a resolution of running (before {before:?} / after {after:?})"
        );

        let missing = crate::infrastructure::i18n::resolved_like(
            "settings-search-everything-status-missing",
            || status_text(None),
        )
        .unwrap();
        assert_ne!(running, missing);
    }
}
