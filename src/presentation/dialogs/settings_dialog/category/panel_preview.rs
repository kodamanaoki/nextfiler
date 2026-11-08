//! The "View > Preview" panel (#1471). It gathers the behavior of the preview pane.
//!
//! - Whether advancing through files in the preview continues into the neighboring folder (#1408)
//! - The slideshow's automatic advance interval (#2015)
//! - The exclude patterns for files that are not loaded automatically (#1471)
//!
//! The first two were in the "View" panel, but it had no room left to add the exclude field, so
//! they were moved here together.

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_NUMBER, ES_WANTRETURN, SendMessageW,
    WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::domain::config::{
    AppConfig as Config, DEFAULT_SLIDESHOW_INTERVAL_SECS, MAX_SLIDESHOW_INTERVAL_SECS,
    MIN_SLIDESHOW_INTERVAL_SECS,
};
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::layout_constants::LABEL_LINE_H;
use crate::presentation::dialogs::settings_dialog::category::executable_prefix::read_edit;
use crate::presentation::dialogs::settings_dialog::layout::{
    CONTENT_W, CONTENT_X, scale_to_dpi as s,
};
use crate::presentation::dialogs::settings_dialog::panel::SettingsPanel;

// Control ids are split into one band of 100 per panel (the 3200s are the preview).
pub const ID_CHECK_PREVIEW_ADVANCE_ACROSS_FOLDERS: i32 = 3200;
pub const ID_LABEL_PREVIEW_SLIDESHOW_INTERVAL: i32 = 3201;
pub const ID_EDIT_PREVIEW_SLIDESHOW_INTERVAL: i32 = 3202;
pub const ID_LABEL_PREVIEW_EXCLUDES: i32 = 3203;
pub const ID_EDIT_PREVIEW_EXCLUDES: i32 = 3204;

// The rectangle of each row (in 96 dpi units, `(x, y, width, height)`). **`create` and
// `reposition` look only at this table** (this avoids the breakage on a DPI change that coordinates
// written twice caused in the old "View" panel, #1505).
const ROW_ADVANCE_ACROSS_FOLDERS: (i32, i32, i32, i32) = (CONTENT_X, 12, CONTENT_W, 24);
const ROW_SLIDESHOW_INTERVAL_LABEL: (i32, i32, i32, i32) = (CONTENT_X, 43, CONTENT_W, 40);
const ROW_SLIDESHOW_INTERVAL_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 87, 120, 24);
// A description that wraps. Its height is an integer multiple of `LABEL_LINE_H`, decided by the
// **bulkiest language** (`the_labels_fit_in_every_catalog` measures every catalog).
const ROW_EXCLUDES_DESC: (i32, i32, i32, i32) = (CONTENT_X, 127, CONTENT_W, LABEL_LINE_H * 5);
// A multi-line input, one pattern per line. It ends at the bottom of the content frame
// (`CONTENT_BOTTOM`).
const ROW_EXCLUDES_EDIT: (i32, i32, i32, i32) = (CONTENT_X, 231, CONTENT_W, 223);

/// The rectangles of the rows in creation order. `reposition` pairs them with
/// [`PreviewPanel::controls_in_row_order`] as an **array of the same length**, so growing only
/// one of them does not compile.
const ROWS: [(i32, i32, i32, i32); 5] = [
    ROW_ADVANCE_ACROSS_FOLDERS,
    ROW_SLIDESHOW_INTERVAL_LABEL,
    ROW_SLIDESHOW_INTERVAL_EDIT,
    ROW_EXCLUDES_DESC,
    ROW_EXCLUDES_EDIT,
];

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BM_SETCHECK: u32 = 0x00F1;
const BM_GETCHECK: u32 = 0x00F0;
const BST_CHECKED: usize = 1;
const BST_UNCHECKED: usize = 0;

/// The controls the font is applied to. The labels are included.
const PREVIEW_IDS: [i32; ROWS.len()] = [
    ID_CHECK_PREVIEW_ADVANCE_ACROSS_FOLDERS,
    ID_LABEL_PREVIEW_SLIDESHOW_INTERVAL,
    ID_EDIT_PREVIEW_SLIDESHOW_INTERVAL,
    ID_LABEL_PREVIEW_EXCLUDES,
    ID_EDIT_PREVIEW_EXCLUDES,
];

/// The panel of the Preview category. It holds whether advancing through files crosses folders
/// (#1408), the slideshow interval (#2015) and the exclude patterns for automatic loading (#1471).
pub struct PreviewPanel {
    container: HWND,
    advance_across_folders: HWND,
    slideshow_interval_label: HWND,
    slideshow_interval: HWND,
    excludes_label: HWND,
    excludes: HWND,
}

/// Turns the exclude patterns into text with one entry per line. The lines of a multi-line `EDIT`
/// are separated by CRLF.
fn excludes_to_text(excludes: Option<&Vec<String>>) -> String {
    excludes.map(|v| v.join("\r\n")).unwrap_or_default()
}

/// Turns text with one entry per line back into an array of exclude patterns. Empty lines and
/// leading and trailing whitespace are dropped.
///
/// Even when nothing is left, it writes out `Some(vec![])` (the same as `panel_watch`). With
/// `None`, `skip_serializing_if = "Option::is_none"` removes the key altogether, and "everything
/// was deleted" can no longer be told from "never written".
fn text_to_excludes(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Creates the controls of the preview panel.
pub fn create(
    parent: HWND,
    h_font: HFONT,
    dpi: u32,
    config: &Config,
) -> anyhow::Result<Box<dyn SettingsPanel>> {
    // Whether advancing through files in the preview continues into the neighboring folder (#1408).
    let advance_across_folders = ControlBuilder::new(parent, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!(
            "settings-display-preview-advance-across-folders"
        ))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX))
        .rect(
            ROW_ADVANCE_ACROSS_FOLDERS.0,
            ROW_ADVANCE_ACROSS_FOLDERS.1,
            ROW_ADVANCE_ACROSS_FOLDERS.2,
            ROW_ADVANCE_ACROSS_FOLDERS.3,
        )
        .id(ID_CHECK_PREVIEW_ADVANCE_ACROSS_FOLDERS)
        .build()?;

    // The slideshow's automatic advance interval (seconds, #2015). The same shape as the threshold
    // input field of `panel_editor.rs` (a label + an `EDIT`, `ES_NUMBER`). A blank field falls
    // back to the default.
    let slideshow_interval_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!(
            "settings-display-preview-slideshow-interval",
            default = DEFAULT_SLIDESHOW_INTERVAL_SECS.to_string()
        ))
        .rect(
            ROW_SLIDESHOW_INTERVAL_LABEL.0,
            ROW_SLIDESHOW_INTERVAL_LABEL.1,
            ROW_SLIDESHOW_INTERVAL_LABEL.2,
            ROW_SLIDESHOW_INTERVAL_LABEL.3,
        )
        .id(ID_LABEL_PREVIEW_SLIDESHOW_INTERVAL)
        .build()?;

    // The initial text follows the same rule as `panel_editor::threshold_text` (`None` is blank).
    let slideshow_interval_text = config
        .preview
        .as_ref()
        .and_then(|c| c.slideshow_interval_secs)
        .map(|v| v.to_string())
        .unwrap_or_default();
    let slideshow_interval = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&slideshow_interval_text)
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WINDOW_STYLE(ES_NUMBER as u32)
                | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        )
        .rect(
            ROW_SLIDESHOW_INTERVAL_EDIT.0,
            ROW_SLIDESHOW_INTERVAL_EDIT.1,
            ROW_SLIDESHOW_INTERVAL_EDIT.2,
            ROW_SLIDESHOW_INTERVAL_EDIT.3,
        )
        .id(ID_EDIT_PREVIEW_SLIDESHOW_INTERVAL)
        .build()?;

    // The exclude patterns for files that are not loaded automatically (#1471).
    let excludes_label = ControlBuilder::new(parent, dpi)
        .text(&crate::fl!("settings-preview-excludes-desc"))
        .rect(
            ROW_EXCLUDES_DESC.0,
            ROW_EXCLUDES_DESC.1,
            ROW_EXCLUDES_DESC.2,
            ROW_EXCLUDES_DESC.3,
        )
        .id(ID_LABEL_PREVIEW_EXCLUDES)
        .build()?;

    let excludes = ControlBuilder::new(parent, dpi)
        .class(w!("EDIT"))
        .text(&excludes_to_text(
            config.preview.as_ref().and_then(|c| c.excludes.as_ref()),
        ))
        // Without ES_WANTRETURN, Enter goes to the default button (OK) and a line break cannot be
        // typed.
        .style(
            WS_CHILD
                | WS_VISIBLE
                | WS_BORDER
                | WS_VSCROLL
                | WINDOW_STYLE(ES_MULTILINE as u32)
                | WINDOW_STYLE(ES_WANTRETURN as u32)
                | WINDOW_STYLE(ES_AUTOVSCROLL as u32),
        )
        .rect(
            ROW_EXCLUDES_EDIT.0,
            ROW_EXCLUDES_EDIT.1,
            ROW_EXCLUDES_EDIT.2,
            ROW_EXCLUDES_EDIT.3,
        )
        .id(ID_EDIT_PREVIEW_EXCLUDES)
        .build()?;

    // #1408: off by default. An old config without a `[preview]` section also opens unchecked.
    let advance_check = if config.preview_advance_across_folders() {
        BST_CHECKED
    } else {
        BST_UNCHECKED
    };
    unsafe {
        SendMessageW(
            advance_across_folders,
            BM_SETCHECK,
            Some(WPARAM(advance_check)),
            Some(LPARAM(0)),
        );
    }

    DialogHelper::apply_font_to_controls(parent, &PREVIEW_IDS, h_font);

    Ok(Box::new(PreviewPanel {
        container: parent,
        advance_across_folders,
        slideshow_interval_label,
        slideshow_interval,
        excludes_label,
        excludes,
    }))
}

impl PreviewPanel {
    /// The controls in creation order, in 1:1 correspondence with `ROWS`.
    ///
    /// The length is fixed to that of `ROWS`, so adding a row and fixing only one of the two does
    /// not compile (pairing them with `zip` would silently drop the tail).
    fn controls_in_row_order(&self) -> [HWND; ROWS.len()] {
        [
            self.advance_across_folders,
            self.slideshow_interval_label,
            self.slideshow_interval,
            self.excludes_label,
            self.excludes,
        ]
    }

    fn is_checked(hwnd: HWND) -> bool {
        let r =
            unsafe { SendMessageW(hwnd, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 as usize };
        r == BST_CHECKED
    }
}

impl SettingsPanel for PreviewPanel {
    fn container(&self) -> HWND {
        self.container
    }

    fn write_to_config(&self, config: &mut Config) {
        write_preview_advance_across_folders(config, Self::is_checked(self.advance_across_folders));
        write_preview_slideshow_interval(
            config,
            clamp_slideshow_interval(read_number(self.slideshow_interval)),
        );
        write_preview_excludes(config, text_to_excludes(&read_edit(self.excludes)));
    }

    fn reposition(&self, dpi: u32) {
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
        unsafe {
            // The coordinates come from the same table (`ROWS`) as in `create`.
            for (hwnd, r) in self.controls_in_row_order().into_iter().zip(ROWS) {
                let _ = SetWindowPos(
                    hwnd,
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

    fn apply_font(&self, font: HFONT) {
        DialogHelper::apply_font_to_controls(self.container, &PREVIEW_IDS, font);
    }
}

/// Writes the check state of whether advancing through files in the preview continues into the
/// neighboring folder (#1408) to the config.
///
/// As with dimming (#1429), the instant filter (#1442) and always-on auto-fit (#1829), the
/// **default side (off) is written explicitly too**. Otherwise, after turning it on and then back
/// off, `advance_across_folders = true` would remain, and advancing would keep crossing folders
/// even though the setting was turned off.
///
/// It is split out of `write_to_config` so that this rule can be pinned without creating controls.
fn write_preview_advance_across_folders(config: &mut Config, checked: bool) {
    config
        .preview
        .get_or_insert_with(Default::default)
        .advance_across_folders = Some(checked);
}

/// Writes the slideshow's automatic advance interval (seconds, #2015) to the config.
///
/// `None` (blank) **removes the key** and falls back to the default (unlike the group of check
/// boxes, the default side does not need to be written explicitly — the reader simply falls to the
/// clamped default, and there is no shape in which an old value survives). The `[preview]` section
/// is handled with `get_or_insert_with`, so `advance_across_folders` in the same section is not
/// collateral damage.
fn write_preview_slideshow_interval(config: &mut Config, value: Option<i64>) {
    config
        .preview
        .get_or_insert_with(Default::default)
        .slideshow_interval_secs = value;
}

/// Writes the exclude patterns (#1471) to the config. Even when empty it is `Some(vec![])` (see
/// [`text_to_excludes`]). The `[preview]` section is handled with `get_or_insert_with`, so the
/// other fields are not collateral damage.
fn write_preview_excludes(config: &mut Config, excludes: Vec<String>) {
    config.preview.get_or_insert_with(Default::default).excludes = Some(excludes);
}

/// Clamps on the write side as well, so that the stored value matches the value that actually takes
/// effect (the same range as
/// [`AppConfig::preview_slideshow_interval_secs`](Config::preview_slideshow_interval_secs)). The
/// clamp on the read side stays too, to protect a hand-written config. Without the write-side
/// clamp, a user who typed `99999` and saved would keep seeing `99999` in the field the next time
/// it opens, and could not tell that it actually runs at 3600 seconds (the same reason and the
/// same shape as `panel_editor::clamp_threshold`).
///
/// It is placed outside `write_to_config` because `write_to_config` requires an HWND and cannot be
/// called from a test (if it sat inside, the test would have to copy the rounding, and would stay
/// green even with the implementation's clamp removed).
fn clamp_slideshow_interval(typed: Option<i64>) -> Option<i64> {
    typed.map(|secs| secs.clamp(MIN_SLIDESHOW_INTERVAL_SECS, MAX_SLIDESHOW_INTERVAL_SECS))
}

/// Reads a numeric input field. A blank field is `None` (left at the default), and input that
/// cannot be read as a number also falls to `None`.
///
/// The same rule as the function of the same name in `panel_editor.rs` (`ES_NUMBER` rejects
/// anything but digits, so the only non-numeric input that gets here is effectively "blank" and
/// overflow). The function in `panel_editor` is private, so it is duplicated here.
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
    use crate::domain::config::PreviewConfig;

    /// Every fixed message of this panel fits its control in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). The text is measured, not estimated.
    #[test]
    fn the_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;

        lc::assert_check_fits_in_every_catalog(
            "settings-display-preview-advance-across-folders",
            ROW_ADVANCE_ACROSS_FOLDERS.2,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-display-preview-slideshow-interval",
            ROW_SLIDESHOW_INTERVAL_LABEL.2,
            ROW_SLIDESHOW_INTERVAL_LABEL.3,
        );
        lc::assert_label_fits_in_every_catalog(
            "settings-preview-excludes-desc",
            ROW_EXCLUDES_DESC.2,
            ROW_EXCLUDES_DESC.3,
        );
    }

    /// No two controls of the panel overlap, so a row moved down for a taller text cannot sit on
    /// the next one.
    #[test]
    fn the_controls_do_not_overlap() {
        crate::presentation::dialogs::layout_constants::assert_controls_do_not_overlap(&[
            ROW_ADVANCE_ACROSS_FOLDERS,
            ROW_SLIDESHOW_INTERVAL_LABEL,
            ROW_SLIDESHOW_INTERVAL_EDIT,
            ROW_EXCLUDES_DESC,
            ROW_EXCLUDES_EDIT,
        ]);
    }

    /// The rows do not overlap, are stacked from top to bottom in creation order, and fit inside
    /// the panel.
    ///
    /// The creation order is the Tab order as it is, so **if y is not monotonically increasing, Tab
    /// jumps up and down the screen**. The count is matched against `PREVIEW_IDS`, so this also
    /// fails when a control is added and forgotten in `ROWS`.
    #[test]
    fn the_rows_stack_without_overlapping_inside_the_panel() {
        use crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM;

        assert_eq!(
            ROWS.len(),
            PREVIEW_IDS.len(),
            "the row table and the font targets disagree (a control was added but not put in one)"
        );

        let mut previous_bottom = 0;
        for (index, &(x, y, width, height)) in ROWS.iter().enumerate() {
            assert_eq!(x, 16, "row {index}: the left edge is aligned");
            assert!(width > 0 && height > 0, "row {index}: the size is 0");
            assert!(
                y >= previous_bottom,
                "row {index}: y={y} overlaps the bottom edge {previous_bottom} of the previous row"
            );
            previous_bottom = y + height;
        }
        assert!(
            previous_bottom <= CONTENT_BOTTOM,
            "the bottom edge {previous_bottom} exceeds the panel height {CONTENT_BOTTOM}"
        );
    }

    /// The exclude patterns do not change when they go through the field's text. Values that
    /// contain backslashes, such as `\\*` and `L:\*`, are not broken. Blank lines and leading and
    /// trailing whitespace are dropped.
    #[test]
    fn excludes_round_trip_through_the_edit_text() {
        let excludes = vec![r"\\*".to_string(), r"L:\*".to_string(), "*.iso".to_string()];
        let text = excludes_to_text(Some(&excludes));
        assert_eq!(text_to_excludes(&text), excludes);

        assert_eq!(
            text_to_excludes("  \\\\*  \r\n\r\n\t*.pdf\t\r\n   \r\n"),
            vec![r"\\*".to_string(), "*.pdf".to_string()],
            "blank lines and leading and trailing whitespace are dropped"
        );
        assert_eq!(excludes_to_text(None), "");
        assert!(text_to_excludes("").is_empty());
    }

    /// Writing the excludes does not take the other fields of the same `[preview]` down with it.
    /// Fails when: the write recreates `[preview]` and erases the others. A blank is
    /// `Some(vec![])`.
    #[test]
    fn writing_excludes_keeps_the_other_preview_fields() {
        let mut config = Config {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(true),
                slideshow_interval_secs: Some(9),
                excludes: None,
            }),
            ..Default::default()
        };

        write_preview_excludes(&mut config, vec![r"\\*".to_string()]);
        let preview = config.preview.as_ref().expect("[preview] remains");
        assert_eq!(preview.excludes, Some(vec![r"\\*".to_string()]));
        assert_eq!(preview.advance_across_folders, Some(true));
        assert_eq!(preview.slideshow_interval_secs, Some(9));

        write_preview_excludes(&mut config, Vec::new());
        let preview = config.preview.as_ref().expect("[preview] remains");
        assert_eq!(
            preview.excludes,
            Some(Vec::new()),
            "the everything-deleted state stays as empty, not None"
        );
        assert_eq!(preview.advance_across_folders, Some(true));
        assert_eq!(preview.slideshow_interval_secs, Some(9));
    }

    /// #1408: A setting turned back off is written out as `Some(false)`. If the key were removed,
    /// the old `true` would survive and advancing would keep crossing folders even though the
    /// setting was turned off.
    #[test]
    fn turning_the_preview_crossing_off_writes_false_instead_of_dropping_the_key() {
        let mut config = Config {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };

        write_preview_advance_across_folders(&mut config, false);

        assert_eq!(
            config
                .preview
                .as_ref()
                .expect("[preview] remains")
                .advance_across_folders,
            Some(false)
        );
        assert!(!config.preview_advance_across_folders());
    }

    /// #1408: Even for an old config without a `[preview]` section, turning it on creates the
    /// section along with it.
    #[test]
    fn turning_the_preview_crossing_on_creates_the_section() {
        let mut config = Config::default();

        write_preview_advance_across_folders(&mut config, true);

        assert!(config.preview_advance_across_folders());
    }

    /// #2015: The clamp on the write side. A blank stays at the default, and an out-of-range value
    /// goes to 1 to 3600, the same as on the read side. **Fails if the implementation's clamp is
    /// removed** (`Some(99_999)` is returned as it is).
    #[test]
    fn the_slideshow_interval_is_clamped_on_write() {
        assert_eq!(
            clamp_slideshow_interval(None),
            None,
            "a blank stays at the default"
        );
        assert_eq!(clamp_slideshow_interval(Some(5)), Some(5));
        assert_eq!(
            clamp_slideshow_interval(Some(0)),
            Some(MIN_SLIDESHOW_INTERVAL_SECS),
            "0 goes to the lower bound"
        );
        assert_eq!(
            clamp_slideshow_interval(Some(-3)),
            Some(MIN_SLIDESHOW_INTERVAL_SECS),
            "a negative number goes to the lower bound"
        );
        assert_eq!(
            clamp_slideshow_interval(Some(99_999)),
            Some(MAX_SLIDESHOW_INTERVAL_SECS),
            "exceeding the upper bound goes to the upper bound (the stored value matches the effective one)"
        );
    }

    /// #2015: A blank is `None` (falls back to the default), and a number is written out as typed.
    /// Neither takes `advance_across_folders` down with it.
    #[test]
    fn a_blank_interval_writes_none_and_a_number_writes_the_number() {
        let mut config = Config {
            preview: Some(PreviewConfig {
                advance_across_folders: Some(true),
                slideshow_interval_secs: Some(99),
                excludes: None,
            }),
            ..Default::default()
        };

        write_preview_slideshow_interval(&mut config, None);
        let preview = config.preview.as_ref().expect("[preview] remains");
        assert_eq!(preview.slideshow_interval_secs, None);
        assert_eq!(
            preview.advance_across_folders,
            Some(true),
            "the advance setting is not taken down with it"
        );

        write_preview_slideshow_interval(&mut config, Some(7));
        let preview = config.preview.as_ref().expect("[preview] remains");
        assert_eq!(preview.slideshow_interval_secs, Some(7));
        assert_eq!(
            preview.advance_across_folders,
            Some(true),
            "the advance setting is not taken down with it"
        );
    }
}
