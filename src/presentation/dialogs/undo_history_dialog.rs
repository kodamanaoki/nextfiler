//! The Undo History list (#1463; Edit menu "Undo History" / command palette `undo-history`).
//!
//! `Z` reverts only the last operation. This lists the operations that can be undone, newest
//! first, as "Time / Operation / Target / Location / Status", and is the entry point for undoing
//! **only the steps you selected** (multiple selection is allowed). A step whose items were changed
//! by a later operation cannot be undone unless that later operation is selected with it — the
//! rule lives in
//! [`selective`](crate::presentation::windows::window_state::undo_controller::selective), and this
//! screen only reflects the verdict on the selection ([`selection_verdict`]) in the summary line
//! and the button.
//!
//! The screen **only returns the ids of the selected steps** and never touches the history.
//! Whether to undo them is decided after it closes, when the caller looks the steps up in the
//! history again by id (so that even if a job completes during the modal and the history moves, a
//! step other than the one that was seen is not undone).

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_SELECTED, LVITEMW, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVN_ITEMCHANGED, LVNI_SELECTED,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, NM_DBLCLK, NMHDR,
    NMLISTVIEW, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, BS_PUSHBUTTON, GetDlgItem, PostMessageW, SendMessageW, SetWindowTextW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COMMAND, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_DISABLED, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::components::undo_history::{
    RowStatus, SelectionVerdict, UndoHistoryLabels, UndoHistoryRow, history_rows, selection_verdict,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::windows::window_state::file_operation_logic::FileOperationLogic;
use crate::presentation::windows::window_state::undo_controller::HistoryEntry;

/// `SS_PATHELLIPSIS`. A STATIC style that elides the middle of a long text and keeps its end.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_BTN_UNDO: i32 = 102;
/// The Close button. `IsDialogMessageW` delivers `Esc` as `IDCANCEL`, so it is received under this
/// id.
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;
/// Re-fetching the selection (posted so that it is batched; see `LVN_ITEMCHANGED` in
/// `on_message`). Only this window receives it, so it does not collide with the `WM_APP` family of
/// other windows.
const WM_REFRESH_SELECTION: u32 = WM_APP + 1;

// Layout (based on 96 DPI). The width matches `notification_history_dialog` — **do not solve it by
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
/// The same width as [`DialogHelper::calc_right_aligned_buttons`], which decides the position (see
/// the doc of the constant of the same name in `notification_history_dialog`).
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// The initial widths of "Time / Operation / Target / Location / Status". The time is a
/// fixed-length `09:05:07`. The total is a little smaller than [`CONTENT_W`] to leave room for the
/// vertical scroll bar.
const COL_WIDTHS: [i32; 5] = [70, 110, 220, 220, 110];

struct DialogState {
    rows: Vec<UndoHistoryRow>,
    h_font: HFONT,
    dpi: u32,
    /// The current selection (indexes into `rows`). Re-fetched on the selection change
    /// notification.
    selected: Vec<usize>,
    /// Whether a re-fetch of the selection has been posted ([`WM_REFRESH_SELECTION`]).
    refresh_posted: bool,
    /// The ids of the steps confirmed with [Undo]. Returned to the caller after the dialog closes.
    result: Option<Vec<u64>>,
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
        // Multiple selection (`LVS_SINGLESEL` is not set). The premise is that you select it
        // together with the operation that blocks it.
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
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                let cols = [
                    crate::fl!("undo-history-col-time"),
                    crate::fl!("undo-history-col-operation"),
                    crate::fl!("undo-history-col-target"),
                    crate::fl!("undo-history-col-location"),
                    crate::fl!("undo-history-col-status"),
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

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        // [Undo] is disabled until something is selected. The default button is [Close] — Enter
        // does nothing when nothing is selected or the selection cannot be undone. Enter on a
        // selection that can be undone undoes it (the `ID_OK` arm of `on_command`, because
        // pressing Enter after selecting in the list means the intent to undo).
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("undo-history-button-undo"))
            .style(WS_CHILD | WS_VISIBLE | WS_DISABLED | WINDOW_STYLE(BS_PUSHBUTTON as u32))
            .rect_raw(
                btn_xs[0],
                s(BUTTON_Y, dpi),
                s(BUTTON_W, dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_UNDO)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(
                btn_xs[1],
                s(BUTTON_Y, dpi),
                s(BUTTON_W, dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_CLOSE)
            // The second button of the band goes in the same group so that the arrow keys move to
            // the neighbor (#1697).
            .group_member(GroupMember::Button)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_LISTVIEW, ID_SUMMARY, ID_BTN_UNDO, ID_BTN_CLOSE],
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
                let status = status_text(item.status);
                let cells = [
                    &item.time,
                    &item.operation,
                    &item.target,
                    &item.location,
                    &status,
                ];
                for (col_index, text) in cells.iter().enumerate() {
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

    /// Re-fetches the ListView selection and reflects it in the summary line and the enabled state
    /// of [Undo].
    fn refresh_selection(&mut self, window: HWND) {
        self.selected = selected_rows(window);
        let verdict = selection_verdict(&self.rows, &self.selected);
        let summary = if self.rows.is_empty() {
            crate::fl!("undo-history-empty")
        } else {
            summary_text(&self.rows, &verdict)
        };
        let mut wide: Vec<u16> = summary.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is null-terminated. It is passed only for the duration of the call. The
        // child windows were created by `window`.
        unsafe {
            if let Ok(label) = GetDlgItem(Some(window), ID_SUMMARY) {
                let _ = SetWindowTextW(label, windows::core::PCWSTR(wide.as_mut_ptr()));
            }
            if let Ok(btn) = GetDlgItem(Some(window), ID_BTN_UNDO) {
                let _ = EnableWindow(btn, matches!(verdict, SelectionVerdict::Ready { .. }));
            }
        }
    }

    /// If the current selection can be undone, notes the ids and closes. Does nothing for a
    /// selection that cannot be undone (the button is disabled, but Enter and a double click come
    /// here without going through the button).
    fn confirm(&mut self, window: HWND) {
        self.selected = selected_rows(window);
        if !matches!(
            selection_verdict(&self.rows, &self.selected),
            SelectionVerdict::Ready { .. }
        ) {
            return;
        }
        self.result = Some(self.selected.iter().map(|&r| self.rows[r].id).collect());
        DialogHelper::restore_parent_and_close(window);
    }
}

/// Collects the selected rows of the ListView from the top down.
fn selected_rows(window: HWND) -> Vec<usize> {
    let mut rows = Vec::new();
    // SAFETY: Only queries the ListView that is a child of `window`.
    unsafe {
        let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
            return rows;
        };
        let mut index: isize = -1;
        loop {
            index = SendMessageW(
                lv,
                LVM_GETNEXTITEM,
                Some(WPARAM(index as usize)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
            .0;
            if index < 0 {
                break;
            }
            rows.push(index as usize);
        }
    }
    rows
}

fn status_text(status: RowStatus) -> String {
    match status {
        RowStatus::Ready => crate::fl!("undo-history-status-ready"),
        RowStatus::NotReversible => crate::fl!("undo-history-status-not-reversible"),
        RowStatus::Blocked => crate::fl!("undo-history-status-blocked"),
    }
}

/// The name that points to an operation in the summary line. The target is appended when there is
/// one (when rows of the same kind line up, the operation name alone cannot point to one).
fn row_label(row: &UndoHistoryRow) -> String {
    if row.target.is_empty() {
        row.operation.clone()
    } else {
        format!("{}: {}", row.operation, row.target)
    }
}

fn summary_text(rows: &[UndoHistoryRow], verdict: &SelectionVerdict) -> String {
    match verdict {
        SelectionVerdict::NoneSelected => crate::fl!("undo-history-summary-none"),
        SelectionVerdict::Ready { count } => {
            crate::fl!("undo-history-summary-ready", count = count.to_owned())
        }
        SelectionVerdict::NotReversible { row } => crate::fl!(
            "undo-history-summary-not-reversible",
            operation = row_label(&rows[*row])
        ),
        SelectionVerdict::BlockedBy { row, by } => crate::fl!(
            "undo-history-summary-blocked",
            operation = row_label(&rows[*row]),
            by = row_label(&rows[*by])
        ),
        SelectionVerdict::BlockedByIrreversible { row, by } => crate::fl!(
            "undo-history-summary-blocked-irreversible",
            operation = row_label(&rows[*row]),
            by = row_label(&rows[*by])
        ),
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.fill_list(window);
        self.refresh_selection(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            // Enter cannot look up the default button and arrives as `IDOK` (the doc of
            // `ID_BTN_CLOSE` in `notification_history_dialog`). Pressing Enter after selecting in
            // the list means the intent to undo, so it is confirmed only for a selection that can
            // be undone. Nothing happens for a selection that cannot be undone.
            ID_BTN_UNDO | id::ID_OK => self.confirm(window),
            ID_BTN_CLOSE => DialogHelper::restore_parent_and_close(window),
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
            self.refresh_selection(window);
            return Some(LRESULT(0));
        }
        // A change of the ListView selection and a double click arrive only as WM_NOTIFY.
        if message == WM_NOTIFY {
            // SAFETY: The lParam of WM_NOTIFY points to the sender's NMHDR.
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == ID_LISTVIEW as usize {
                if header.code == LVN_ITEMCHANGED {
                    // SAFETY: The lParam of LVN_ITEMCHANGED points to an NMLISTVIEW.
                    let change = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    let selection_changed = change.uChanged.contains(LVIF_STATE)
                        && ((change.uOldState ^ change.uNewState) & LVIS_SELECTED.0) != 0;
                    // Select All (Ctrl+A) sends as many notifications as there are rows at once.
                    // Recounting the selection each time would be quadratic in the number of
                    // rows, so the re-fetch is posted to batch it into one.
                    if selection_changed && !self.refresh_posted {
                        self.refresh_posted = true;
                        // SAFETY: Only posts to its own window.
                        unsafe {
                            let _ = PostMessageW(
                                Some(window),
                                WM_REFRESH_SELECTION,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                } else if header.code == NM_DBLCLK {
                    // Closing here would destroy the parent in the middle of the processing of the
                    // ListView that sent the notification. It is posted as a press of [Undo] and
                    // confirmed after returning from the notification.
                    // SAFETY: Only posts to its own window.
                    unsafe {
                        let _ = PostMessageW(
                            Some(window),
                            WM_COMMAND,
                            WPARAM(ID_BTN_UNDO as usize),
                            LPARAM(0),
                        );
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

/// Builds the display rows from the history. The texts are resolved in the current locale **on
/// every call**.
///
/// It is separate from [`show`] so that **the borrow of the history is not carried into the modal
/// loop** (the same reason as `notification_history_dialog::rows_for`: if a completion
/// notification arrives during the loop, a `&mut` stands on the same `undo_stack`).
pub fn rows_for(stack: &[HistoryEntry]) -> Vec<UndoHistoryRow> {
    history_rows(
        stack,
        &UndoHistoryLabels {
            operation: &FileOperationLogic::get_operation_name,
            more: &|first, count| {
                crate::fl!(
                    "undo-history-more",
                    first = first.to_string(),
                    count = count
                )
            },
        },
    )
}

/// Opens the Undo History (modal). If it is closed with [Undo], returns the ids of the selected
/// steps.
///
/// The rows are a snapshot taken when the dialog opens ([`rows_for`]). Whether the returned ids may
/// be undone is judged again by the caller against the current history.
pub fn show(parent: HWND, rows: Vec<UndoHistoryRow>, h_font: HFONT) -> Option<Vec<u64>> {
    // SAFETY: `parent` is a valid window. 0 means the query failed (fall to the default 96).
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState {
        rows,
        h_font,
        dpi,
        selected: Vec::new(),
        refresh_posted: false,
        result: None,
    }));
    let state_ptr = Rc::into_raw(state);

    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerUndoHistoryDialog"),
        title: &crate::fl!("undo-history-title"),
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
            log::error!("Failed to create the Undo History list: {e}");
            // SAFETY: If `register_and_create_window` failed, ownership was not transferred.
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
            return None;
        }
    };

    DialogHelper::run_modal_loop(parent, handle);
    // SAFETY: The window is already destroyed once the modal loop exits. Ownership is reclaimed
    // here.
    let state = unsafe { Rc::from_raw(state_ptr) };
    state.borrow_mut().result.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The buttons do not stick out of the client area (for the same reason as the test of the same
    /// name in `notification_history_dialog`, look at the scaled values for each DPI).
    #[test]
    fn the_buttons_fit_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let width = s(BUTTON_W, dpi);
            let xs = DialogHelper::calc_right_aligned_buttons(client, 2, dpi);
            assert_eq!(xs.len(), 2);
            assert!(
                xs[0] >= 0,
                "{dpi} DPI: button left of the edge (x={})",
                xs[0]
            );
            assert!(
                xs[0] + width <= xs[1],
                "{dpi} DPI: the buttons overlap each other"
            );
            assert!(
                xs[1] + width <= client,
                "{dpi} DPI: the button sticks out {} past the client right edge {client}",
                xs[1] + width - client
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

    /// The vertically stacked elements do not overlap, and fit in the client area down to the
    /// button band.
    #[test]
    fn the_rows_stack_downward_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            assert!(s(LIST_Y, dpi) + s(LIST_H, dpi) <= s(SUMMARY_Y, dpi));
            assert!(s(SUMMARY_Y, dpi) + s(ROW_H, dpi) <= s(BUTTON_AREA_TOP, dpi));
            assert!(s(BUTTON_AREA_TOP, dpi) <= s(BUTTON_Y, dpi));
            assert!(s(BUTTON_Y, dpi) + s(BUTTON_H, dpi) <= s(DIALOG_CLIENT_HEIGHT, dpi));
        }
    }
}
