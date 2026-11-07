//! #1391 The result dialog of "Verify with Checksum File".
//!
//! The assembly of rows and wording is made pure functions and pinned by unit tests (the same
//! shape as `file_verify_dialog`). The Win32 part ([`ChecksumVerifyDialog`]) is a modal that only
//! closes, and does no calculation here (`VerifyChecksumJob` has already finished it).
//!
//! **The dialog of "Verify Files" (#643) is not reused.** That one is a screen with a table of "1
//! file × several items" and a field to paste the expected value into, while this one is a table of
//! "lines written in the checksum file × conclusion". Neither the columns nor the operations
//! overlap.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_GETCOLUMNWIDTH, LVM_GETSTRINGWIDTHW, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetDlgItem, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::checksum_file::{
    ChecksumSourceProblem, ChecksumVerdict, ChecksumVerifyOutcome,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::itemviews::clipboard::set_clipboard_text;

/// The sort position by severity of the state, heaviest first (the smaller, the nearer the top).
fn severity(verdict: &ChecksumVerdict) -> u8 {
    match verdict {
        ChecksumVerdict::Mismatch => 0,
        ChecksumVerdict::Missing => 1,
        ChecksumVerdict::Unreadable(_) => 2,
        ChecksumVerdict::Unresolvable | ChecksumVerdict::Ambiguous => 3,
        ChecksumVerdict::Match => 4,
    }
}

fn verdict_text(verdict: &ChecksumVerdict) -> String {
    match verdict {
        ChecksumVerdict::Match => crate::fl!("checksum-verify-status-match"),
        ChecksumVerdict::Mismatch => crate::fl!("checksum-verify-status-mismatch"),
        ChecksumVerdict::Missing => crate::fl!("checksum-verify-status-missing"),
        ChecksumVerdict::Unreadable(None) => {
            crate::fl!("checksum-verify-status-unreadable-plain")
        }
        ChecksumVerdict::Unreadable(Some(message)) => {
            crate::fl!(
                "checksum-verify-status-unreadable",
                message = crate::presentation::error_notification::ErrorPresenter::localize_detail(
                    message
                )
            )
        }
        ChecksumVerdict::Unresolvable => crate::fl!("checksum-verify-status-unresolvable"),
        ChecksumVerdict::Ambiguous => crate::fl!("checksum-verify-status-ambiguous"),
    }
}

fn problem_text(problem: &ChecksumSourceProblem) -> String {
    match problem {
        ChecksumSourceProblem::ReadFailed(message) => {
            crate::fl!(
                "checksum-verify-source-read-failed",
                message = crate::presentation::error_notification::ErrorPresenter::localize_detail(
                    message
                )
            )
        }
        ChecksumSourceProblem::TooLarge => crate::fl!("checksum-verify-source-too-large"),
        ChecksumSourceProblem::NoEntries => crate::fl!("checksum-verify-source-no-entries"),
    }
}

/// The columns of the list and of the copied text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Column {
    Status,
    /// The checksum file a row comes from (#2629). Shown only when 2 or more were verified.
    Source,
    File,
    Algorithm,
}

/// Adds the "Checksum file" column when 2 or more checksum files were verified (#2629). If the
/// `*.sha256` files created per file are verified together, the same name appears in the lines of
/// several files and it cannot be told which one is a mismatch. With only 1 the source is
/// self-evident, so it stays at 3 columns. A file that had a problem is counted too (its line also
/// shows the name in the source column).
fn columns(outcome: &ChecksumVerifyOutcome) -> Vec<Column> {
    if outcome.sources.len() >= 2 {
        vec![
            Column::Status,
            Column::Source,
            Column::File,
            Column::Algorithm,
        ]
    } else {
        vec![Column::Status, Column::File, Column::Algorithm]
    }
}

fn column_header(column: Column) -> String {
    match column {
        Column::Status => crate::fl!("checksum-verify-col-status"),
        Column::Source => crate::fl!("checksum-verify-col-source"),
        Column::File => crate::fl!("checksum-verify-col-file"),
        Column::Algorithm => crate::fl!("checksum-verify-col-algorithm"),
    }
}

/// The column headings. The list and the copied text use the same ones.
pub fn column_headers(outcome: &ChecksumVerifyOutcome) -> Vec<String> {
    columns(outcome).into_iter().map(column_header).collect()
}

/// The rows of the list (the columns are in the order of [`column_headers`]). Problems of the
/// checksum files themselves come first, followed by the rows from the heaviest state down (the
/// original order within the same state).
///
/// For the row of a file that had a problem, the name goes into the source column if there is one,
/// and the File column is left empty (the same name is not shown in 2 columns). If there is none,
/// it goes into the File column. The File column is kept even when every row is a problem row (the
/// column layout is decided only by the number of checksum files, and the number of columns of the
/// copied text does not change with the contents).
pub fn verify_rows(outcome: &ChecksumVerifyOutcome) -> Vec<Vec<String>> {
    let columns = columns(outcome);
    let has_source = columns.contains(&Column::Source);
    let cells = |status: String, source: &str, file: String, algorithm: String| -> Vec<String> {
        columns
            .iter()
            .map(|column| match column {
                Column::Status => status.clone(),
                Column::Source => source.to_string(),
                Column::File => file.clone(),
                Column::Algorithm => algorithm.clone(),
            })
            .collect()
    };
    let mut rows: Vec<Vec<String>> = outcome
        .sources
        .iter()
        .filter_map(|source| {
            source.problem.as_ref().map(|problem| {
                cells(
                    problem_text(problem),
                    &source.source_name,
                    if has_source {
                        String::new()
                    } else {
                        source.source_name.clone()
                    },
                    crate::fl!("file-verify-no-algorithm"),
                )
            })
        })
        .collect();
    let mut sorted: Vec<_> = outcome.rows.iter().collect();
    sorted.sort_by_key(|row| severity(&row.verdict));
    rows.extend(sorted.into_iter().map(|row| {
        cells(
            verdict_text(&row.verdict),
            &row.source_name,
            row.raw_path.clone(),
            row.algorithm.label().to_string(),
        )
    }));
    rows
}

/// The count for each state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VerifyCounts {
    pub matched: usize,
    pub mismatched: usize,
    pub missing: usize,
    pub unreadable: usize,
    pub unresolvable: usize,
    /// Lines in the checksum files that could not be read (the total over all sources).
    pub unreadable_lines: usize,
}

pub fn verify_counts(outcome: &ChecksumVerifyOutcome) -> VerifyCounts {
    let mut counts = VerifyCounts::default();
    for row in &outcome.rows {
        match row.verdict {
            ChecksumVerdict::Match => counts.matched += 1,
            ChecksumVerdict::Mismatch => counts.mismatched += 1,
            ChecksumVerdict::Missing => counts.missing += 1,
            ChecksumVerdict::Unreadable(_) => counts.unreadable += 1,
            // A row that cannot be decided because of a shared name is also counted under "Cannot
            // resolve location" (the wording of the row itself is different).
            ChecksumVerdict::Unresolvable | ChecksumVerdict::Ambiguous => counts.unresolvable += 1,
        }
    }
    counts.unreadable_lines = outcome.sources.iter().map(|s| s.unreadable_lines).sum();
    counts
}

/// The 1-line summary. When the count is 0, the additional wording is not shown.
pub fn summary_text(outcome: &ChecksumVerifyOutcome) -> String {
    let counts = verify_counts(outcome);
    let mut text = crate::fl!(
        "checksum-verify-summary",
        matched = counts.matched,
        mismatch = counts.mismatched,
        missing = counts.missing,
        unreadable = counts.unreadable
    );
    if counts.unresolvable > 0 {
        text.push_str(&crate::fl!(
            "checksum-verify-summary-unresolvable",
            count = counts.unresolvable
        ));
    }
    if counts.unreadable_lines > 0 {
        text.push_str(&crate::fl!(
            "checksum-verify-summary-unreadable-lines",
            count = counts.unreadable_lines
        ));
    }
    text
}

/// For the clipboard. In order: the column headings, the rows (tab-separated, CRLF), a blank line,
/// and the summary.
pub fn copy_text(outcome: &ChecksumVerifyOutcome) -> String {
    let mut text = column_headers(outcome).join("\t");
    text.push_str("\r\n");
    for row in verify_rows(outcome) {
        text.push_str(&row.join("\t"));
        text.push_str("\r\n");
    }
    text.push_str("\r\n");
    text.push_str(&summary_text(outcome));
    text
}

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_COPY: i32 = 102;

// Layout (relative to 96 DPI). The width is not widened, for the same reason as in
// file_verify_dialog (on a 150% real machine the result of centering on the parent window goes off
// the screen).
const DIALOG_CLIENT_WIDTH: i32 = 680;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 300;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 6;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 12;
/// The widths of [Copy results] and [Close] (96 DPI) (#2988); pinned by
/// `checksum_verify_text_fits_every_catalog`.
const BUTTON_WIDTHS: [i32; 2] = [190, 96];
const BUTTON_H: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;

/// The initial width of a column (relative to 96 DPI). Columns other than the File column are
/// re-packed to exactly fit their content after the rows are inserted, and the rest goes to the
/// File column ([`DialogState::fit_columns`]). So that the total becomes [`CONTENT_W`], when there
/// is a source column its width is taken from the File column's share.
fn initial_width(column: Column, has_source: bool) -> i32 {
    match column {
        Column::Status => 160,
        Column::Source => 140,
        Column::File if has_source => 260,
        Column::File => 400,
        Column::Algorithm => 88,
    }
}

/// `LVSCW_AUTOSIZE` (the `windows` crate does not expose the constant).
const LVSCW_AUTOSIZE: isize = -1;

/// The slack added to a re-packed column (relative to 96 DPI). It absorbs the fact that the real
/// width differs per row with a proportional font (on a real machine with file_verify_dialog, with
/// the exact width only 1 row turned into an ellipsis).
const COLUMN_SLACK: i32 = 12;

/// The width below which the File column is not shrunk (relative to 96 DPI).
const FILE_COLUMN_MIN_W: i32 = 160;

struct DialogState {
    outcome: ChecksumVerifyOutcome,
    columns: Vec<Column>,
    rows: Vec<Vec<String>>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
            ))
            .rect(MARGIN_H, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let has_source = self.columns.contains(&Column::Source);
                for (index, column) in self.columns.iter().enumerate() {
                    let mut wide: Vec<u16> = column_header(*column)
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH,
                        cx: s(initial_width(*column, has_source), dpi),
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
        }

        // Do not let the summary be abbreviated (if the counts are cut off, the essential
        // "mismatch n" cannot be read). There is no room to wrap onto a 2nd line, but the wording
        // is short and fits in the width 648 in both ja and en.
        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        // "Copy Results" does not fit in the standard width (`BUTTON_WIDTH` = 96), so each button has
        // its own width in [`BUTTON_WIDTHS`] and `right_aligned_button_xs` places them from the
        // right edge (a position computed for the standard width stuck out to the right by the
        // difference, and [Close] touched the right edge of the window on a 150% real machine).
        let btn_xs =
            DialogHelper::right_aligned_button_xs(s(DIALOG_CLIENT_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
        let btn_y = s(BUTTON_Y, dpi);
        for (index, (ctrl_id, text)) in [
            (ID_COPY, crate::fl!("checksum-verify-copy")),
            (id::ID_CANCEL, crate::fl!("common-close")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect_raw(
                    btn_xs[index],
                    btn_y,
                    s(BUTTON_WIDTHS[index], dpi),
                    s(BUTTON_H, dpi),
                )
                .id(*ctrl_id);
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_LISTVIEW, ID_SUMMARY, ID_COPY, id::ID_CANCEL],
            self.h_font,
        );
        Ok(())
    }

    fn fill_list(&self, window: HWND) {
        let Ok(lv) = (unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }) else {
            return;
        };
        for (row, cols) in self.rows.iter().enumerate() {
            for (col_index, text) in cols.iter().enumerate() {
                let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let mut item = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: row as i32,
                    iSubItem: col_index as i32,
                    pszText: windows::core::PWSTR(wide.as_mut_ptr()),
                    cchTextMax: wide.len() as i32,
                    ..Default::default()
                };
                let msg = if col_index == 0 {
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
        }
        self.fit_columns(lv);
    }

    /// Re-packs the columns other than the File column to exactly their content (plus slack), and
    /// gives the rest to the File column.
    ///
    /// The column widths cannot be fixed in advance from the length of the wording (proportional
    /// font + DPI, a finding of #643). **It has no effect unless it runs after the rows are
    /// inserted** (`LVSCW_AUTOSIZE` looks at the cells that are in). When the File column would
    /// fall below the lower limit, it is left to the horizontal scroll bar — better than cutting
    /// the conclusion column down to an ellipsis.
    fn fit_columns(&self, lv: HWND) {
        if self.rows.is_empty() {
            return;
        }
        let dpi = self.dpi;
        unsafe {
            // `LVSCW_AUTOSIZE` does not look at the heading. In a column with short content (the
            // "Checksum file" column holding only `a.md5`, the "Algorithm" column holding only MD5)
            // the heading turns into an ellipsis, so the text width of the heading is also made a
            // lower limit. `LVSCW_AUTOSIZE_USEHEADER` cannot be used — for the last column
            // (Algorithm) it stretches to the remaining width of the window and takes the share
            // meant for the File column (the Algorithm column became 350px on a 150% real machine).
            let fit = |index: usize| -> isize {
                SendMessageW(
                    lv,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(index)),
                    Some(LPARAM(LVSCW_AUTOSIZE)),
                );
                let content =
                    SendMessageW(lv, LVM_GETCOLUMNWIDTH, Some(WPARAM(index)), Some(LPARAM(0))).0;
                let header: Vec<u16> = column_header(self.columns[index])
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let header_w = SendMessageW(
                    lv,
                    LVM_GETSTRINGWIDTHW,
                    Some(WPARAM(0)),
                    Some(LPARAM(header.as_ptr() as isize)),
                )
                .0;
                let width = content.max(header_w) + s(COLUMN_SLACK, dpi) as isize;
                SendMessageW(
                    lv,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(index)),
                    Some(LPARAM(width)),
                );
                width
            };
            let mut fitted_total: isize = 0;
            let mut file_index = None;
            for (index, column) in self.columns.iter().enumerate() {
                if *column == Column::File {
                    file_index = Some(index);
                } else {
                    fitted_total += fit(index);
                }
            }
            let mut client = RECT::default();
            if let Some(file_index) = file_index
                && GetClientRect(lv, &mut client).is_ok()
            {
                let available = (client.right - client.left) as isize;
                let file_w = (available - fitted_total).max(s(FILE_COLUMN_MIN_W, dpi) as isize);
                SendMessageW(
                    lv,
                    LVM_SETCOLUMNWIDTH,
                    Some(WPARAM(file_index)),
                    Some(LPARAM(file_w)),
                );
            }
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.fill_list(window);
        if let Ok(summary) = unsafe { GetDlgItem(Some(window), ID_SUMMARY) } {
            let wide: Vec<u16> = summary_text(&self.outcome)
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = SetWindowTextW(summary, windows::core::PCWSTR(wide.as_ptr()));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            // A toast cannot be shown during a modal, so the failure is left in the log (the same
            // as file_verify_dialog).
            ID_COPY => {
                if !set_clipboard_text(window, &copy_text(&self.outcome)) {
                    log::warn!("Could not copy the checksum verification result to the clipboard");
                }
            }
            id::ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct ChecksumVerifyDialog {
    parent: HWND,
}

impl ChecksumVerifyDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Shows the verification result. It only closes, so it has no return value.
    pub fn show(&self, outcome: ChecksumVerifyOutcome, h_font: HFONT) -> anyhow::Result<()> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let columns = columns(&outcome);
        let rows = verify_rows(&outcome);
        let state = Rc::new(RefCell::new(DialogState {
            outcome,
            columns,
            rows,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerChecksumVerifyDialog"),
            title: &crate::fl!("checksum-verify-title"),
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);
        unsafe {
            let _ = Rc::from_raw(state_ptr);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::checksum_file::{ChecksumSourceReport, ChecksumVerifyRow};
    use crate::application::file_hash::HashAlgorithm;

    /// Every caption fits the control that shows it, in every catalog (#2988): the two buttons
    /// (the copy button was cut off in en), and the button row stays inside the dialog without
    /// overlapping. (The column widths are fitted to the content at run time.)
    #[test]
    fn checksum_verify_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::assert_button_fits_in_every_catalog;

        assert_button_fits_in_every_catalog("checksum-verify-copy", BUTTON_WIDTHS[0]);
        assert_button_fits_in_every_catalog("common-close", BUTTON_WIDTHS[1]);
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let xs = DialogHelper::right_aligned_button_xs(client, &BUTTON_WIDTHS, dpi);
            assert!(
                xs[0] + s(BUTTON_WIDTHS[0], dpi) <= xs[1],
                "{dpi} DPI: the buttons overlap"
            );
            assert!(
                xs[1] + s(BUTTON_WIDTHS[1], dpi) <= client,
                "{dpi} DPI: the close button sticks out"
            );
        }
    }

    fn row(path: &str, verdict: ChecksumVerdict) -> ChecksumVerifyRow {
        ChecksumVerifyRow {
            source_name: "a.sha256".to_string(),
            line_no: 1,
            raw_path: path.to_string(),
            algorithm: HashAlgorithm::Sha256,
            verdict,
        }
    }

    fn source(
        name: &str,
        unreadable_lines: usize,
        problem: Option<ChecksumSourceProblem>,
    ) -> ChecksumSourceReport {
        ChecksumSourceReport {
            source_name: name.to_string(),
            entries: 1,
            unreadable_lines,
            problem,
        }
    }

    fn outcome(
        rows: Vec<ChecksumVerifyRow>,
        sources: Vec<ChecksumSourceReport>,
    ) -> ChecksumVerifyOutcome {
        ChecksumVerifyOutcome { rows, sources }
    }

    #[test]
    fn verify_rows_sorts_problems_first_stably() {
        let o = outcome(
            vec![
                row("ok", ChecksumVerdict::Match),
                row("a", ChecksumVerdict::Mismatch),
                row("gone", ChecksumVerdict::Missing),
                row("b", ChecksumVerdict::Mismatch),
            ],
            vec![],
        );
        let files: Vec<String> = verify_rows(&o).into_iter().map(|r| r[1].clone()).collect();
        assert_eq!(files, ["a", "b", "gone", "ok"]);
    }

    #[test]
    fn verify_rows_orders_every_status_by_severity() {
        let o = outcome(
            vec![
                row("m", ChecksumVerdict::Match),
                row("x", ChecksumVerdict::Unresolvable),
                row("u", ChecksumVerdict::Unreadable(None)),
                row("s", ChecksumVerdict::Missing),
                row("d", ChecksumVerdict::Mismatch),
            ],
            vec![],
        );
        let files: Vec<String> = verify_rows(&o).into_iter().map(|r| r[1].clone()).collect();
        assert_eq!(files, ["d", "s", "u", "x", "m"]);
    }

    /// The reasons keep their key until they are drawn, so they never show a raw key (#2972).
    #[test]
    fn reasons_with_a_key_are_resolved_for_display() {
        crate::tests::i18n::init_i18n();
        let detail = crate::domain::error::ErrorDetail::key("error-detail-not-signed-in");
        let wording = crate::fl!("error-detail-not-signed-in");

        let verdict = verdict_text(&ChecksumVerdict::Unreadable(Some(detail.clone())));
        assert!(verdict.contains(&wording), "{verdict}");
        assert!(!verdict.contains("error-detail-"), "{verdict}");

        let problem = problem_text(&ChecksumSourceProblem::ReadFailed(detail));
        assert!(problem.contains(&wording), "{problem}");
        assert!(!problem.contains("error-detail-"), "{problem}");
    }

    #[test]
    fn source_problems_come_first() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![row("bad", ChecksumVerdict::Mismatch)],
            vec![
                source("ok.sha256", 0, None),
                source("big.sha256", 0, Some(ChecksumSourceProblem::TooLarge)),
                source("e.sha1", 0, Some(ChecksumSourceProblem::NoEntries)),
                source(
                    "r.md5",
                    0,
                    Some(ChecksumSourceProblem::ReadFailed("denied".into())),
                ),
            ],
        );
        let rows = verify_rows(&o);
        let dash = crate::fl!("file-verify-no-algorithm");
        assert_eq!(rows.len(), 4);
        // 4 were verified, so there is a source column. A problem row puts the name in the source
        // column and leaves the File column empty.
        assert_eq!(
            rows[0],
            [
                crate::fl!("checksum-verify-source-too-large"),
                "big.sha256".to_string(),
                String::new(),
                dash.clone()
            ]
        );
        assert_eq!(
            rows[1],
            [
                crate::fl!("checksum-verify-source-no-entries"),
                "e.sha1".to_string(),
                String::new(),
                dash.clone()
            ]
        );
        assert_eq!(
            rows[2],
            [
                crate::fl!("checksum-verify-source-read-failed", message = "denied"),
                "r.md5".to_string(),
                String::new(),
                dash
            ]
        );
        assert_eq!(rows[3][1], "a.sha256");
        assert_eq!(rows[3][2], "bad");
        assert_eq!(rows[3][3], HashAlgorithm::Sha256.label());
    }

    /// With only 1, the columns stay at 3, and a problem row also shows the name in the File
    /// column.
    #[test]
    fn one_source_keeps_three_columns() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![row("f", ChecksumVerdict::Mismatch)],
            vec![source("a.sha256", 0, None)],
        );
        assert_eq!(
            column_headers(&o),
            [
                crate::fl!("checksum-verify-col-status"),
                crate::fl!("checksum-verify-col-file"),
                crate::fl!("checksum-verify-col-algorithm"),
            ]
        );
        assert!(verify_rows(&o).iter().all(|r| r.len() == 3));

        let o = outcome(
            vec![],
            vec![source(
                "big.sha256",
                0,
                Some(ChecksumSourceProblem::TooLarge),
            )],
        );
        assert_eq!(
            verify_rows(&o),
            [[
                crate::fl!("checksum-verify-source-too-large"),
                "big.sha256".to_string(),
                crate::fl!("file-verify-no-algorithm"),
            ]]
        );
    }

    /// With 2 or more, a source column is added, and rows with the same name can be told apart by
    /// which file they came from.
    #[test]
    fn two_sources_add_the_source_column() {
        crate::tests::i18n::init_i18n();
        let from = |name: &str, verdict| ChecksumVerifyRow {
            source_name: name.to_string(),
            ..row("x.txt", verdict)
        };
        let o = outcome(
            vec![
                from("a.sha256", ChecksumVerdict::Match),
                from("b.sha256", ChecksumVerdict::Mismatch),
            ],
            vec![source("a.sha256", 0, None), source("b.sha256", 0, None)],
        );
        assert_eq!(
            column_headers(&o),
            [
                crate::fl!("checksum-verify-col-status"),
                crate::fl!("checksum-verify-col-source"),
                crate::fl!("checksum-verify-col-file"),
                crate::fl!("checksum-verify-col-algorithm"),
            ]
        );
        let rows = verify_rows(&o);
        // The mismatch is lined up first. Both are the same x.txt, but the source column tells them
        // apart.
        assert_eq!(
            rows[0],
            [
                crate::fl!("checksum-verify-status-mismatch"),
                "b.sha256".to_string(),
                "x.txt".to_string(),
                HashAlgorithm::Sha256.label().to_string(),
            ]
        );
        assert_eq!(
            rows[1][..3],
            [
                crate::fl!("checksum-verify-status-match"),
                "a.sha256".to_string(),
                "x.txt".to_string(),
            ]
        );
    }

    /// The heading and each row of the copied text have the same number and order of columns as the
    /// list.
    #[test]
    fn copy_text_header_matches_the_columns() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![row("f", ChecksumVerdict::Mismatch)],
            vec![source("a.sha256", 0, None), source("b.sha256", 0, None)],
        );
        let text = copy_text(&o);
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines[0], column_headers(&o).join("\t"));
        assert_eq!(lines[0].split('\t').count(), 4);
        assert_eq!(lines[1], verify_rows(&o)[0].join("\t"));
        assert_eq!(lines[1].split('\t').count(), 4);
    }

    #[test]
    fn unreadable_message_is_shown_when_present() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![
                row("p", ChecksumVerdict::Unreadable(None)),
                row("q", ChecksumVerdict::Unreadable(Some("locked".into()))),
            ],
            vec![],
        );
        let rows = verify_rows(&o);
        assert_eq!(
            rows[0][0],
            crate::fl!("checksum-verify-status-unreadable-plain")
        );
        assert_eq!(
            rows[1][0],
            crate::fl!("checksum-verify-status-unreadable", message = "locked")
        );
    }

    #[test]
    fn summary_counts_each_status() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![
                row("1", ChecksumVerdict::Match),
                row("2", ChecksumVerdict::Match),
                row("3", ChecksumVerdict::Mismatch),
                row("4", ChecksumVerdict::Missing),
                row("5", ChecksumVerdict::Unreadable(None)),
            ],
            vec![source("a", 0, None)],
        );
        assert_eq!(
            verify_counts(&o),
            VerifyCounts {
                matched: 2,
                mismatched: 1,
                missing: 1,
                unreadable: 1,
                unresolvable: 0,
                unreadable_lines: 0
            }
        );
        // With a count of 0 the additional wording is not shown (the summary is the base sentence
        // only).
        assert_eq!(
            summary_text(&o),
            crate::fl!(
                "checksum-verify-summary",
                matched = 2,
                mismatch = 1,
                missing = 1,
                unreadable = 1
            )
        );

        let o = outcome(
            vec![row("x", ChecksumVerdict::Unresolvable)],
            vec![source("a", 2, None), source("b", 3, None)],
        );
        let counts = verify_counts(&o);
        assert_eq!((counts.unresolvable, counts.unreadable_lines), (1, 5));
        let text = summary_text(&o);
        assert!(text.ends_with(&crate::fl!(
            "checksum-verify-summary-unreadable-lines",
            count = 5
        )));
        assert!(text.contains(&crate::fl!(
            "checksum-verify-summary-unresolvable",
            count = 1
        )));
    }

    #[test]
    fn copy_text_has_header_rows_and_summary() {
        crate::tests::i18n::init_i18n();
        let o = outcome(
            vec![
                row("f", ChecksumVerdict::Mismatch),
                row("g", ChecksumVerdict::Match),
            ],
            vec![],
        );
        let text = copy_text(&o);
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(
            lines[0],
            format!(
                "{}\t{}\t{}",
                crate::fl!("checksum-verify-col-status"),
                crate::fl!("checksum-verify-col-file"),
                crate::fl!("checksum-verify-col-algorithm")
            )
        );
        assert_eq!(lines[1], verify_rows(&o)[0].join("\t"));
        assert_eq!(lines[2], verify_rows(&o)[1].join("\t"));
        assert_eq!(lines[3], "");
        assert_eq!(lines[4], summary_text(&o));
        assert_eq!(lines.len(), 5);
    }
}
