//! The operation log screen (#1449; menu bar "Tools > Operation Log" / command palette
//! `operation-log`).
//!
//! Lists the records of the persistent operation log (`operation_log.jsonl`), newest first, as
//! "Time / Operation / Origin / Result / Target", and shows the destination, full path and error
//! text of the selected row in the detail below. The search box matches the columns of the list
//! and the full text of the detail (including the full path) — a screen for looking up "what
//! happened to the file that disappeared" by name or folder. [Export...] writes **the rows
//! currently shown** to a text file.
//!
//! The pure functions of [`operation_log`](crate::presentation::components::operation_log) build
//! the rows, the search and the export text. This file is only the wiring of the Win32 controls
//! and never touches the log itself (read-only).
//!
//! The rows are a snapshot taken when the dialog opens, and a job that completes during the modal
//! is not listed (the same decision as the notification history, #1411; it appears the next time
//! the dialog is opened).

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_SELECTED, LVITEMW, LVM_DELETEALLITEMS, LVM_GETNEXTITEM,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW,
    LVN_ITEMCHANGED, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT,
    LVS_SHOWSELALWAYS, LVS_SINGLESEL, NMHDR, NMLISTVIEW, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, EN_CHANGE, ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE,
    ES_READONLY, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, PostMessageW, SendMessageW,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_NOTIFY, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::presentation::components::operation_log::{LogRow, export_text, filter_indices};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// `SS_PATHELLIPSIS`. A STATIC style that elides the middle of a long text and keeps its end.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_DETAIL: i32 = 102;
const ID_BTN_EXPORT: i32 = 103;
const ID_SEARCH_LABEL: i32 = 104;
const ID_SEARCH: i32 = 105;
/// The Close button. `IsDialogMessageW` delivers `Esc` as `IDCANCEL`, so it is received under this
/// id. Enter cannot look up the default button and arrives as `IDOK` (see the doc of
/// `notification_history_dialog`), so `on_command` also takes [`id::ID_OK`] on the closing side.
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;
/// Re-fetching the selection (posted so that it is batched; the same as `virtual_trash_dialog`).
const WM_REFRESH_SELECTION: u32 = WM_APP + 1;

// Layout (based on 96 DPI). The width matches the notification history and the Virtual Trash —
// **do not solve it by widening** (#643 widened it to 880 and it ran off the screen on a real
// machine at 150%).
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const SEARCH_Y: i32 = 14;
const SEARCH_H: i32 = 22;
const SEARCH_LABEL_W: i32 = 70;
const SEARCH_X: i32 = MARGIN_H + SEARCH_LABEL_W + 6;
const SEARCH_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H - SEARCH_X;
const LIST_Y: i32 = SEARCH_Y + SEARCH_H + 8;
const LIST_H: i32 = 230;
const DETAIL_Y: i32 = LIST_Y + LIST_H + 8;
const DETAIL_H: i32 = 130;
const SUMMARY_Y: i32 = DETAIL_Y + DETAIL_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
/// The widths of [Export...] and [Close] (96 DPI). The caption of en needs 134 (#2988); pinned by
/// `operation_log_text_fits_every_catalog`.
const BUTTON_WIDTHS: [i32; 2] = [140, 96];
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// The initial widths of "Time / Operation / Origin / Result / Target". The time is a fixed
/// length and operation, origin and result are short words, so the remainder goes to the target.
/// The total is a little smaller than [`CONTENT_W`] to leave room for the vertical scroll bar.
const COL_WIDTHS: [i32; 5] = [150, 100, 70, 90, 315];

struct DialogState {
    /// All rows as of the moment the dialog opened (newest first).
    rows: Vec<LogRow>,
    /// The indexes into `rows` of the rows currently in the list (the result of narrowing by the
    /// search).
    shown: Vec<usize>,
    /// The text currently shown in the detail EDIT. It is not rewritten when unchanged (the same
    /// reason as `job_list_dialog` — every `WM_SETTEXT` discards the range that was selected in
    /// the EDIT).
    shown_detail: String,
    h_font: HFONT,
    dpi: u32,
    refresh_posted: bool,
    /// A one-line message shown in place of the count, such as the result of an export. Cleared
    /// when the search is run again.
    notice: Option<String>,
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

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("operation-log-search-label"))
            .rect(MARGIN_H, SEARCH_Y + 3, SEARCH_LABEL_W, ROW_H)
            .id(ID_SEARCH_LABEL)
            .build()?;
        // Without ES_AUTOHSCROLL a single-line EDIT discards key input at the right edge of the
        // display width (#985).
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .style(WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32))
            .rect(SEARCH_X, SEARCH_Y, SEARCH_W, SEARCH_H)
            .id(ID_SEARCH)
            .build()?;

        // This screen looks at the detail one row at a time, so single selection.
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0
                    | WS_VISIBLE.0
                    | WS_BORDER.0
                    | LVS_REPORT
                    | LVS_SHOWSELALWAYS
                    | LVS_SINGLESEL,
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
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("operation-log-col-time"),
                    crate::fl!("operation-log-col-operation"),
                    crate::fl!("operation-log-col-origin"),
                    crate::fl!("operation-log-col-outcome"),
                    crate::fl!("operation-log-col-target"),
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

        // The detail is a **read-only EDIT** (the same reason as `job_list_dialog` — a path can be
        // selected and copied, and it scrolls even with hundreds of lines). `ES_WANTRETURN` is not
        // set (Enter goes to the closing side).
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
            )
            .rect(MARGIN_H, DETAIL_Y, CONTENT_W, DETAIL_H)
            .id(ID_DETAIL)
            .build()?;

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        // [Export...] and [Close], right-aligned. The default button is the closing one.
        let btn_xs =
            DialogHelper::right_aligned_button_xs(s(DIALOG_CLIENT_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("operation-log-export"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_PUSHBUTTON as u32))
            .rect_raw(
                btn_xs[0],
                s(BUTTON_Y, dpi),
                s(BUTTON_WIDTHS[0], dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_EXPORT)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(
                btn_xs[1],
                s(BUTTON_Y, dpi),
                s(BUTTON_WIDTHS[1], dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_CLOSE)
            // The buttons of the band go in the same group so that the arrow keys move to the
            // neighbor (#1697).
            .group_member(GroupMember::Button)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_SEARCH_LABEL,
                ID_SEARCH,
                ID_LISTVIEW,
                ID_DETAIL,
                ID_SUMMARY,
                ID_BTN_EXPORT,
                ID_BTN_CLOSE,
            ],
            self.h_font,
        );
        Ok(())
    }

    /// Narrows again by the search word and refills the list. The selection and the detail go back
    /// to empty.
    fn apply_filter(&mut self, window: HWND, query: &str) {
        self.shown = filter_indices(&self.rows, query);
        self.fill_list(window);
        self.notice = None;
        self.update_summary(window, query);
        self.update_detail(window);
    }

    fn fill_list(&self, window: HWND) {
        // SAFETY: Inserts rows into the ListView created as a child of `window`.
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
            for (row_index, &index) in self.shown.iter().enumerate() {
                let item = &self.rows[index];
                for (col_index, text) in [
                    &item.time,
                    &item.operation,
                    &item.origin,
                    &item.outcome,
                    &item.target,
                ]
                .iter()
                .enumerate()
                {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut lvitem = LVITEMW {
                        mask: LVIF_TEXT,
                        iItem: row_index as i32,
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

    fn update_summary(&self, window: HWND, query: &str) {
        // Zero items distinguishes "nothing has been recorded yet" from "the search excluded
        // everything".
        let summary = if let Some(notice) = &self.notice {
            notice.clone()
        } else if self.rows.is_empty() {
            crate::fl!("operation-log-empty")
        } else if self.shown.is_empty() {
            crate::fl!("operation-log-no-match")
        } else if query.trim().is_empty() {
            crate::fl!("operation-log-summary", count = self.rows.len())
        } else {
            crate::fl!(
                "operation-log-summary-filtered",
                shown = self.shown.len(),
                total = self.rows.len()
            )
        };
        set_text(window, ID_SUMMARY, &summary);
    }

    /// Shows the detail of the selected row in the EDIT. Empties it when nothing is selected.
    fn update_detail(&mut self, window: HWND) {
        let detail = selected_row(window)
            .and_then(|row| self.shown.get(row))
            .map(|&index| self.rows[index].detail.clone())
            .unwrap_or_default();
        if detail == self.shown_detail {
            return;
        }
        set_text(window, ID_DETAIL, &detail);
        self.shown_detail = detail;
    }

    /// Writes the rows currently shown to a text file. The result is reported on the count line.
    ///
    /// The save dialog (`IFileSaveDialog::Show`) runs a message loop inside the OS, but the
    /// `wnd_proc` of this window falls to the default processing when it cannot borrow the state on
    /// re-entry (the `try_borrow_mut` of `dialog_wnd_proc`), so it is fine to open it while holding
    /// `&mut self`. `WindowState` is not borrowed anywhere in this screen (a snapshot was taken
    /// before opening).
    fn export(&mut self, window: HWND) {
        use crate::presentation::dialogs::export_list_dialog::{SaveFileSpec, choose_save_path};

        let default_name = format!(
            "operation-log-{}.txt",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        let Some(path) = choose_save_path(
            window,
            &SaveFileSpec {
                title: &crate::fl!("operation-log-export-title"),
                filter_label: &crate::fl!("operation-log-export-filter"),
                filter_spec: "*.txt",
                extension: "txt",
                default_name: &default_name,
            },
        ) else {
            return;
        };
        let rows: Vec<&LogRow> = self.shown.iter().map(|&i| &self.rows[i]).collect();
        // Add a BOM so that editors other than Notepad do not mistake the character encoding.
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(export_text(&rows).as_bytes());
        let notice = match std::fs::write(&path, bytes) {
            Ok(()) => crate::fl!(
                "operation-log-export-done",
                count = rows.len(),
                path = path.display().to_string()
            ),
            Err(e) => {
                log::warn!("failed to export the operation log: {e}");
                crate::fl!("operation-log-export-failed", error = e.to_string())
            }
        };
        self.notice = Some(notice);
        let query = get_text(window, ID_SEARCH);
        self.update_summary(window, &query);
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.apply_filter(window, "");
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, code: u32) -> LRESULT {
        match ctrl_id {
            // Narrows again on every character. The matching runs against the lower-cased full text
            // built when the rows were assembled (`LogRow`), so all rows are not rebuilt on every
            // keystroke. Refilling the ListView is proportional to the number of rows — light at
            // the default 1000 items, but with the retained count raised near the upper limit
            // (100000) every keystroke has a visible wait.
            ID_SEARCH if code == EN_CHANGE => {
                let query = get_text(window, ID_SEARCH);
                self.apply_filter(window, &query);
            }
            ID_BTN_EXPORT => self.export(window),
            ID_BTN_CLOSE | id::ID_OK => DialogHelper::restore_parent_and_close(window),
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
        if message == WM_REFRESH_SELECTION {
            self.refresh_posted = false;
            self.update_detail(window);
            return Some(LRESULT(0));
        }
        // A change of the ListView selection arrives only as WM_NOTIFY.
        if message == WM_NOTIFY {
            // SAFETY: The lParam of WM_NOTIFY points to the sender's NMHDR.
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == ID_LISTVIEW as usize && header.code == LVN_ITEMCHANGED {
                // SAFETY: The lParam of LVN_ITEMCHANGED points to an NMLISTVIEW.
                let change = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                let selection_changed = change.uChanged.contains(LVIF_STATE)
                    && ((change.uOldState ^ change.uNewState) & LVIS_SELECTED.0) != 0;
                // A selection move sends two notifications, "the row that was deselected" and "the
                // row that was selected", so the re-fetch is posted to batch it into one.
                if selection_changed && !self.refresh_posted {
                    self.refresh_posted = true;
                    // SAFETY: Only posts to its own window.
                    unsafe {
                        let _ =
                            PostMessageW(Some(window), WM_REFRESH_SELECTION, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// The row selected in the ListView (single selection).
fn selected_row(window: HWND) -> Option<usize> {
    // SAFETY: Only queries the ListView that is a child of `window`.
    unsafe {
        let lv = GetDlgItem(Some(window), ID_LISTVIEW).ok()?;
        let index = SendMessageW(
            lv,
            LVM_GETNEXTITEM,
            Some(WPARAM(usize::MAX)),
            Some(LPARAM(LVNI_SELECTED as isize)),
        )
        .0;
        (index >= 0).then_some(index as usize)
    }
}

fn get_text(window: HWND, ctrl_id: i32) -> String {
    let Ok(ctrl) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
        return String::new();
    };
    // SAFETY: Only reads the text of the child control into a buffer of that length.
    unsafe {
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(ctrl, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is null-terminated. It is passed only for the duration of the call.
        unsafe {
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

/// Opens the operation log screen (modal). The rows are a snapshot taken when it opens (newest
/// first).
pub fn show(parent: HWND, rows: Vec<LogRow>, h_font: HFONT) {
    // SAFETY: `parent` is a valid window. 0 means the query failed (fall to the default 96).
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState {
        rows,
        shown: Vec::new(),
        shown_detail: String::new(),
        h_font,
        dpi,
        refresh_posted: false,
        notice: None,
    }));
    let state_ptr = Rc::into_raw(state);

    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerOperationLogDialog"),
        title: &crate::fl!("operation-log-title"),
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
            log::error!("failed to create the operation log dialog: {e}");
            // SAFETY: If `register_and_create_window` failed, ownership was not transferred.
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
            return;
        }
    };

    DialogHelper::run_modal_loop(parent, handle);
    // SAFETY: The window is already destroyed once the modal loop exits. Ownership is reclaimed
    // here.
    unsafe {
        let _ = Rc::from_raw(state_ptr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The captions of the buttons fit their width in every catalog (#2988). [Export...] was cut
    /// off in en.
    #[test]
    fn operation_log_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::assert_button_fits_in_every_catalog;

        assert_button_fits_in_every_catalog("operation-log-export", BUTTON_WIDTHS[0]);
        assert_button_fits_in_every_catalog("common-close", BUTTON_WIDTHS[1]);
    }

    /// The buttons do not stick out of the client area (the same check as
    /// `notification_history_dialog`).
    #[test]
    fn the_buttons_fit_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let xs = DialogHelper::right_aligned_button_xs(client, &BUTTON_WIDTHS, dpi);
            assert_eq!(xs.len(), 2);
            assert!(xs[0] >= 0, "{dpi} DPI: the left button sticks out");
            assert!(
                xs[0] + s(BUTTON_WIDTHS[0], dpi) <= xs[1],
                "{dpi} DPI: the buttons overlap each other"
            );
            assert!(
                xs[1] + s(BUTTON_WIDTHS[1], dpi) <= client,
                "{dpi} DPI: the button sticks out past the client right edge {client}"
            );
        }
    }

    /// The total width of the columns does not exceed the width of the list (if it does, a
    /// horizontal scroll bar appears in the initial display).
    #[test]
    fn the_columns_fit_inside_the_list() {
        let total: i32 = COL_WIDTHS.iter().sum();
        assert!(
            total <= CONTENT_W,
            "the column total {total}px exceeds the list width {CONTENT_W}px"
        );
    }

    /// The vertically stacked elements do not overlap from the top down, and fit in the client
    /// area down to the button band. Look at the scaled values for each DPI (the truncation at
    /// every stage can make them cut into each other).
    #[test]
    fn the_rows_stack_downward_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let bottom = |y: i32, h: i32| s(y, dpi) + s(h, dpi);
            assert!(
                bottom(SEARCH_Y, SEARCH_H) <= s(LIST_Y, dpi),
                "{dpi}: search box"
            );
            assert!(bottom(LIST_Y, LIST_H) <= s(DETAIL_Y, dpi), "{dpi}: list");
            assert!(
                bottom(DETAIL_Y, DETAIL_H) <= s(SUMMARY_Y, dpi),
                "{dpi}: detail"
            );
            assert!(
                bottom(SUMMARY_Y, ROW_H) <= s(BUTTON_AREA_TOP, dpi),
                "{dpi}: count line"
            );
            assert!(
                bottom(BUTTON_Y, BUTTON_H) <= s(DIALOG_CLIENT_HEIGHT, dpi),
                "{dpi}: buttons"
            );
            assert!(
                s(SEARCH_X, dpi) + s(SEARCH_W, dpi) <= s(DIALOG_CLIENT_WIDTH, dpi),
                "{dpi}: the search box sticks out to the right"
            );
        }
    }
}
