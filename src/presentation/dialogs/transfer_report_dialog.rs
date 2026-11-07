//! The list of items a transfer did not carry (#1904).
//!
//! Shown when a copy / move finishes with at least one skipped or failed item. The selected rows
//! are handed straight to a retry (submitting the job is the work of [`TransferReportController`];
//! this only **returns the selected sources** — if the dialog submitted the job, it would open the
//! progress dialog from inside the modal loop).
//!
//! **The list is "Name / Location / Reason".** The parent folder is shown in the location because
//! what is listed is not necessarily top-level — when `box` is carried and `box\a\readme.txt` and
//! `box\b\readme.txt` fail, the name alone would put two identical rows side by side.
//!
//! The rows are built by the pure function
//! [`report_rows`](crate::presentation::windows::window_state::transfer_report_controller::report_rows)
//! (the same shape as `sync_preview_dialog` / `file_verify_dialog`), so unit tests can pin the
//! order and the texts without creating any Win32 control.
//!
//! [`TransferReportController`]:
//!     crate::presentation::windows::window_state::TransferReportController

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_TEXT, LVIS_STATEIMAGEMASK, LVITEMW, LVM_GETITEMSTATE, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_CHECKBOXES,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetDlgItem, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::domain::file_system::{FailureDetail, UnfinishedItem};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::error_notification::ErrorPresenter;
use crate::presentation::windows::window_state::transfer_report_controller::{
    ReportLabels, ReportRow, has_verify_rows, report_rows, verify_reason_labels,
};

/// `SS_PATHELLIPSIS`. A STATIC style that elides the middle of a long text and keeps its end.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

/// The kind of the list heading and summary (#1387 / #2621). "Not transferred" does not fit when
/// there are verification rows, so the verification version is used, and for a move the version
/// that says the sources were kept is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportKind {
    Copy,
    CopyVerify,
    Move,
    MoveVerify,
}

fn report_kind(is_move: bool, has_verify: bool) -> ReportKind {
    match (is_move, has_verify) {
        (false, false) => ReportKind::Copy,
        (false, true) => ReportKind::CopyVerify,
        (true, false) => ReportKind::Move,
        (true, true) => ReportKind::MoveVerify,
    }
}

/// `fl!` cannot look up a key unless it is a literal, so each kind is resolved in its own arm.
fn report_title(kind: ReportKind) -> String {
    match kind {
        ReportKind::Copy => crate::fl!("transfer-report-title-copy"),
        ReportKind::CopyVerify => crate::fl!("transfer-report-title-copy-verify"),
        ReportKind::Move => crate::fl!("transfer-report-title-move"),
        ReportKind::MoveVerify => crate::fl!("transfer-report-title-move-verify"),
    }
}

fn report_summary(kind: ReportKind, count: usize) -> String {
    match kind {
        ReportKind::Copy | ReportKind::Move => crate::fl!("transfer-report-summary", count = count),
        ReportKind::CopyVerify => crate::fl!("transfer-report-summary-verify", count = count),
        ReportKind::MoveVerify => crate::fl!("transfer-report-summary-verify-move", count = count),
    }
}

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
/// Retry. **Not using `id::ID_OK`** is intentional: even if `IsDialogMessageW` drops VK_RETURN
/// to IDOK nobody receives it, i.e. **Enter does not start a transfer**. The list is something
/// you press after checking rows, so a file operation running on a single press of Enter is closer
/// to an accident (unlike `sync_preview_dialog`, which assigns `ID_OK` to its main button, what
/// this leads to is harder to take back). Closing works with Esc (`ID_CANCEL`).
const ID_RETRY: i32 = 102;

// Layout (based on 96 DPI). The width matches `file_verify_dialog` — **do not solve it by
// widening** (#643 widened it to 880 and it ran off the screen on a real machine at 150%).
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 300;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
/// The widths of [Retry] and [Close] (96 DPI) (#2988); pinned by
/// `transfer_report_text_fits_every_catalog`.
///
/// **The position and the drawn width both come from this one table**
/// ([`DialogHelper::right_aligned_button_xs`]). When its own width (110) was kept next to positions
/// computed for the helper's 96, on a real machine at 144 DPI the right button stuck out of the
/// client area by 3px and the two buttons overlapped by 3px — the width must not be kept in two
/// places.
const BUTTON_WIDTHS: [i32; 2] = [170, 96];
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// The initial widths of "Name / Location / Reason". The location gets to be the longest, so it
/// is given the most room.
const COL_WIDTHS: [i32; 3] = [200, 340, 200];

struct DialogState {
    rows: Vec<ReportRow>,
    /// The indexes of the rows selected for the retry (`rows` and the report are in the same order
    /// and have the same count). Written when leaving the modal.
    selected: Rc<RefCell<Vec<usize>>>,
    h_font: HFONT,
    dpi: u32,
    /// Whether the list has verification rows (#1387). Switches the summary text.
    has_verify: bool,
    is_move: bool,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        // SAFETY: Initializes the common controls. Repeated calls are harmless.
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        // Select with check boxes (`LVS_EX_CHECKBOXES`). **Do not substitute the selection
        // (highlight)** — the list can have dozens of rows, and if the earlier selection is lost
        // every time you scroll and pick again, you cannot finish selecting. It is not single
        // selection either (the items to retry usually come as several in a group).
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
            ))
            .rect(MARGIN_H, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        // SAFETY: Sends the initialization message to the ListView just created.
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_CHECKBOXES) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("transfer-report-col-name"),
                    crate::fl!("transfer-report-col-location"),
                    crate::fl!("transfer-report-col-reason"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH,
                        cx: s(COL_WIDTHS[index], dpi),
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

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        let btn_xs =
            DialogHelper::right_aligned_button_xs(s(DIALOG_CLIENT_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
        let btn_y = s(BUTTON_Y, dpi);
        for (index, (ctrl_id, text)) in [
            (ID_RETRY, crate::fl!("transfer-report-retry")),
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
            // From the second button of the band on, they go in the same group so that the arrow
            // keys move to the neighbor.
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_LISTVIEW, ID_SUMMARY, ID_RETRY, id::ID_CANCEL],
            self.h_font,
        );
        Ok(())
    }

    fn fill_list(&self, window: HWND) {
        // SAFETY: Inserts rows into the ListView created as a child of `window`.
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            for (row, item) in self.rows.iter().enumerate() {
                // The reason is the "kind" plus the detail (if any). The detail is not a separate
                // column because one more column that only failed rows fill in would leave a
                // list of skips alone full of blanks.
                let reason = if item.detail.is_empty() {
                    item.reason.clone()
                } else {
                    format!("{}: {}", item.reason, item.detail)
                };
                for (col_index, text) in [&item.name, &item.location, &reason].iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut lvitem = LVITEMW {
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
                    SendMessageW(
                        lv,
                        msg,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut lvitem as *mut _ as isize)),
                    );
                }
            }
        }
    }

    /// Collects the indexes of the checked rows.
    ///
    /// **It does not return the source paths** (#2648). If rows with the same path but different
    /// source file systems (a cross-FS aggregated listing) line up, the side that maps back by
    /// path would select both with the check of one.
    ///
    /// **The check state is read with `LVIS_STATEIMAGEMASK` of `LVM_GETITEMSTATE`.** A state image
    /// index of 2 means checked (1 is unchecked) — it is a different thing from `LVIS_SELECTED`,
    /// and reading that would return "the highlighted rows".
    fn checked_rows(&self, window: HWND) -> Vec<usize> {
        // SAFETY: Queries the state of the ListView that is a child of `window`.
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return Vec::new();
            };
            self.rows
                .iter()
                .enumerate()
                .filter(|(index, _)| {
                    let state = SendMessageW(
                        lv,
                        LVM_GETITEMSTATE,
                        Some(WPARAM(*index)),
                        Some(LPARAM(LVIS_STATEIMAGEMASK.0 as isize)),
                    );
                    (state.0 as u32) >> 12 == 2
                })
                .map(|(index, _)| index)
                .collect()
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
        let summary = report_summary(report_kind(self.is_move, self.has_verify), self.rows.len());
        let mut wide: Vec<u16> = summary.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is null-terminated. It is passed only for the duration of the call.
        unsafe {
            if let Ok(label) = GetDlgItem(Some(window), ID_SUMMARY) {
                let _ = SetWindowTextW(label, windows::core::PCWSTR(wide.as_mut_ptr()));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            ID_RETRY => {
                *self.selected.borrow_mut() = self.checked_rows(window);
                DialogHelper::restore_parent_and_close(window);
            }
            // Closing is treated as nothing selected. **Do not clear `selected` here** — the
            // default stays empty, so not writing to it means "do not retry".
            id::ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// Shows the list and returns **the indexes of the rows selected for the retry** (positions in
/// `unfinished`; empty if nothing is selected).
///
/// Submitting is not done here (see the head of the module). `is_move` is used only to choose the
/// texts — "not transferred" means something different for a copy and for a move (for a move the
/// item remains at the source).
pub fn show(
    parent: HWND,
    unfinished: &[UnfinishedItem],
    is_move: bool,
    h_font: HFONT,
) -> Vec<usize> {
    // SAFETY: `parent` is a valid window. 0 means the query failed (fall to the default 96).
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    // The detail of the reason is resolved in the current locale **on every display** (#1652). The
    // `Display` of `AppError` is a developer-facing string fixed in English, so going through it
    // would show English even in ja.
    let (mismatch, unreadable, not_verified) = verify_reason_labels(is_move);
    let rows = report_rows(
        unfinished,
        &ReportLabels {
            skipped: &crate::fl!("transfer-report-reason-skipped"),
            failed: &crate::fl!("transfer-report-reason-failed"),
            unknown: &crate::fl!("transfer-report-reason-unknown"),
            not_attempted: &crate::fl!("transfer-report-reason-not-attempted"),
            mismatch: &mismatch,
            unreadable: &unreadable,
            not_verified: &not_verified,
        },
        &|detail| match detail {
            FailureDetail::Raw(text) => text.clone(),
            FailureDetail::Localized { key, args } => ErrorPresenter::localize_parts(key, args),
        },
    );
    let has_verify = has_verify_rows(unfinished);
    let selected: Rc<RefCell<Vec<usize>>> = Rc::new(RefCell::new(Vec::new()));
    let state = Rc::new(RefCell::new(DialogState {
        rows,
        selected: selected.clone(),
        h_font,
        dpi,
        has_verify,
        is_move,
    }));
    let state_ptr = Rc::into_raw(state.clone());

    // "Items Not Copied" does not fit a verification row (carried but does not match, etc.)
    // (#1387).
    let title = report_title(report_kind(is_move, has_verify));
    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerTransferReportDialog"),
        title: &title,
        width: s(DIALOG_CLIENT_WIDTH, dpi),
        height: s(DIALOG_CLIENT_HEIGHT, dpi),
        style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
        ex_style: WINDOW_EX_STYLE::default(),
        wnd_proc: dialog_wnd_proc::<DialogState>,
        state_ptr: state_ptr as *mut _,
        dpi,
    });
    let handle = match handle {
        Ok(handle) => handle,
        Err(e) => {
            log::error!("Failed to create the transfer report list: {e}");
            // SAFETY: If `register_and_create_window` failed, ownership was not transferred.
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
            return Vec::new();
        }
    };

    DialogHelper::run_modal_loop(parent, handle);
    // SAFETY: The window is already destroyed once the modal loop exits. Ownership is reclaimed
    // here.
    unsafe {
        let _ = Rc::from_raw(state_ptr);
    }
    selected.borrow().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every combination of the heading and summary choices (#2621). Compares the real texts, and
    /// catches a key returned as it is and texts that coincide between combinations (a wrong
    /// choice).
    ///
    /// Fails when: the copy heading / summary is chosen for a move verification row, the
    /// verification version is chosen with no verification row, or the translation of the move
    /// version cannot be looked up.
    #[test]
    fn title_and_summary_cover_every_combination() {
        crate::tests::i18n::init_i18n();
        assert_eq!(report_kind(false, false), ReportKind::Copy);
        assert_eq!(report_kind(false, true), ReportKind::CopyVerify);
        assert_eq!(report_kind(true, false), ReportKind::Move);
        assert_eq!(report_kind(true, true), ReportKind::MoveVerify);

        let kinds = [
            ReportKind::Copy,
            ReportKind::CopyVerify,
            ReportKind::Move,
            ReportKind::MoveVerify,
        ];
        let titles: Vec<String> = kinds.iter().map(|k| report_title(*k)).collect();
        for (i, t) in titles.iter().enumerate() {
            assert!(!t.starts_with("transfer-report-"), "left as the key: {t}");
            assert!(
                !titles[..i].contains(t),
                "same heading as another kind: {t}"
            );
        }
        let summaries: Vec<String> = kinds.iter().map(|k| report_summary(*k, 3)).collect();
        for s in &summaries {
            assert!(!s.starts_with("transfer-report-"), "left as the key: {s}");
        }
        // Without verification rows the summary is shared by copy and move; the two with
        // verification differ from each other.
        assert_eq!(summaries[0], summaries[2]);
        assert_ne!(summaries[1], summaries[0]);
        assert_ne!(summaries[3], summaries[0]);
        assert_ne!(summaries[3], summaries[1]);
    }

    /// The reasons for a move are resolved with the move version of the keys and differ in wording
    /// from the copy version (#2621).
    ///
    /// Fails when: the copy reason appears for a move, or the move key is missing from the ftl
    /// (the key is returned as it is).
    #[test]
    fn move_reasons_resolve_to_the_move_wording() {
        crate::tests::i18n::init_i18n();
        let copy = verify_reason_labels(false);
        let mv = verify_reason_labels(true);
        for (m, c, key) in [
            (
                &mv.0,
                &copy.0,
                "transfer-report-reason-verify-mismatch-move",
            ),
            (
                &mv.1,
                &copy.1,
                "transfer-report-reason-verify-unreadable-move",
            ),
            (&mv.2, &copy.2, "transfer-report-reason-not-verified-move"),
        ] {
            assert_ne!(m, key, "the translation of the move version was not found");
            assert_ne!(m, c, "the move has the same wording as the copy");
        }
    }

    /// Every caption fits the control that shows it, in every catalog (#2988): the two buttons
    /// ([Retry] was cut off in en) and the three column headers (about 12 px of margin around the
    /// text).
    #[test]
    fn transfer_report_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_line_fits_in_every_catalog,
        };

        assert_button_fits_in_every_catalog("transfer-report-retry", BUTTON_WIDTHS[0]);
        assert_button_fits_in_every_catalog("common-close", BUTTON_WIDTHS[1]);
        for (key, width) in [
            ("transfer-report-col-name", COL_WIDTHS[0]),
            ("transfer-report-col-location", COL_WIDTHS[1]),
            ("transfer-report-col-reason", COL_WIDTHS[2]),
        ] {
            assert_line_fits_in_every_catalog(key, width, 12);
        }
    }

    /// **The button band does not stick out of the client area and does not overlap its
    /// neighbor.**
    ///
    /// The position and the drawn width both come from [`BUTTON_WIDTHS`] — **keeping the width in
    /// two places breaks silently the moment the values drift**. In fact, when its own 110 was put
    /// there, on a real machine at 144 DPI the right button went 3px past the client right edge and
    /// the two overlapped by 3px. The text is not cut off, so **a test that measures the length of
    /// the text does not catch it**.
    ///
    /// Several DPIs are checked to catch the differences that appear only with the rounding after
    /// scaling (this defect was found on a real machine at 144 DPI).
    #[test]
    fn the_button_row_fits_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let xs = DialogHelper::right_aligned_button_xs(client, &BUTTON_WIDTHS, dpi);
            assert_eq!(xs.len(), 2);
            assert!(
                xs[0] >= 0,
                "{dpi} DPI: the left button is outside the client left edge (x={})",
                xs[0]
            );
            assert!(
                xs[0] + s(BUTTON_WIDTHS[0], dpi) <= xs[1],
                "{dpi} DPI: the buttons overlap (left {}..{}, right {})",
                xs[0],
                xs[0] + s(BUTTON_WIDTHS[0], dpi),
                xs[1]
            );
            assert!(
                xs[1] + s(BUTTON_WIDTHS[1], dpi) <= client,
                "{dpi} DPI: the right button sticks out {} past the client right edge {client}",
                xs[1] + s(BUTTON_WIDTHS[1], dpi) - client
            );
        }
    }
}
