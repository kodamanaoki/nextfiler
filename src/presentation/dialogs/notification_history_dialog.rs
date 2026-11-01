//! The notification history list (#1411; menu bar "Tools > Notification History" / command
//! palette).
//!
//! A toast disappears after 3 seconds by default, so there was no way to check a notification you
//! missed. This is a read-only screen that shows the most recent notifications collected in
//! [`NotificationHistory`], newest first, as "Time / Kind / Message", and never touches the history
//! itself.
//!
//! The rows are built by the pure function [`history_rows`] (the same shape as
//! `transfer_report_dialog` / `sync_preview_dialog` / `file_verify_dialog`), so unit tests can pin
//! the order and the format without creating any Win32 control.
//!
//! For **what does not go into the history**, see the module comment of
//! [`notification_history`](crate::presentation::components::notification_history).

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_INSERTCOLUMNW, LVM_INSERTITEMW,
    LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT,
    LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, GetDlgItem, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::components::notification_history::{
    HistoryRow, KindLabels, NotificationHistory, history_rows,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// `SS_PATHELLIPSIS`. A STATIC style that elides the middle of a long text and keeps its end.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
/// The Close button. `IsDialogMessageW` delivers `Esc` as `IDCANCEL`, so it is received under this
/// id (the same handling as `about_dialog`).
///
/// Even with `BS_DEFPUSHBUTTON` **Enter does not necessarily arrive under this id**. A window of a
/// custom class does not answer `DM_GETDEFID`, so `IsDialogMessageW` cannot look up the default
/// button and falls to `IDOK` (`IDCANCEL` arrives only when the button itself has the focus). On
/// a read-only screen it is unfriendly for Enter to do nothing, so `on_command` also takes
/// [`id::ID_OK`] on the closing side.
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

// Layout (based on 96 DPI). The width matches `transfer_report_dialog` / `file_verify_dialog`
// — **do not solve it by widening** (#643 widened it to 880 and it ran off the screen on a real
// machine at 150%).
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 300;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
/// The button width. It **must be the same value as in
/// [`DialogHelper::calc_right_aligned_buttons`], which decides the position**, so it uses that
/// [`BUTTON_WIDTH`] as it is (`transfer_report_dialog`, which put its own value, had a button
/// sticking out by 3px on a real machine at 144 DPI).
///
/// [`BUTTON_WIDTH`]: crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// The initial widths of "Time / Kind / Message".
///
/// The time is a fixed-length `2026/08/30 09:05:07` and the kind is one word, so all the remainder
/// goes to the message — a toast body is a short text that wraps at 320px width and stays readable
/// (at most 8 lines), but it is still the longest thing among the columns. The total is a little
/// smaller than [`CONTENT_W`] to leave room for the vertical scroll bar.
const COL_WIDTHS: [i32; 3] = [150, 90, 490];

struct DialogState {
    rows: Vec<HistoryRow>,
    h_font: HFONT,
    dpi: u32,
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
        // No check boxes — there is no operation to start from here; it is a read-only list.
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
                    crate::fl!("notification-history-col-time"),
                    crate::fl!("notification-history-col-kind"),
                    crate::fl!("notification-history-col-message"),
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

        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 1, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(
                btn_xs[0],
                s(BUTTON_Y, dpi),
                s(BUTTON_W, dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_LISTVIEW, ID_SUMMARY, ID_BTN_CLOSE],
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
                for (col_index, text) in [&item.time, &item.kind, &item.message].iter().enumerate()
                {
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
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.fill_list(window);
        // Zero items cannot tell "nothing has been shown yet" from "broken and unable to show",
        // so a dedicated text is shown instead of the count.
        let summary = if self.rows.is_empty() {
            crate::fl!("notification-history-empty")
        } else {
            crate::fl!("notification-history-summary", count = self.rows.len())
        };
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
        // `Esc` is `IDCANCEL` and `Enter` is `IDOK` (see the doc of [`ID_BTN_CLOSE`]).
        // This is a read-only screen, so both just close it.
        if ctrl_id == ID_BTN_CLOSE || ctrl_id == id::ID_OK {
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// Builds the display rows from the history. The kind texts are resolved in the current locale
/// **on every call** (#1652).
///
/// It is separate from [`show`] so that **the borrow of the history is not carried into the modal
/// loop**. If `show` took `&NotificationHistory`, that borrow would stay alive inside
/// `run_modal_loop`, while an `AppMessage` arriving during the loop can rebuild `&mut WindowState`
/// from `GWLP_USERDATA` and run `ToastManager::show()` → `history.push()` (i.e. a `&` and a `&mut`
/// would stand on the same `VecDeque` at once). If the caller turns it into an owned value through
/// this function before opening the dialog, that overlap disappears structurally.
pub fn rows_for(history: &NotificationHistory) -> Vec<HistoryRow> {
    history_rows(
        history,
        &KindLabels {
            info: &crate::fl!("notification-kind-info"),
            success: &crate::fl!("notification-kind-success"),
            warning: &crate::fl!("notification-kind-warning"),
            error: &crate::fl!("notification-kind-error"),
        },
    )
}

/// Opens the notification history list (modal).
///
/// The rows are a snapshot taken when the dialog opens ([`rows_for`]) and do not grow when a new
/// toast appears during the modal — a list that moves by itself in front of you is harder to read.
/// The next time it is opened it shows the latest state.
pub fn show(parent: HWND, rows: Vec<HistoryRow>, h_font: HFONT) {
    // SAFETY: `parent` is a valid window. 0 means the query failed (fall to the default 96).
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState { rows, h_font, dpi }));
    let state_ptr = Rc::into_raw(state);

    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerNotificationHistoryDialog"),
        title: &crate::fl!("notification-history-title"),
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
            log::error!("Failed to create the notification history list: {e}");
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

    /// **The button does not stick out of the client area.**
    ///
    /// The position is decided by [`DialogHelper::calc_right_aligned_buttons`] and the drawn width
    /// by [`BUTTON_W`] — keeping the width in two places breaks silently the moment the values
    /// drift (`transfer_report_dialog` had put its own 110 and stuck out by 3px on a real machine
    /// at 144 DPI). The text is not cut off, so **a test that measures the length of the text does
    /// not catch it**.
    #[test]
    fn the_close_button_fits_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let width = s(BUTTON_W, dpi);
            let xs = DialogHelper::calc_right_aligned_buttons(client, 1, dpi);
            assert_eq!(xs.len(), 1);
            assert!(
                xs[0] >= 0,
                "{dpi} DPI: the button is outside the left edge of the client (x={})",
                xs[0]
            );
            assert!(
                xs[0] + width <= client,
                "{dpi} DPI: the button sticks out {} past the client right edge {client}",
                xs[0] + width - client
            );
        }
    }

    /// The total width of the columns does not exceed the width of the list. If it does, a
    /// horizontal scroll bar appears in the initial display and hides the right end of "Message",
    /// the column you most want to read.
    #[test]
    fn the_columns_fit_inside_the_list() {
        let total: i32 = COL_WIDTHS.iter().sum();
        assert!(
            total <= CONTENT_W,
            "the column total {total}px exceeds the list width {CONTENT_W}px"
        );
    }

    /// The vertically stacked elements do not overlap from the top down, and fit in the client
    /// area down to the button band.
    ///
    /// **Look at the scaled values for each DPI.** Comparing only the constants based on 96 makes
    /// the expression collapse by constant folding and measures nothing, while what matters on a
    /// real machine is the value after `scale_to_dpi`, which includes a truncation at every stage
    /// (the 3px overflow of `transfer_report_dialog` came from this rounding).
    #[test]
    fn the_rows_stack_downward_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            assert!(
                s(LIST_Y, dpi) + s(LIST_H, dpi) <= s(SUMMARY_Y, dpi),
                "{dpi} DPI: the list cuts into the summary row"
            );
            assert!(
                s(SUMMARY_Y, dpi) + s(ROW_H, dpi) <= s(BUTTON_AREA_TOP, dpi),
                "{dpi} DPI: the summary row cuts into the button band"
            );
            assert!(
                s(BUTTON_AREA_TOP, dpi) <= s(BUTTON_Y, dpi),
                "{dpi} DPI: the button is above the top edge of the band"
            );
            assert!(
                s(BUTTON_Y, dpi) + s(BUTTON_H, dpi) <= s(DIALOG_CLIENT_HEIGHT, dpi),
                "{dpi} DPI: the button sticks out past the client bottom edge"
            );
        }
    }
}
