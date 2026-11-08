//! The "File operations > Virtual Trash" panel (#1434 / #2715). It decides the number of days to
//! keep items deleted on a destination without a Recycle Bin, and the upper limit of the size that
//! can be set aside by one deletion.
//!
//! It touches the **same `[file_operations]` section** as
//! [`panel_file_operations`](super::panel_file_operations), so the write-back is
//! clone-modify-write (the convention of [`SettingsPanel::write_to_config`]) and rewrites only the
//! 2 keys this panel owns.
//!
//! The numeric fields reject non-digits with `ES_NUMBER` and clamp, before saving, to the same
//! range as [`Config::virtual_trash_days`] / [`Config::virtual_trash_max_bytes`] — **never let the
//! saved value and the value that actually takes effect drift apart**. A blank, and input that
//! contains non-digits, is `None` (no key is written = the default). An overflow of digits only is
//! saturated to the upper limit. A `0` for the days is a separate choice, "not used", so it is
//! written as `Some(0)`.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_NUMBER, GetWindowTextLengthW, GetWindowTextW, WINDOW_STYLE, WS_BORDER,
    WS_CHILD, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, DEFAULT_VIRTUAL_TRASH_DAYS, DEFAULT_VIRTUAL_TRASH_MAX_MB,
    MAX_VIRTUAL_TRASH_DAYS, MAX_VIRTUAL_TRASH_MAX_MB,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;

use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into a band of one hundred per panel (the 3400s are Attention).
pub const ID_VTRASH_DESC: i32 = 3500;
pub const ID_VTRASH_DAYS_LABEL: i32 = 3501;
pub const ID_VTRASH_DAYS_EDIT: i32 = 3502;
pub const ID_VTRASH_DAYS_DESC: i32 = 3503;
pub const ID_VTRASH_MAX_LABEL: i32 = 3504;
pub const ID_VTRASH_MAX_EDIT: i32 = 3505;
pub const ID_VTRASH_MAX_DESC: i32 = 3506;

// The line pitch is 20px at 96dpi. **Do not decide by looking only at ja** — even for the same
// text en overflows first (a shape stepped on twice in #1448), so the label heights are checked
// against the text of every catalog, measured with the real fonts. It stops short of the
// bottom of the content frame (`CONTENT_BOTTOM`).
//
// Page description: 5 lines (100px).
const DESC: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 100);
const DAYS_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 120, CONTENT_W, 20);
const DAYS_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 142, 120, 24);
// Days description: 5 lines (100px).
const DAYS_DESC: (i32, i32, i32, i32) = (CONTENT_X, 172, CONTENT_W, 100);
const MAX_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 280, CONTENT_W, 20);
const MAX_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 302, 120, 24);
// Limit description: about 200 en characters = about 4 lines. The frame is 100px (5 lines) and the
// bottom edge is 432. **Do not lengthen the text of any description** — only 22px is left below
// (`CONTENT_BOTTOM` is 454).
const MAX_DESC: (i32, i32, i32, i32) = (CONTENT_X, 332, CONTENT_W, 100);

const ALL_IDS: [i32; 7] = [
    ID_VTRASH_DESC,
    ID_VTRASH_DAYS_LABEL,
    ID_VTRASH_DAYS_EDIT,
    ID_VTRASH_DAYS_DESC,
    ID_VTRASH_MAX_LABEL,
    ID_VTRASH_MAX_EDIT,
    ID_VTRASH_MAX_DESC,
];

/// The panel of the Virtual Trash category.
pub struct VirtualTrashPanel {
    container: HWND,
    days: HWND,
    max_mb: HWND,
}

/// The initial value shown in the numeric input field. `None` (left at the default) is blank.
fn number_text<T: ToString>(value: Option<T>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

/// Turns the entered number of days to keep into the form to be saved. `0` is kept as "not used".
fn clamp_days(typed: Option<u32>) -> Option<u32> {
    typed.map(|days| days.min(MAX_VIRTUAL_TRASH_DAYS))
}

/// Turns the entered limit (MB) into the form to be saved. The same range as
/// `AppConfig::virtual_trash_max_bytes`.
fn clamp_max_mb(typed: Option<u64>) -> Option<u64> {
    typed.map(|mb| mb.clamp(1, MAX_VIRTUAL_TRASH_MAX_MB))
}

/// Turns the string in the input field into a number. A blank, and input containing non-digits
/// (a paste), is `None`.
///
/// **An overflow of digits only is saturated to `saturated`.** If it fell to `None` (= the
/// default), a user who typed a value larger than the limit would be silently returned to the
/// default of 7 days by one extra digit, and the size of the input and the value that takes effect
/// would no longer be monotonic. If saturated, the later clamp turns it into the upper limit.
fn parse_number<T: std::str::FromStr>(text: &str, saturated: T) -> Option<T> {
    if text.is_empty() {
        return None;
    }
    match text.parse::<T>() {
        Ok(v) => Some(v),
        Err(_) if text.bytes().all(|b| b.is_ascii_digit()) => Some(saturated),
        Err(_) => None,
    }
}

/// Reads the numeric input field. The rules are in [`parse_number`].
fn read_number<T: std::str::FromStr>(hwnd: HWND, saturated: T) -> Option<T> {
    parse_number(&read_edit(hwnd), saturated)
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

/// Creates the controls of the Virtual Trash panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    let file_operations = config.file_operations.clone().unwrap_or_default();

    let label = |text: String, r: (i32, i32, i32, i32), id: i32| -> anyhow::Result<HWND> {
        ControlBuilder::new(parent, dpi)
            .text(&text)
            .rect(r.0, r.1, r.2, r.3)
            .id(id)
            .build()
    };
    let edit = |text: String, r: (i32, i32, i32, i32), id: i32| -> anyhow::Result<HWND> {
        ControlBuilder::new(parent, dpi)
            .class(w!("EDIT"))
            .text(&text)
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WINDOW_STYLE(ES_NUMBER as u32)
                    | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            )
            .rect(r.0, r.1, r.2, r.3)
            .id(id)
            .build()
    };

    label(
        crate::fl!("settings-virtual-trash-description"),
        DESC,
        ID_VTRASH_DESC,
    )?;
    label(
        crate::fl!("settings-virtual-trash-days-label"),
        DAYS_LABEL,
        ID_VTRASH_DAYS_LABEL,
    )?;
    let days = edit(
        number_text(file_operations.virtual_trash_days),
        DAYS_EDIT,
        ID_VTRASH_DAYS_EDIT,
    )?;
    label(
        crate::fl!(
            "settings-virtual-trash-days-description",
            default = DEFAULT_VIRTUAL_TRASH_DAYS.to_string(),
            max = MAX_VIRTUAL_TRASH_DAYS.to_string()
        ),
        DAYS_DESC,
        ID_VTRASH_DAYS_DESC,
    )?;
    label(
        crate::fl!("settings-virtual-trash-max-label"),
        MAX_LABEL,
        ID_VTRASH_MAX_LABEL,
    )?;
    let max_mb = edit(
        number_text(file_operations.virtual_trash_max_mb),
        MAX_EDIT,
        ID_VTRASH_MAX_EDIT,
    )?;
    label(
        crate::fl!(
            "settings-virtual-trash-max-description",
            default = DEFAULT_VIRTUAL_TRASH_MAX_MB.to_string(),
            max = MAX_VIRTUAL_TRASH_MAX_MB.to_string()
        ),
        MAX_DESC,
        ID_VTRASH_MAX_DESC,
    )?;

    DialogHelper::apply_font_to_controls(parent, &ALL_IDS, h_font);

    Ok(Box::new(VirtualTrashPanel {
        container: parent,
        days,
        max_mb,
    }))
}

impl SettingsPanel for VirtualTrashPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        // clone-modify-write (the convention of `SettingsPanel::write_to_config`). Other keys are
        // not touched.
        let mut file_operations = config.file_operations.clone().unwrap_or_default();
        file_operations.virtual_trash_days = clamp_days(read_number(self.days, u32::MAX));
        file_operations.virtual_trash_max_mb = clamp_max_mb(read_number(self.max_mb, u64::MAX));
        config.file_operations = Some(file_operations);
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };
        unsafe {
            for (id, r) in [
                (ID_VTRASH_DESC, DESC),
                (ID_VTRASH_DAYS_LABEL, DAYS_LABEL),
                (ID_VTRASH_DAYS_EDIT, DAYS_EDIT),
                (ID_VTRASH_DAYS_DESC, DAYS_DESC),
                (ID_VTRASH_MAX_LABEL, MAX_LABEL),
                (ID_VTRASH_MAX_EDIT, MAX_EDIT),
                (ID_VTRASH_MAX_DESC, MAX_DESC),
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
        DialogHelper::apply_font_to_controls(self.container, &ALL_IDS, font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::FileOperationsConfig;
    use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowTextW;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_label_fits_in_every_catalog(
            "settings-virtual-trash-description",
            DESC.2,
            DESC.3,
        );
        lc::assert_line_fits_in_every_catalog("settings-virtual-trash-days-label", DAYS_LABEL.2, 0);
        lc::assert_label_fits_in_every_catalog(
            "settings-virtual-trash-days-description",
            DAYS_DESC.2,
            DAYS_DESC.3,
        );
        lc::assert_line_fits_in_every_catalog("settings-virtual-trash-max-label", MAX_LABEL.2, 0);
        lc::assert_label_fits_in_every_catalog(
            "settings-virtual-trash-max-description",
            MAX_DESC.2,
            MAX_DESC.3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            DESC, DAYS_LABEL, DAYS_EDIT, DAYS_DESC, MAX_LABEL, MAX_EDIT, MAX_DESC,
        ]);
    }

    fn with_days(days: Option<u32>) -> Config {
        Config {
            file_operations: Some(FileOperationsConfig {
                virtual_trash_days: days,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn with_mb(mb: Option<u64>) -> Config {
        Config {
            file_operations: Some(FileOperationsConfig {
                virtual_trash_max_mb: mb,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// A blank means "write no key" = the default of 7 days. `0` **is written** — "not used" is a
    /// choice separate from the default, so folding it into the same `None` would leave the user
    /// unable to choose it.
    #[test]
    fn an_empty_field_is_absent_but_zero_days_is_saved() {
        assert_eq!(clamp_days(None), None);
        assert_eq!(clamp_days(Some(0)), Some(0));
        assert_eq!(with_days(clamp_days(None)).virtual_trash_days(), 7);
        assert_eq!(with_days(clamp_days(Some(0))).virtual_trash_days(), 0);
    }

    /// The result of interpreting the saved value on the reading side
    /// (`AppConfig::virtual_trash_*`) matches the result of interpreting the typed value as it
    /// is, and the saved value itself is within range. If they drift apart, the behavior cannot be
    /// explained even by looking at the settings file.
    #[test]
    fn the_saved_value_resolves_like_the_typed_one() {
        for v in [0u32, 1, 7, 3650, 3651, u32::MAX] {
            let saved = clamp_days(Some(v)).unwrap();
            assert!(saved <= MAX_VIRTUAL_TRASH_DAYS, "days {v} -> {saved}");
            assert_eq!(
                with_days(Some(saved)).virtual_trash_days(),
                with_days(Some(v)).virtual_trash_days(),
                "days {v}"
            );
        }
        for v in [0u64, 1, 1024, 1_048_576, 1_048_577, u64::MAX] {
            let saved = clamp_max_mb(Some(v)).unwrap();
            assert!(
                (1..=MAX_VIRTUAL_TRASH_MAX_MB).contains(&saved),
                "mb {v} -> {saved}"
            );
            assert_eq!(
                with_mb(Some(saved)).virtual_trash_max_bytes(),
                with_mb(Some(v)).virtual_trash_max_bytes(),
                "mb {v}"
            );
        }
    }

    /// The initial display is the saved value as it is. If a blank and `0` cannot be told apart,
    /// merely opening and closing returns "not used" to the default.
    #[test]
    fn the_field_shows_the_saved_value_verbatim() {
        assert_eq!(number_text::<u32>(None), "");
        assert_eq!(number_text(Some(0u32)), "0");
        assert_eq!(number_text(Some(3650u32)), "3650");
        assert_eq!(number_text(Some(1_048_576u64)), "1048576");
    }

    /// Writes only its own 2 keys and leaves the other keys. An overflow of digits only saturates
    /// to the upper limit.
    #[test]
    fn write_to_config_touches_only_its_own_keys() {
        let host = PanelHost::visible();
        let mut config = Config {
            file_operations: Some(FileOperationsConfig {
                copy_acl: Some("preserve".to_string()),
                virtual_trash_days: Some(0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let panel = create(host.container(), HFONT::default(), 96, &config)
            .expect("cannot create the Virtual Trash panel");

        let days = host.control(ID_VTRASH_DAYS_EDIT);
        let max = host.control(ID_VTRASH_MAX_EDIT);
        assert_eq!(read_edit(days), "0");
        assert_eq!(read_edit(max), "");

        unsafe {
            let _ = SetWindowTextW(days, w!("30"));
            let _ = SetWindowTextW(max, w!("99999999999999999999"));
        }
        panel.write_to_config(&mut config);

        let saved = config.file_operations.expect("file_operations disappeared");
        assert_eq!(saved.virtual_trash_days, Some(30));
        assert_eq!(saved.virtual_trash_max_mb, Some(MAX_VIRTUAL_TRASH_MAX_MB));
        assert_eq!(saved.copy_acl.as_deref(), Some("preserve"));
    }

    /// An overflow of digits only gives the saturated value; input containing non-digits and a
    /// blank are `None`. If the overflow fell to `None`, typing just one digit beyond the limit
    /// would silently return to the default (7 days).
    #[test]
    fn digit_overflow_saturates_instead_of_falling_back_to_the_default() {
        assert_eq!(parse_number("", u32::MAX), None);
        assert_eq!(parse_number("12a", u32::MAX), None);
        assert_eq!(parse_number("30", u32::MAX), Some(30));
        assert_eq!(parse_number("42949672950", u32::MAX), Some(u32::MAX));
        assert_eq!(
            clamp_days(parse_number("42949672950", u32::MAX)),
            Some(MAX_VIRTUAL_TRASH_DAYS)
        );
        assert_eq!(
            clamp_max_mb(parse_number("99999999999999999999", u64::MAX)),
            Some(MAX_VIRTUAL_TRASH_MAX_MB)
        );
    }
}
