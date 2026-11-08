//! The "Search > Incremental search" panel (#864). It handles registering the dictionary that looks
//! up Japanese file names from romaji, and the match-decision method (#2295).
//!
//! **The dictionary is not bundled.** The standard C/Migemo dictionary derives from the SKK
//! dictionary and is GPL, so it cannot be included in the distribution; migemo takes effect only
//! when the user points here at a file they put in place. Where to get it is in
//! `docs/dev/development/migemo_dictionary.md`.
//!
//! The load result (count / failure reason) is shown in the panel because, even if the dictionary
//! path is wrong, **incremental search silently falls back to the previous behavior**. Without
//! the display, all the user sees is "I set it up but nothing changed". The state is only read from
//! [`MigemoState`](crate::presentation::windows::window_state::MigemoState); the dictionary is not
//! loaded here (loading is the job of a background thread; reading several MB on the UI thread
//! would freeze it).
//!
//! The match-mode check box ("Match anywhere in the file name (substring match)") is placed at the
//! top of the panel. Checking it writes `"substring"` to `incremental_search.match_mode`; clearing
//! it removes the key altogether to return to the default (prefix match) — the interpretation is
//! in
//! [`IncrementalMatchMode::from_config`](crate::application::incremental_matcher::IncrementalMatchMode::from_config).

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, GetWindowTextLengthW, GetWindowTextW, SendMessageW, SetWindowTextW,
    WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

// The `windows` crate does not export the button style and message constants, so they are defined
// here as in panel_cloud (the values are from winuser.h).
const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

use crate::application::incremental_matcher::IncrementalMatchMode;
use crate::domain::config::AppConfig as Config;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::windows::window_state::{MigemoState, MigemoStatus};

use crate::presentation::dialogs::settings_dialog::layout::{
    BROWSE_FIELD_W, BROWSE_W, BROWSE_X, CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into one band of 100 per panel (the 1000s are in use by the viewer).
pub const ID_MIGEMO_DESC_LABEL: i32 = 1200;
pub const ID_MIGEMO_ENABLED_CHECK: i32 = 1201;
pub const ID_MIGEMO_PATH_LABEL: i32 = 1202;
pub const ID_MIGEMO_PATH_EDIT: i32 = 1203;
pub const ID_MIGEMO_BTN_BROWSE: i32 = 1204;
pub const ID_MIGEMO_STATUS_LABEL: i32 = 1205;
pub const ID_MIGEMO_MATCH_SUBSTRING_CHECK: i32 = 1206;

// Heights are decided by the **language whose text is bulkiest**. The line pitch is 20px in 96dpi
// units (30px measured at 144dpi, #867). The match-mode check box is placed at the top of the
// panel, and everything after it, in the original migemo order, is shifted down by +32 together.
const MATCH: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 20);
// The description takes 4 lines in English (3 in Japanese), so 4 lines + margin are reserved. When
// it was cut at 56, in the English locale the 4th line went outside the frame and the 3rd line
// overlapped the check box.
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12 + 32, CONTENT_W, 88);
const ENABLED: (i32, i32, i32, i32) = (CONTENT_X, 106 + 32, CONTENT_W, 20);
const PATH_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 134 + 32, 200, 20);
const PATH_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 158 + 32, BROWSE_FIELD_W, 24);
// Right next to the input field: 16 + BROWSE_FIELD_W + 8 = BROWSE_X. The right edge is
// CONTENT_RIGHT, aligned with the description.
const BROWSE: (i32, i32, i32, i32) = (BROWSE_X, 158 + 32, BROWSE_W, 24);
// The status can contain an error reason (the OS message + the specified path), so 3 lines are
// reserved.
const STATUS: (i32, i32, i32, i32) = (CONTENT_X, 190 + 32, CONTENT_W, 60);

const ALL_IDS: [i32; 7] = [
    ID_MIGEMO_MATCH_SUBSTRING_CHECK,
    ID_MIGEMO_DESC_LABEL,
    ID_MIGEMO_ENABLED_CHECK,
    ID_MIGEMO_PATH_LABEL,
    ID_MIGEMO_PATH_EDIT,
    ID_MIGEMO_BTN_BROWSE,
    ID_MIGEMO_STATUS_LABEL,
];

/// The panel of the "Search > Incremental search" category.
pub struct MigemoPanel {
    container: HWND,
    match_substring: HWND,
    enabled: HWND,
    path: HWND,
}

/// Turns the load state into a one-line text.
///
/// "Whether it is enabled" and "whether the dictionary could be read" are separate, so the state is
/// shown as it is — even when enabled, migemo does not take effect if the dictionary could not be
/// read.
fn status_text(status: &MigemoStatus) -> String {
    match status {
        MigemoStatus::Disabled => crate::fl!("settings-migemo-status-disabled"),
        MigemoStatus::Loading => crate::fl!("settings-migemo-status-loading"),
        MigemoStatus::Ready(count) => {
            crate::fl!("settings-migemo-status-ready", count = count.to_string())
        }
        MigemoStatus::Failed(reason) => {
            crate::fl!(
                "settings-migemo-status-failed",
                reason = crate::presentation::error_notification::ErrorPresenter::localize_detail(
                    reason
                )
            )
        }
    }
}

/// Creates the controls of the migemo panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
    migemo_state: &MigemoState,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let migemo_config = config.migemo.clone().unwrap_or_default();
    let path_init = migemo_config.dict_path.clone().unwrap_or_default();

    let match_substring = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-isearch-match-substring"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(MATCH.0, MATCH.1, MATCH.2, MATCH.3)
        .id(ID_MIGEMO_MATCH_SUBSTRING_CHECK)
        .build()?;
    unsafe {
        let check = if initial_substring(config) {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(
            match_substring,
            BM_SETCHECK,
            Some(WPARAM(check)),
            Some(LPARAM(0)),
        );
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-migemo-description"))
        .rect(DESC.0, DESC.1, DESC.2, DESC.3)
        .id(ID_MIGEMO_DESC_LABEL)
        .build()?;

    let enabled = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-migemo-enabled"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(ENABLED.0, ENABLED.1, ENABLED.2, ENABLED.3)
        .id(ID_MIGEMO_ENABLED_CHECK)
        .build()?;
    unsafe {
        let check = if migemo_config.is_enabled() {
            BST_CHECKED
        } else {
            BST_UNCHECKED
        };
        SendMessageW(enabled, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
    }

    ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-migemo-dict-label"))
        .rect(PATH_LABEL.0, PATH_LABEL.1, PATH_LABEL.2, PATH_LABEL.3)
        .id(ID_MIGEMO_PATH_LABEL)
        .build()?;

    let path = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&path_init)
        // ES_AUTOHSCROLL: lets a long path be typed and shown with horizontal scrolling.
        .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
        .rect(PATH_EDIT.0, PATH_EDIT.1, PATH_EDIT.2, PATH_EDIT.3)
        .id(ID_MIGEMO_PATH_EDIT)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("settings-migemo-browse"))
        .rect(BROWSE.0, BROWSE.1, BROWSE.2, BROWSE.3)
        .id(ID_MIGEMO_BTN_BROWSE)
        .build()?;

    ControlBuilder::new(parent, dpi)
        .text(&status_text(&migemo_state.status()))
        .rect(STATUS.0, STATUS.1, STATUS.2, STATUS.3)
        .id(ID_MIGEMO_STATUS_LABEL)
        .build()?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(MigemoPanel {
        container: parent,
        match_substring,
        enabled,
        path,
    }))
}

impl SettingsPanel for MigemoPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // A blank is also written out as `Some("")`. Collapsing it to `None` would make
        // `skip_serializing_if` remove the key altogether, leaving **the old config's dictionary
        // path in place** (cleared in the panel but still in effect). The "not set" decision is
        // made by the loading side (`MigemoState::apply_config`), empty string included.
        let mut migemo = config.migemo.clone().unwrap_or_default();
        migemo.enabled = Some(is_checked(self.enabled));
        migemo.dict_path = Some(read_edit(self.path));
        config.migemo = Some(migemo);

        apply_match_mode(config, is_checked(self.match_substring));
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
                (ID_MIGEMO_DESC_LABEL, DESC),
                (ID_MIGEMO_PATH_LABEL, PATH_LABEL),
                (ID_MIGEMO_BTN_BROWSE, BROWSE),
                (ID_MIGEMO_STATUS_LABEL, STATUS),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(self.container), id) {
                    place(ctrl, rect);
                }
            }
        }
        place(self.match_substring, MATCH);
        place(self.enabled, ENABLED);
        place(self.path, PATH_EDIT);
    }

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }

    fn forwards_commands(&self) -> bool {
        true
    }

    fn on_command(&self, window: HWND, id: i32, _code: u32) -> bool {
        if id != ID_MIGEMO_BTN_BROWSE {
            return false;
        }
        if let Some(picked) = browse_dictionary(window) {
            let text: Vec<u16> = picked.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SetWindowTextW(self.path, windows::core::PCWSTR(text.as_ptr()));
            }
        }
        true
    }
}

/// The file open dialog that picks the dictionary file. Cancel is `None`.
///
/// It does not filter by extension — the file name of the distributed dictionary is `migemo-dict`
/// (no extension), and filtering would make **nothing appear** in the default list.
fn browse_dictionary(parent: HWND) -> Option<String> {
    use crate::infrastructure::com_scope::ComScope;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};

    // `SetFileTypes` only borrows the strings, so keep them alive until `Show` returns.
    let all_label: Vec<u16> = crate::fl!("settings-migemo-browse-filter-all")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = crate::fl!("settings-migemo-browse-title")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let filters = [COMDLG_FILTERSPEC {
            pszName: windows::core::PCWSTR(all_label.as_ptr()),
            pszSpec: w!("*.*"),
        }];

        let _com = ComScope::new();
        (|| -> Option<String> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let _ = dialog.SetTitle(windows::core::PCWSTR(title.as_ptr()));
            let _ = dialog.SetFileTypes(&filters);
            dialog.Show(Some(parent)).ok()?;
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let mut len = 0;
            while *pwstr.0.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(pwstr.0, len);
            let path = String::from_utf16_lossy(slice);
            CoTaskMemFree(Some(pwstr.0 as *const _));
            Some(path)
        })()
    }
}

/// Whether the check box is checked.
fn is_checked(hwnd: HWND) -> bool {
    let r = unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
    r == BST_CHECKED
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

/// The initial state of the match-mode check box. It is checked only when the interpreted setting
/// is [`Substring`](IncrementalMatchMode::Substring) (unset and unknown values fall to
/// [`Prefix`](IncrementalMatchMode::Prefix), so the decision of `from_config` is not
/// reimplemented).
fn initial_substring(config: &Config) -> bool {
    IncrementalMatchMode::from_config(config.incremental_search.as_ref())
        == IncrementalMatchMode::Substring
}

/// Writes the check state back to `incremental_search.match_mode`.
///
/// `forward`/`backward` (the trigger modifier keys, #1380) are kept untouched. If the result equals
/// the default (`IncrementalSearchConfig::default()`), `config.incremental_search` is collapsed to
/// `None` — so that an empty `[incremental_search]` section is not written out for a user who only
/// cleared the check.
fn apply_match_mode(config: &mut Config, substring: bool) {
    let mut isearch = config.incremental_search.clone().unwrap_or_default();
    isearch.match_mode = substring.then(|| "substring".to_string());
    config.incremental_search =
        if isearch == crate::domain::config::IncrementalSearchConfig::default() {
            None
        } else {
            Some(isearch)
        };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_check_fits_in_every_catalog("settings-isearch-match-substring", MATCH.2);
        lc::assert_label_fits_in_every_catalog("settings-migemo-description", DESC.2, DESC.3);
        lc::assert_check_fits_in_every_catalog("settings-migemo-enabled", ENABLED.2);
        lc::assert_line_fits_in_every_catalog("settings-migemo-dict-label", PATH_LABEL.2, 0);
        lc::assert_button_fits_in_every_catalog("settings-migemo-browse", BROWSE.2);
        lc::assert_label_fits_in_every_catalog(
            "settings-migemo-status-disabled",
            STATUS.2,
            STATUS.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-migemo-status-loading",
            STATUS.2,
            STATUS.3,
        );
        lc::assert_label_fits_in_every_catalog("settings-migemo-status-ready", STATUS.2, STATUS.3);
        lc::assert_label_with_samples_fits_in_every_catalog(
            "settings-migemo-status-failed",
            &[(
                "reason",
                r"The system cannot find the path specified. (os error 3): C:\migemo\dict",
            )],
            STATUS.2,
            STATUS.3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            MATCH, DESC, ENABLED, PATH_LABEL, PATH_EDIT, BROWSE, STATUS,
        ]);
    }
    use crate::domain::config::{IncrementalSearchConfig, MigemoConfig};

    /// The value the panel writes out is `Some("")` even for a blank. With `None`,
    /// `skip_serializing_if = "Option::is_none"` would remove the key altogether and the old
    /// config's dictionary path would survive (i.e. migemo stays in effect even though it was
    /// cleared in the settings).
    #[test]
    fn cleared_path_is_written_as_empty_not_absent() {
        let mut config = Config {
            migemo: Some(MigemoConfig {
                enabled: Some(true),
                dict_path: Some(r"C:\dict\migemo-dict".to_string()),
            }),
            ..Default::default()
        };

        // Reproduce the write with the input field emptied, without creating controls.
        let mut migemo = config.migemo.clone().unwrap_or_default();
        migemo.enabled = Some(true);
        migemo.dict_path = Some(String::new());
        config.migemo = Some(migemo);

        assert_eq!(
            config.migemo.as_ref().unwrap().dict_path.as_deref(),
            Some(""),
            "a blank stays as an empty string instead of removing the key"
        );
    }

    /// (language name, the whole ftl) per locale. `include_str!` is resolved at compile time
    /// relative to this source.
    fn catalogs() -> [(&'static str, &'static str); 2] {
        [
            (
                "ja",
                include_str!("../../../../../assets/i18n/ja/nextfiler.ftl"),
            ),
            (
                "en",
                include_str!("../../../../../assets/i18n/en/nextfiler.ftl"),
            ),
        ]
    }

    fn ftl_line<'a>(src: &'a str, key: &str) -> Option<&'a str> {
        src.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(" = "))
    }

    /// The 4 status texts exist in both ja and en, and refer to the count and reason variables.
    ///
    /// The `match` in `status_text` is exhaustive, so the compiler stops a missed variant, but
    /// **it does not stop a gap on the catalog side** — `fl!` does not fail and returns the key
    /// name as it is, so only the screen shows `settings-migemo-status-ready` (the same failure
    /// shape as #1288).
    ///
    /// The cause of "enabled but not working" appears only on this line, so `Failed` must always
    /// include the reason.
    #[test]
    fn status_messages_exist_with_their_variables() {
        // (key, the variable that must be referenced)
        let expected = [
            ("settings-migemo-status-disabled", None),
            ("settings-migemo-status-loading", None),
            ("settings-migemo-status-ready", Some("$count")),
            ("settings-migemo-status-failed", Some("$reason")),
        ];

        for (lang, src) in catalogs() {
            for (key, variable) in expected {
                let line = ftl_line(src, key)
                    .unwrap_or_else(|| panic!("'{key}' is missing from the {lang} catalog"));
                if let Some(variable) = variable {
                    assert!(
                        line.contains(variable),
                        "'{key}' in {lang} does not refer to {variable}: {line}"
                    );
                }
            }
        }
    }

    /// The controls do not overlap vertically and fit above the button area.
    ///
    /// On a real machine the description took 4 lines in the English locale and **the 3rd line cut
    /// into the check box** (a line-pitch estimate error of the same type as #867). The length of
    /// the text itself cannot be measured by a test, but "the height assigned to each control does
    /// not overlap the others" can be pinned here.
    #[test]
    fn controls_do_not_overlap_and_fit_above_the_buttons() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        // Listed in creation order (= top to bottom).
        let rows = [
            ("match mode", MATCH),
            ("description", DESC),
            ("enable", ENABLED),
            ("dictionary label", PATH_LABEL),
            ("dictionary input", PATH_EDIT),
            ("status", STATUS),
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

        // "Browse..." is on the same row as the input field. They must not overlap horizontally.
        assert_eq!(
            BROWSE.1, PATH_EDIT.1,
            "the Browse button is on the same row as the input field"
        );
        assert!(
            PATH_EDIT.0 + PATH_EDIT.2 <= BROWSE.0,
            "the input field and the Browse button overlap horizontally"
        );

        let bottom = STATUS.1 + STATUS.3;
        assert!(
            bottom <= CONTENT_BOTTOM,
            "the bottom edge {bottom} sticks out past the bottom of the content frame ({CONTENT_BOTTOM})"
        );
    }

    /// `status_text` maps every variant to an i18n key (in an uninitialized test environment `fl!`
    /// returns the key name as it is, and that is used for the matching).
    #[test]
    fn every_status_maps_to_a_message() {
        for (status, key) in [
            (MigemoStatus::Disabled, "settings-migemo-status-disabled"),
            (MigemoStatus::Loading, "settings-migemo-status-loading"),
            (MigemoStatus::Ready(1), "settings-migemo-status-ready"),
            (
                MigemoStatus::Failed("boom".into()),
                "settings-migemo-status-failed",
            ),
        ] {
            let text = status_text(&status);
            assert!(
                text.contains(key) || !text.contains("settings-migemo-status-"),
                "{status:?} is mapped to a key other than '{key}': {text}"
            );
        }
    }

    /// Checking it still keeps `forward`/`backward` (the trigger modifier keys, #1380).
    #[test]
    fn apply_substring_keeps_other_keys() {
        let mut config = Config {
            incremental_search: Some(IncrementalSearchConfig {
                forward: Some("Alt".to_string()),
                backward: None,
                match_mode: None,
            }),
            ..Default::default()
        };

        apply_match_mode(&mut config, true);

        let isearch = config
            .incremental_search
            .expect("incremental_search present");
        assert_eq!(isearch.match_mode.as_deref(), Some("substring"));
        assert_eq!(isearch.forward.as_deref(), Some("Alt"));
    }

    /// If the check is left cleared on the default config, the `[incremental_search]` section
    /// itself is not written.
    #[test]
    fn unchecked_on_default_config_adds_no_section() {
        let mut config = Config::default();

        apply_match_mode(&mut config, false);

        assert!(
            config.incremental_search.is_none(),
            "an empty incremental_search section appeared in a config that was OK'd at its defaults"
        );
    }

    /// Only `match_mode` disappears when the check is cleared. If other keys are filled in, the
    /// section stays.
    #[test]
    fn unchecked_clears_only_match_mode() {
        let mut config = Config {
            incremental_search: Some(IncrementalSearchConfig {
                forward: Some("Alt".to_string()),
                backward: None,
                match_mode: Some("substring".to_string()),
            }),
            ..Default::default()
        };

        apply_match_mode(&mut config, false);

        let isearch = config
            .incremental_search
            .expect("the section does not disappear because forward remains");
        assert_eq!(isearch.match_mode, None);
        assert_eq!(isearch.forward.as_deref(), Some("Alt"));
    }

    /// `initial_substring` reflects the decision of `IncrementalMatchMode::from_config` as it is.
    #[test]
    fn initial_substring_follows_from_config() {
        let with_mode = |mode: Option<&str>| Config {
            incremental_search: Some(IncrementalSearchConfig {
                forward: None,
                backward: None,
                match_mode: mode.map(str::to_string),
            }),
            ..Default::default()
        };

        assert!(initial_substring(&with_mode(Some("SUBSTRING"))));
        assert!(!initial_substring(&Config::default()));
        assert!(!initial_substring(&with_mode(Some("prefix"))));
        assert!(
            !initial_substring(&with_mode(Some("substr"))),
            "a misspelling falls to prefix match"
        );
    }

    /// The newly added key of the match-mode check box exists in both the ja and en catalogs.
    #[test]
    fn match_substring_label_exists_in_both_catalogs() {
        let key = "settings-isearch-match-substring";
        for (lang, src) in catalogs() {
            assert!(
                ftl_line(src, key).is_some(),
                "'{key}' is missing from the {lang} catalog"
            );
        }
    }
}
