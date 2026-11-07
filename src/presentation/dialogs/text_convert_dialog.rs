//! The dialog for the batch conversion of the character encoding and line endings of text
//! (#1369).
//!
//! It lists the results that `AnalyzeTextJob` has finished detecting, and asks for the correction
//! of the source (for the selected rows), the target, the line endings, and whether to keep a
//! `.bak`. Reading and writing are not done here (both the detection and the conversion are done
//! by the job in the background).
//!
//! The "Status" column is a **forecast**, and the final decision is made again by the conversion
//! job from the original bytes (`plan_conversion`). The BOM and the line endings of a row whose
//! source was specified by hand are inferred only from the head [`SAMPLE_BYTES`], so they can be
//! wrong — therefore the forecast of such a row is always "Convert", and a row that has a source is
//! handed to the job even when the forecast is "Unchanged", leaving it to the job to decide
//! whether it is really unchanged.
//!
//! The chosen settings are not saved, and every time it starts from the defaults (UTF-8, line
//! endings kept as is, `.bak` kept) — the same decision as the creation of a checksum file (#1391),
//! because it is an operation where the target is chosen again for each set of files.
//!
//! [`SAMPLE_BYTES`]: crate::application::text_convert::SAMPLE_BYTES

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_INSERTITEMW,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVN_ITEMCHANGED, LVNI_SELECTED,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, NMHDR, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL,
    CBN_SELCHANGE, CBS_DROPDOWNLIST, GetDlgItem, SM_CXVSCROLL, SendMessageW, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{HSTRING, w};

use crate::application::preview::TextEncoding;
use crate::application::text_convert::{
    Detection, EolTarget, Exclusion, LineEnding, TargetEncoding, line_ending_of, sample_line,
};
use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;
use std::cell::RefCell;
use std::rc::Rc;

/// One row of the list (1 file that has been detected).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextConvertRow {
    pub name: String,
    pub detection: Detection,
    /// The raw bytes at the head (used for the "Beginning" column and for the forecast with a
    /// source chosen by hand).
    pub sample: Vec<u8>,
    /// The reason for a row that could not be read (already resolved wording).
    pub unreadable_reason: Option<String>,
}

/// The detection results handed to the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextConvertRequest {
    pub rows: Vec<TextConvertRow>,
}

/// The settings confirmed with OK.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextConvertChoice {
    /// The rows handed to the conversion (indexes into `rows`) and the character encoding each is
    /// read with. Rows that are out of scope are not included.
    pub sources: Vec<(usize, TextEncoding)>,
    pub target: TargetEncoding,
    pub eol: EolTarget,
    pub keep_backup: bool,
}

/// The forecast of a row.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RowStatus {
    Convert,
    Unchanged,
    Excluded(Exclusion),
}

/// The character encoding a row is read with. `override_` is the source the user chose again.
///
/// A row whose contents could not be read (binary, over the limit, unreadable) is not brought back
/// into scope even if specified by hand — rewriting a binary because it was told "read it as text"
/// would break it. Only an undetectable one can be brought back by specifying.
pub fn row_source(row: &TextConvertRow, override_: Option<TextEncoding>) -> Option<TextEncoding> {
    match row.detection.exclusion {
        Some(Exclusion::Binary | Exclusion::TooLarge | Exclusion::Unreadable) => None,
        _ => override_.or(row.detection.encoding),
    }
}

/// Whether there is a BOM, and the line ending, when read with the source `source`.
///
/// If it is as detected, the detection result measured from the whole file is used; if chosen again
/// by hand, it is inferred from the raw bytes at the head.
fn row_shape(row: &TextConvertRow, source: TextEncoding) -> (bool, LineEnding) {
    if row.detection.encoding == Some(source) {
        return (row.detection.bom, row.detection.line_ending);
    }
    let bom = source.bom();
    let body = match bom {
        Some(b) => row.sample.strip_prefix(b).unwrap_or(&row.sample),
        None => &row.sample,
    };
    let (text, _) = source.codec().decode_without_bom_handling(body);
    (
        bom.is_some_and(|b| row.sample.starts_with(b)),
        line_ending_of(&text),
    )
}

/// The forecast of a row (the Status column).
pub fn row_status(
    row: &TextConvertRow,
    override_: Option<TextEncoding>,
    target: TargetEncoding,
    eol: EolTarget,
) -> RowStatus {
    let Some(source) = row_source(row, override_) else {
        return RowStatus::Excluded(row.detection.exclusion.unwrap_or(Exclusion::Undetectable));
    };
    // For a row whose source was chosen by hand to differ from the detection, the BOM and the line
    // endings can only be inferred from the raw bytes at the head. Forecasting "Unchanged" from
    // the head alone would make it impossible to press OK even when different line endings follow
    // later (when that is the only row), so the forecast falls to "Convert" and the job decides
    // whether it is really unchanged.
    if row.detection.encoding != Some(source) {
        return RowStatus::Convert;
    }
    let (bom, line_ending) = row_shape(row, source);
    if source == target.encoding() && bom == target.with_bom() && eol.already(line_ending) {
        RowStatus::Unchanged
    } else {
        RowStatus::Convert
    }
}

/// Builds the confirmed value. `None` if there is not a single row forecast to be converted (so OK
/// cannot be pressed).
pub fn build_choice(
    rows: &[TextConvertRow],
    overrides: &[Option<TextEncoding>],
    target: TargetEncoding,
    eol: EolTarget,
    keep_backup: bool,
) -> Option<TextConvertChoice> {
    let any_convert = rows.iter().enumerate().any(|(i, row)| {
        row_status(row, overrides.get(i).copied().flatten(), target, eol) == RowStatus::Convert
    });
    if !any_convert {
        return None;
    }
    let sources = rows
        .iter()
        .enumerate()
        .filter_map(|(i, row)| row_source(row, overrides.get(i).copied().flatten()).map(|e| (i, e)))
        .collect();
    Some(TextConvertChoice {
        sources,
        target,
        eol,
        keep_backup,
    })
}

/// The counts of the forecast (Convert, Unchanged, Skipped).
pub fn status_counts(
    rows: &[TextConvertRow],
    overrides: &[Option<TextEncoding>],
    target: TargetEncoding,
    eol: EolTarget,
) -> (usize, usize, usize) {
    rows.iter()
        .enumerate()
        .fold((0, 0, 0), |(c, u, x), (i, row)| {
            match row_status(row, overrides.get(i).copied().flatten(), target, eol) {
                RowStatus::Convert => (c + 1, u, x),
                RowStatus::Unchanged => (c, u + 1, x),
                RowStatus::Excluded(_) => (c, u, x + 1),
            }
        })
}

fn encoding_text(row: &TextConvertRow, override_: Option<TextEncoding>) -> String {
    match row_source(row, override_) {
        Some(source) if row_shape(row, source).0 => format!("{} (BOM)", source.label()),
        Some(source) => source.label().to_string(),
        None => "—".to_string(),
    }
}

fn eol_text(row: &TextConvertRow, override_: Option<TextEncoding>) -> String {
    let Some(source) = row_source(row, override_) else {
        return "—".to_string();
    };
    let line_ending = row_shape(row, source).1;
    match line_ending {
        LineEnding::None => crate::fl!("text-convert-eol-none"),
        LineEnding::Mixed => crate::fl!("text-convert-eol-mixed"),
        other => other.label().unwrap_or_default().to_string(),
    }
}

fn sample_text(row: &TextConvertRow, override_: Option<TextEncoding>) -> String {
    row_source(row, override_)
        .map(|source| sample_line(&row.sample, source))
        .unwrap_or_default()
}

fn status_text(row: &TextConvertRow, status: RowStatus) -> String {
    match status {
        RowStatus::Convert => crate::fl!("text-convert-status-convert"),
        RowStatus::Unchanged => crate::fl!("text-convert-status-unchanged"),
        RowStatus::Excluded(Exclusion::Binary) => crate::fl!("text-convert-status-binary"),
        RowStatus::Excluded(Exclusion::Undetectable) => {
            crate::fl!("text-convert-status-undetectable")
        }
        RowStatus::Excluded(Exclusion::TooLarge) => crate::fl!("text-convert-status-too-large"),
        RowStatus::Excluded(Exclusion::Unreadable) => crate::fl!(
            "text-convert-status-unreadable",
            reason = row.unreadable_reason.clone().unwrap_or_default()
        ),
    }
}

/// The order of the source combo box. The first (index 0) is "As detected".
fn source_candidates() -> &'static [TextEncoding] {
    TextEncoding::MENU_CANDIDATES
}

const ID_LISTVIEW: i32 = 101;
const ID_SOURCE_LABEL: i32 = 102;
const ID_SOURCE_COMBO: i32 = 103;
const ID_TARGET_LABEL: i32 = 104;
const ID_TARGET_COMBO: i32 = 105;
const ID_EOL_LABEL: i32 = 106;
const ID_EOL_COMBO: i32 = 107;
const ID_KEEP_BACKUP: i32 = 108;
const ID_SUMMARY: i32 = 109;

/// BS_DEFPUSHBUTTON: the default button, fired by Enter.
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);
const BST_CHECKED: usize = 1;

// The columns (the order of [`fill_list`](DialogState::fill_list)).
const COL_NAME: i32 = 0;
const COL_ENCODING: i32 = 1;
const COL_EOL: i32 = 2;
const COL_SAMPLE: i32 = 3;
const COL_STATUS: i32 = 4;

// Layout (relative to 96 DPI).
const DIALOG_WIDTH: i32 = 810;
const MARGIN_X: i32 = 16;
const CONTENT_W: i32 = DIALOG_WIDTH - MARGIN_X * 2;
const ROW_H: i32 = 22;
const COMBO_DROPPED_H: i32 = 300;
const LIST_Y: i32 = 12;
const LIST_H: i32 = 240;
/// The widths of the columns other than the File column (Encoding, Line endings, Beginning,
/// Status). The File column gets the rest.
const FIXED_COLUMN_WIDTHS: [i32; 4] = [130, 110, 220, 170];
/// The width of the labels of the source and the target. Wide enough for the longest of every
/// catalog on one line (#2988); pinned by `text_convert_text_fits_every_catalog`.
const LABEL_W: i32 = 290;
const SOURCE_Y: i32 = LIST_Y + LIST_H + 12;
const SOURCE_COMBO_W: i32 = 200;
const TARGET_Y: i32 = SOURCE_Y + 32;
const TARGET_COMBO_W: i32 = 160;
const EOL_LABEL_X: i32 = MARGIN_X + LABEL_W + TARGET_COMBO_W + 32;
const EOL_LABEL_W: i32 = 120;
const EOL_COMBO_W: i32 = 170;
const BACKUP_Y: i32 = TARGET_Y + 34;
const SUMMARY_Y: i32 = BACKUP_Y + 30;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 8;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

fn control(window: HWND, ctrl_id: i32) -> Option<HWND> {
    unsafe { GetDlgItem(Some(window), ctrl_id).ok() }
}

fn set_enabled(window: HWND, ctrl_id: i32, enabled: bool) {
    if let Some(c) = control(window, ctrl_id) {
        unsafe {
            let _ = EnableWindow(c, enabled);
        }
    }
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Some(c) = control(window, ctrl_id) {
        unsafe {
            let _ = SetWindowTextW(c, &HSTRING::from(text));
        }
    }
}

fn add_string(combo: HWND, text: &str) {
    let wide = HSTRING::from(text);
    unsafe {
        let _ = SendMessageW(
            combo,
            CB_ADDSTRING,
            None,
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }
}

/// The selected position of a combo box. `None` if nothing is selected.
fn combo_index(window: HWND, ctrl_id: i32) -> Option<usize> {
    let combo = control(window, ctrl_id)?;
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None).0 };
    usize::try_from(index).ok()
}

/// Sets the selection of a combo box. `None` means nothing selected (blank).
fn set_combo_index(window: HWND, ctrl_id: i32, index: Option<usize>) {
    if let Some(combo) = control(window, ctrl_id) {
        let value = index.unwrap_or(usize::MAX); // usize::MAX = (WPARAM)-1 means nothing selected
        unsafe {
            let _ = SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(value)), None);
        }
    }
}

fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    control(window, ctrl_id).is_some_and(|c| unsafe {
        SendMessageW(c, BM_GETCHECK, None, None).0 as usize == BST_CHECKED
    })
}

struct DialogState {
    rows: Vec<TextConvertRow>,
    /// The source the user chose again for each row (`None` means as detected).
    overrides: Vec<Option<TextEncoding>>,
    result: Option<TextConvertChoice>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn target(window: HWND) -> TargetEncoding {
        combo_index(window, ID_TARGET_COMBO)
            .and_then(|i| TargetEncoding::ALL.get(i).copied())
            .unwrap_or(TargetEncoding::Utf8)
    }

    fn eol(window: HWND) -> EolTarget {
        combo_index(window, ID_EOL_COMBO)
            .and_then(|i| EolTarget::ALL.get(i).copied())
            .unwrap_or(EolTarget::Keep)
    }

    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        let lv = ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
            ))
            .rect(MARGIN_X, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        unsafe {
            SendMessageW(
                lv,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM(
                    (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                )),
            );
            // The File column gets the remaining width. Subtract the width of the vertical scroll
            // bar so that a horizontal scroll does not appear even when it shows.
            let scrollbar = GetSystemMetricsForDpi(SM_CXVSCROLL, dpi);
            let fixed: i32 = FIXED_COLUMN_WIDTHS.iter().map(|w| s(*w, dpi)).sum();
            let name_w = s(CONTENT_W, dpi) - fixed - scrollbar - s(4, dpi);
            let headers = [
                (crate::fl!("text-convert-col-name"), name_w),
                (
                    crate::fl!("text-convert-col-encoding"),
                    s(FIXED_COLUMN_WIDTHS[0], dpi),
                ),
                (
                    crate::fl!("text-convert-col-eol"),
                    s(FIXED_COLUMN_WIDTHS[1], dpi),
                ),
                (
                    crate::fl!("text-convert-col-sample"),
                    s(FIXED_COLUMN_WIDTHS[2], dpi),
                ),
                (
                    crate::fl!("text-convert-col-status"),
                    s(FIXED_COLUMN_WIDTHS[3], dpi),
                ),
            ];
            for (index, (header, width)) in headers.iter().enumerate() {
                let mut wide: Vec<u16> = header.encode_utf16().chain(std::iter::once(0)).collect();
                let mut col = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH,
                    cx: *width,
                    pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                    ..Default::default()
                };
                SendMessageW(
                    lv,
                    LVM_INSERTCOLUMNW,
                    Some(WPARAM(index)),
                    Some(LPARAM(&mut col as *mut _ as isize)),
                );
            }
        }

        let label = |id: i32, text: &str, x: i32, y: i32, w: i32| {
            ControlBuilder::new(window, dpi)
                .text(text)
                .rect(x, y + 3, w, ROW_H)
                .id(id)
                .build()
        };
        let combo_style =
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32);
        let combo = |id: i32, x: i32, y: i32, w: i32| {
            ControlBuilder::new(window, dpi)
                .class(w!("COMBOBOX"))
                .style(combo_style)
                .rect(x, y, w, COMBO_DROPPED_H)
                .id(id)
                .build()
        };

        label(
            ID_SOURCE_LABEL,
            &crate::fl!("text-convert-source-label"),
            MARGIN_X,
            SOURCE_Y,
            LABEL_W,
        )?;
        let source = combo(
            ID_SOURCE_COMBO,
            MARGIN_X + LABEL_W,
            SOURCE_Y,
            SOURCE_COMBO_W,
        )?;
        add_string(source, &crate::fl!("text-convert-source-detected"));
        for encoding in source_candidates() {
            add_string(source, encoding.label());
        }

        label(
            ID_TARGET_LABEL,
            &crate::fl!("text-convert-target-label"),
            MARGIN_X,
            TARGET_Y,
            LABEL_W,
        )?;
        let target = combo(
            ID_TARGET_COMBO,
            MARGIN_X + LABEL_W,
            TARGET_Y,
            TARGET_COMBO_W,
        )?;
        for encoding in TargetEncoding::ALL {
            add_string(target, encoding.label());
        }
        label(
            ID_EOL_LABEL,
            &crate::fl!("text-convert-eol-label"),
            EOL_LABEL_X,
            TARGET_Y,
            EOL_LABEL_W,
        )?;
        let eol = combo(
            ID_EOL_COMBO,
            EOL_LABEL_X + EOL_LABEL_W,
            TARGET_Y,
            EOL_COMBO_W,
        )?;
        for choice in EolTarget::ALL {
            let text = match choice {
                EolTarget::Keep => crate::fl!("text-convert-eol-keep"),
                EolTarget::Crlf => "CRLF".to_string(),
                EolTarget::Lf => "LF".to_string(),
            };
            add_string(eol, &text);
        }

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("text-convert-keep-backup"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32))
            .rect(MARGIN_X, BACKUP_Y, CONTENT_W, ROW_H)
            .id(ID_KEEP_BACKUP)
            .build()?;

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_X, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        let buttons = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        for (index, (id, text, style)) in [
            (
                ID_OK,
                crate::fl!("common-ok"),
                WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON,
            ),
            (
                ID_CANCEL,
                crate::fl!("common-cancel"),
                WS_CHILD | WS_VISIBLE,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&text)
                .style(style)
                .rect_raw(
                    buttons[index],
                    s(BUTTON_Y, dpi),
                    s(BUTTON_WIDTH, dpi),
                    s(BUTTON_HEIGHT, dpi),
                )
                .id(id);
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_LISTVIEW,
                ID_SOURCE_LABEL,
                ID_SOURCE_COMBO,
                ID_TARGET_LABEL,
                ID_TARGET_COMBO,
                ID_EOL_LABEL,
                ID_EOL_COMBO,
                ID_KEEP_BACKUP,
                ID_SUMMARY,
                ID_OK,
                ID_CANCEL,
            ],
            self.h_font,
        );
        Ok(())
    }

    fn set_cell(lv: HWND, row: usize, col: i32, text: &str, insert: bool) {
        let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let mut item = LVITEMW {
            mask: LVIF_TEXT,
            iItem: row as i32,
            iSubItem: col,
            pszText: windows::core::PWSTR(wide.as_mut_ptr()),
            cchTextMax: wide.len() as i32,
            ..Default::default()
        };
        let msg = if insert {
            LVM_INSERTITEMW
        } else {
            LVM_SETITEMW
        };
        unsafe {
            SendMessageW(
                lv,
                msg,
                Some(WPARAM(0)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    fn fill_list(&self, window: HWND) {
        let Some(lv) = control(window, ID_LISTVIEW) else {
            return;
        };
        for (index, row) in self.rows.iter().enumerate() {
            Self::set_cell(lv, index, COL_NAME, &row.name, true);
        }
        self.refresh_rows(window, 0..self.rows.len());
    }

    /// Rewrites, for the given rows, the columns that change with the source, the target and the
    /// line endings.
    fn refresh_rows(&self, window: HWND, indices: impl IntoIterator<Item = usize>) {
        let Some(lv) = control(window, ID_LISTVIEW) else {
            return;
        };
        let target = Self::target(window);
        let eol = Self::eol(window);
        for index in indices {
            let Some(row) = self.rows.get(index) else {
                continue;
            };
            let override_ = self.overrides[index];
            let status = row_status(row, override_, target, eol);
            Self::set_cell(
                lv,
                index,
                COL_ENCODING,
                &encoding_text(row, override_),
                false,
            );
            Self::set_cell(lv, index, COL_EOL, &eol_text(row, override_), false);
            Self::set_cell(lv, index, COL_SAMPLE, &sample_text(row, override_), false);
            Self::set_cell(lv, index, COL_STATUS, &status_text(row, status), false);
        }
    }

    /// Matches the summary and the enabled/disabled state of OK to the current settings.
    fn refresh_summary(&self, window: HWND) {
        let (convert, unchanged, excluded) = status_counts(
            &self.rows,
            &self.overrides,
            Self::target(window),
            Self::eol(window),
        );
        set_text(
            window,
            ID_SUMMARY,
            &crate::fl!(
                "text-convert-summary",
                convert = convert,
                unchanged = unchanged,
                excluded = excluded
            ),
        );
        // An OK that can be pressed with no row forecast to be converted becomes a button that does
        // nothing when pressed.
        set_enabled(window, ID_OK, convert > 0);
    }

    fn selected_indices(window: HWND) -> Vec<usize> {
        let Some(lv) = control(window, ID_LISTVIEW) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut index: isize = -1;
        loop {
            index = unsafe {
                SendMessageW(
                    lv,
                    LVM_GETNEXTITEM,
                    Some(WPARAM(index as usize)),
                    Some(LPARAM(LVNI_SELECTED as isize)),
                )
            }
            .0;
            if index < 0 {
                break;
            }
            out.push(index as usize);
        }
        out
    }

    /// Sets the source combo box to match the selection. If the specifications of the selected rows
    /// agree, that one; otherwise blank. If no row that can be corrected by hand (a row whose
    /// contents could be read) is selected, it is dimmed.
    fn sync_source_combo(&self, window: HWND) {
        let selected = Self::selected_indices(window);
        let editable = selected.iter().any(|&i| {
            !matches!(
                self.rows[i].detection.exclusion,
                Some(Exclusion::Binary | Exclusion::TooLarge | Exclusion::Unreadable)
            )
        });
        set_enabled(window, ID_SOURCE_LABEL, editable);
        set_enabled(window, ID_SOURCE_COMBO, editable);
        let mut overrides = selected.iter().map(|&i| self.overrides[i]);
        let first = overrides.next();
        let index = match first {
            Some(first) if overrides.all(|o| o == first) => match first {
                None => Some(0),
                Some(encoding) => source_candidates()
                    .iter()
                    .position(|c| *c == encoding)
                    .map(|p| p + 1),
            },
            _ => None,
        };
        set_combo_index(window, ID_SOURCE_COMBO, index);
    }

    /// Applies the value chosen in the source combo box to the selected rows.
    fn apply_source(&mut self, window: HWND) {
        let Some(index) = combo_index(window, ID_SOURCE_COMBO) else {
            return;
        };
        let chosen = if index == 0 {
            None
        } else {
            source_candidates().get(index - 1).copied()
        };
        let selected = Self::selected_indices(window);
        for &i in &selected {
            self.overrides[i] = chosen;
        }
        self.refresh_rows(window, selected);
        self.refresh_summary(window);
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        set_combo_index(window, ID_TARGET_COMBO, Some(0));
        set_combo_index(window, ID_EOL_COMBO, Some(0));
        if let Some(c) = control(window, ID_KEEP_BACKUP) {
            unsafe {
                SendMessageW(c, BM_SETCHECK, Some(WPARAM(BST_CHECKED)), None);
            }
        }
        self.fill_list(window);
        self.refresh_summary(window);
        self.sync_source_combo(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        match id {
            ID_OK => {
                let Some(choice) = build_choice(
                    &self.rows,
                    &self.overrides,
                    Self::target(window),
                    Self::eol(window),
                    is_checked(window, ID_KEEP_BACKUP),
                ) else {
                    return LRESULT(0);
                };
                self.result = Some(choice);
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            ID_SOURCE_COMBO if code == CBN_SELCHANGE => self.apply_source(window),
            ID_TARGET_COMBO | ID_EOL_COMBO if code == CBN_SELCHANGE => {
                self.refresh_rows(window, 0..self.rows.len());
                self.refresh_summary(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        _wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        // A selection change of the ListView does not arrive as WM_COMMAND (the same as
        // `duplicate_dialog`).
        if message == WM_NOTIFY {
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == ID_LISTVIEW as usize && header.code == LVN_ITEMCHANGED {
                self.sync_source_combo(window);
            }
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct TextConvertDialog {
    parent: HWND,
}

impl TextConvertDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Shows the detection results and asks for the conversion settings. `None` means abort
    /// (cancel or close).
    pub fn show(&self, request: &TextConvertRequest, h_font: HFONT) -> Option<TextConvertChoice> {
        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = initial_font.unwrap_or(h_font);

        let state = Rc::new(RefCell::new(DialogState {
            rows: request.rows.clone(),
            overrides: vec![None; request.rows.len()],
            result: None,
            h_font: effective_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = crate::fl!("text-convert-title");
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerTextConvertDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                if let Some(f) = initial_font {
                    unsafe {
                        let _ = DeleteObject(f.into());
                    }
                }
                return None;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        if let Some(f) = initial_font {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::text_convert::detect;
    use crate::presentation::dialogs::layout_constants::{
        assert_check_fits_in_every_catalog, assert_combo_item_fits_in_every_catalog,
        assert_controls_do_not_overlap, assert_label_fits_in_every_catalog,
        assert_line_fits_in_every_catalog,
    };

    /// The captions fit the controls that show them, in every catalog (#2988). The labels of the
    /// source and the line endings wrapped to a second line that the row did not have, and the
    /// header of the line-endings column lost its end.
    #[test]
    fn text_convert_text_fits_every_catalog() {
        // A list view header keeps about 12 px of margin around its text.
        for (key, width) in [
            ("text-convert-col-encoding", FIXED_COLUMN_WIDTHS[0]),
            ("text-convert-col-eol", FIXED_COLUMN_WIDTHS[1]),
            ("text-convert-col-sample", FIXED_COLUMN_WIDTHS[2]),
            ("text-convert-col-status", FIXED_COLUMN_WIDTHS[3]),
            // The File column gets the rest (the vertical scroll bar is about 17 px).
            (
                "text-convert-col-name",
                CONTENT_W - FIXED_COLUMN_WIDTHS.iter().sum::<i32>() - 17 - 4,
            ),
        ] {
            assert_line_fits_in_every_catalog(key, width, 12);
        }
        for (key, width) in [
            ("text-convert-source-label", LABEL_W),
            ("text-convert-target-label", LABEL_W),
            ("text-convert-eol-label", EOL_LABEL_W),
        ] {
            assert_label_fits_in_every_catalog(key, width, ROW_H);
        }
        assert_combo_item_fits_in_every_catalog("text-convert-source-detected", SOURCE_COMBO_W);
        assert_combo_item_fits_in_every_catalog("text-convert-eol-keep", EOL_COMBO_W);
        assert_check_fits_in_every_catalog("text-convert-keep-backup", CONTENT_W);
    }

    /// The rows of the controls under the list do not overlap one another and stay inside the
    /// dialog (#2988: the labels got wider).
    #[test]
    fn the_rows_under_the_list_do_not_overlap() {
        let rects = [
            (MARGIN_X, SOURCE_Y + 3, LABEL_W, ROW_H),
            (MARGIN_X + LABEL_W, SOURCE_Y, SOURCE_COMBO_W, ROW_H),
            (MARGIN_X, TARGET_Y + 3, LABEL_W, ROW_H),
            (MARGIN_X + LABEL_W, TARGET_Y, TARGET_COMBO_W, ROW_H),
            (EOL_LABEL_X, TARGET_Y + 3, EOL_LABEL_W, ROW_H),
            (EOL_LABEL_X + EOL_LABEL_W, TARGET_Y, EOL_COMBO_W, ROW_H),
            (MARGIN_X, BACKUP_Y, CONTENT_W, ROW_H),
        ];
        assert_controls_do_not_overlap(&rects);
        for (x, _, w, _) in rects {
            assert!(x + w <= DIALOG_WIDTH - MARGIN_X, "{x}+{w} sticks out");
        }
    }

    fn row(bytes: &[u8]) -> TextConvertRow {
        TextConvertRow {
            name: "a.txt".into(),
            detection: detect(bytes, TextEncoding::ShiftJis),
            sample: bytes.to_vec(),
            unreadable_reason: None,
        }
    }

    fn sjis(text: &str) -> Vec<u8> {
        encoding_rs::SHIFT_JIS.encode(text).0.into_owned()
    }

    #[test]
    fn detected_sjis_to_utf8_is_convert_and_same_is_unchanged() {
        let r = row(&sjis("日本語\r\n"));
        assert_eq!(
            row_status(&r, None, TargetEncoding::Utf8, EolTarget::Keep),
            RowStatus::Convert
        );
        assert_eq!(
            row_status(&r, None, TargetEncoding::ShiftJis, EolTarget::Crlf),
            RowStatus::Unchanged
        );
        assert_eq!(
            row_status(&r, None, TargetEncoding::ShiftJis, EolTarget::Lf),
            RowStatus::Convert
        );
    }

    /// Fails when: a binary is brought back into scope by a source specified by hand.
    #[test]
    fn override_cannot_revive_binary_but_revives_undetectable() {
        let binary = row(&[b'a', 0, b'b']);
        assert_eq!(row_source(&binary, Some(TextEncoding::Utf8)), None);
        let undetectable = row(&[b'a', 0xFD, b'b']);
        assert_eq!(
            row_status(&undetectable, None, TargetEncoding::Utf8, EolTarget::Keep),
            RowStatus::Excluded(Exclusion::Undetectable)
        );
        assert_eq!(
            row_source(&undetectable, Some(TextEncoding::Windows1252)),
            Some(TextEncoding::Windows1252)
        );
    }

    /// Fails when: a row whose source was chosen by hand is forecast as "Unchanged" from the raw
    /// bytes at the head alone, and OK cannot be pressed when that is the only row (it cannot be
    /// converted even if different line endings follow after the first 4KiB).
    #[test]
    fn overridden_row_is_always_expected_to_convert() {
        let undetectable = row(&[b'a', 0xFD, b'\n']);
        let overrides = [Some(TextEncoding::ShiftJis)];
        assert_eq!(
            row_status(
                &undetectable,
                overrides[0],
                TargetEncoding::ShiftJis,
                EolTarget::Lf
            ),
            RowStatus::Convert
        );
        assert!(
            build_choice(
                std::slice::from_ref(&undetectable),
                &overrides,
                TargetEncoding::ShiftJis,
                EolTarget::Lf,
                true
            )
            .is_some()
        );
    }

    #[test]
    fn override_reads_bom_from_the_sample() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"a\r\n");
        let r = row(&bytes);
        // If it is as detected (UTF-8 BOM, CRLF), converting to UTF-8 (BOM) is unchanged.
        assert_eq!(
            row_status(&r, None, TargetEncoding::Utf8Bom, EolTarget::Keep),
            RowStatus::Unchanged
        );
        assert_eq!(encoding_text(&r, None), "UTF-8 (BOM)");
    }

    #[test]
    fn build_choice_passes_every_row_with_a_source_and_needs_one_convert() {
        let rows = vec![
            row(&sjis("日本語")),
            row("utf8".as_bytes()),
            row(&[0, 1, 2]),
        ];
        let overrides = vec![None; 3];
        assert_eq!(
            build_choice(
                &rows,
                &overrides,
                TargetEncoding::Utf8,
                EolTarget::Keep,
                true
            ),
            Some(TextConvertChoice {
                sources: vec![(0, TextEncoding::ShiftJis), (1, TextEncoding::Utf8)],
                target: TargetEncoding::Utf8,
                eol: EolTarget::Keep,
                keep_backup: true,
            })
        );
        // Without a row forecast to be converted, it does not confirm.
        let only_utf8 = vec![row("utf8".as_bytes())];
        assert_eq!(
            build_choice(
                &only_utf8,
                &[None],
                TargetEncoding::Utf8,
                EolTarget::Keep,
                true
            ),
            None
        );
    }

    #[test]
    fn status_counts_split_convert_unchanged_and_excluded() {
        let rows = vec![
            row(&sjis("日本語")),
            row("utf8".as_bytes()),
            row(&[0, 1, 2]),
        ];
        assert_eq!(
            status_counts(&rows, &[None; 3], TargetEncoding::Utf8, EolTarget::Keep),
            (1, 1, 1)
        );
    }
}
