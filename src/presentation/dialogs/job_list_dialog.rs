//! The Job List (#2019; menu bar "Tools > Job List" / command palette).
//!
//! The Exclusive lane runs all file operations serially (#445), so a wait queue always forms.
//! But a job waiting its turn was not shown in the progress dialog either, and was **not visible
//! anywhere in the UI**. This is the screen that shows the running and waiting jobs in submission
//! order as "Operation / Target / Submitted / Status" and lets you cancel the one job you select.
//! The pure functions of [`job_list`](crate::presentation::components::job_list) build the rows.
//!
//! The lower part has a section for **completed jobs** (#2020). The progress dialog closes on
//! completion and the registry removes the entry before the completion notification (#450), so
//! there was no way to look back at a partial error that appeared in the middle of a large
//! operation. The completed section shows "Operation / Target / Finished / Outcome", newest first,
//! and shows the error text and the items not transferred of the selected row in the read-only
//! EDIT below it (selectable and copyable). The material is `UIState::job_history`
//! ([`job_history`](crate::presentation::components::job_history)), which **`WindowState` owns,
//! not this window** — the history stays even if the window is closed and reopened.
//!
//! # It must be modeless
//!
//! **It must not go through [`DialogHelper::run_modal_loop`].** The list keeps reflecting the job
//! state the whole time it is open, i.e. it keeps processing `AppMessage`, which re-enters
//! `wnd_proc` inside a modal loop. This is exactly the family of "`&mut WindowState` across a
//! modal loop" that #1940 / #1942 / #1957 closed: the `&mut WindowState` handed by
//! `dispatch_commands!` is still alive while the re-entered `wnd_proc` builds another `&mut` from
//! `GWLP_USERDATA`. **Even if the rows are copied into owned values, the outer mutable reference
//! stays alive**, so a copy does not close it.
//!
//! The notification history (#1411) works as a modal because it only shows a snapshot taken when
//! it opened and needs no live update; it would not work if this took the same shape. What this
//! follows is the **progress dialog** (`WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER`, with
//! `is_modal()` false).
//!
//! # A single timer drives the updates
//!
//! The `Queued → Running` transition **happens on a worker thread and the UI is not notified of
//! it** (`set_status` in `JobManager::run_job`). Even if hooks were added to submission and
//! completion, only this transition could not be picked up and a timer is needed — so the drive is
//! not increased to two; it is only the timer of [`REFRESH_INTERVAL_MS`]. The `WM_TIMER` the
//! window receives is posted to the main window as [`AppMessage::RefreshJobList`], and the main
//! window side builds the rows from `JobManager` and `pending_op_labels` and pushes them in with
//! [`set_rows_for`] (the list does not peek into `WindowState` directly).
//!
//! # One list per main window, and this module owns them
//!
//! Each main window has its own `JobManager` and history, and **`JobId` is numbered from 1 in each
//! window**. A list therefore belongs to exactly one main window (its owner) for its whole life:
//! its rows come only from that window, and [Cancel Job] is posted only to that window. When the
//! list was one per process and kept the owner of whoever opened it first, `jobs` from a second
//! window showed that window's rows for one refresh only, and a Cancel Job pressed in that moment
//! named a `JobId` that the first window then canceled — an unrelated job of the same number
//! (#2938). Re-owning one shared list was not adopted: a `RefreshJobList` already posted to the
//! previous owner would still arrive and push that window's rows under the new owner.
//!
//! The open lists are owned solely by [`ACTIVE`] (owner → list), which a list registers in
//! `WM_CREATE` and removes in `WM_DESTROY`. It is not held in `WindowState` because **only the
//! window itself knows its lifetime** — if a copy were placed on the `WindowState` side, a
//! notification that tells it the window closed would be needed, and the moment that notification
//! was missed there would be a closed window that is treated as open.
//!
//! [`DialogHelper::run_modal_loop`]: crate::presentation::dialogs::dialog_helper::DialogHelper::run_modal_loop
//! [`AppMessage::RefreshJobList`]: crate::presentation::windows::main_window::app_message::AppMessage::RefreshJobList

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LIST_VIEW_ITEM_STATE_FLAGS,
    LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVITEMW,
    LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE, LVM_GETNEXTITEM, LVM_GETSELECTEDCOUNT,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMSTATE, LVM_SETITEMW, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT,
    LVS_SHOWSELALWAYS, LVS_SINGLESEL, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GA_ROOT, GetAncestor, GetDlgItem,
    IsDialogMessageW, IsWindow, KillTimer, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP, WM_NOTIFY, WM_TIMER, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::w;

use crate::application::job_manager::JobId;
use crate::presentation::components::job_list::JobListSnapshot;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

/// `SS_PATHELLIPSIS`. A STATIC style that elides the middle of a long text and keeps its end.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

/// `LVNI_SELECTED` (the specification "the next selected item" passed to `LVM_GETNEXTITEM`).
const LVNI_SELECTED: isize = 0x0002;

/// The interval at which the list is rebuilt (milliseconds).
///
/// The `Queued → Running` transition has no notification, so polling is the only way (the module
/// comment). When nothing has changed, [`DialogState::apply_rows`] does not touch the ListView at
/// all, so the load while nothing happens is only "build the rows and compare them for equality".
const REFRESH_INTERVAL_MS: u32 = 400;

/// The id of the refresh timer. It is in **the namespace of this window itself** and is a
/// different thing from the main window's [`timer`](crate::presentation::constants::timer) (the
/// target `HWND` differs).
const REFRESH_TIMER_ID: usize = 1;

/// A private message for pushing in the rows the main window rebuilt.
///
/// **It is sent only to this window (class `NextFilerJobListWindow`).** `WPARAM` is the main window
/// that built the rows, and a list takes only its own owner's rows. `LPARAM` is the raw pointer
/// of `Box::into_raw(Box<JobListSnapshot>)`, and the receiving side reclaims ownership exactly once
/// (the same carrying convention as `WM_APP_DISPATCH`). The main window's `WM_APP_DISPATCH` is
/// `WM_APP + 0`, but it reaches only the main window, so the values do not get mixed up even
/// though they are close.
const WM_JOB_LIST_SET_ROWS: u32 = WM_APP + 1;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_BTN_CANCEL_JOB: i32 = 102;
/// The heading of the completed section (with the count).
const ID_COMPLETED_HEADER: i32 = 103;
/// The list of completed jobs (#2020).
const ID_COMPLETED_LIST: i32 = 104;
/// The detail of the selected completed job (the error text and the items not transferred). A
/// read-only multi-line EDIT.
const ID_DETAIL: i32 = 105;
/// The Close button. `IsDialogMessageW` delivers `Esc` as `IDCANCEL`, so it is received under this
/// id (the same handling as `notification_history_dialog`).
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

// Layout (based on 96 DPI). The width matches `notification_history_dialog` /
// `transfer_report_dialog` — **do not solve it by widening** (#643 widened it to 880 and it ran
// off the screen on a real machine at 150%).
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
/// The height of the list of running and waiting jobs. It is shrunk from 300 by the amount the
/// completed section (#2020) was added below — dozens of unfinished jobs are never lined up at the
/// same time, and stretching it vertically so that it runs off a 150% screen is the worse problem
/// (the vertical version of what #643 hit horizontally).
const LIST_H: i32 = 200;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
/// The completed section. Stacked in the order heading → list → detail.
const COMPLETED_HEADER_Y: i32 = SUMMARY_Y + ROW_H + 12;
const COMPLETED_LIST_Y: i32 = COMPLETED_HEADER_Y + ROW_H + 4;
const COMPLETED_LIST_H: i32 = 180;
const DETAIL_Y: i32 = COMPLETED_LIST_Y + COMPLETED_LIST_H + 6;
/// The detail is 4 lines tall. The error text is 1–2 lines, and the list of items not transferred
/// is read by scrolling vertically.
const DETAIL_H: i32 = 72;
const BUTTON_AREA_TOP: i32 = DETAIL_Y + DETAIL_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
/// The widths of [Cancel job] and [Close] (96 DPI). The caption of en needs 146 (#2988); pinned by
/// `job_list_text_fits_every_catalog`. The positions come from
/// [`DialogHelper::right_aligned_button_xs`] with these same widths.
const BUTTON_WIDTHS: [i32; 2] = [150, 96];
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// The initial widths of "Operation / Target / Submitted / Status".
///
/// The submission time is a fixed-length `HH:MM:SS`, the status is one word and the operation is a
/// short word too, so all the remainder goes to the target — "report.txt and 3 more → D:\backup"
/// is the longest. The total is smaller than [`CONTENT_W`] to leave room for the vertical scroll
/// bar.
const COL_WIDTHS: [i32; 4] = [130, 380, 90, 100];

/// The initial widths of the completed list "Operation / Target / Finished / Outcome". The
/// finish time includes the date (`YYYY/MM/DD HH:MM:SS`), so it gets more room than the submission
/// time and the target is narrowed by that much (at 140 the seconds were cut off with `...` on a
/// real machine at 144 DPI. The in-app verification of 2026-09-12).
const COMPLETED_COL_WIDTHS: [i32; 4] = [130, 310, 160, 100];

/// Where the font is handed out, and where controls are re-placed when the DPI changes. They
/// **must be the same set**, so it is held in one constant (if only one side were extended, that
/// part alone would be left behind at the old DPI).
const ALL_CONTROL_IDS: [i32; 7] = [
    ID_LISTVIEW,
    ID_SUMMARY,
    ID_COMPLETED_HEADER,
    ID_COMPLETED_LIST,
    ID_DETAIL,
    ID_BTN_CANCEL_JOB,
    ID_BTN_CLOSE,
];

/// Computes where each control goes, in pixels at that DPI.
///
/// **Both at creation and on a DPI change, the values are taken from here.** If the coordinates
/// were written in two places, the positions would disagree only across DPIs — which appears only
/// for a window moved to a monitor of another DPI while open (this list is modeless, so it is left
/// open), so it is hard to notice even by eye.
fn control_layout(dpi: u32) -> [(i32, i32, i32, i32, i32); ALL_CONTROL_IDS.len()] {
    let btn_xs =
        DialogHelper::right_aligned_button_xs(s(DIALOG_CLIENT_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
    [
        (
            ID_LISTVIEW,
            s(MARGIN_H, dpi),
            s(LIST_Y, dpi),
            s(CONTENT_W, dpi),
            s(LIST_H, dpi),
        ),
        (
            ID_SUMMARY,
            s(MARGIN_H, dpi),
            s(SUMMARY_Y, dpi),
            s(CONTENT_W, dpi),
            s(ROW_H, dpi),
        ),
        (
            ID_COMPLETED_HEADER,
            s(MARGIN_H, dpi),
            s(COMPLETED_HEADER_Y, dpi),
            s(CONTENT_W, dpi),
            s(ROW_H, dpi),
        ),
        (
            ID_COMPLETED_LIST,
            s(MARGIN_H, dpi),
            s(COMPLETED_LIST_Y, dpi),
            s(CONTENT_W, dpi),
            s(COMPLETED_LIST_H, dpi),
        ),
        (
            ID_DETAIL,
            s(MARGIN_H, dpi),
            s(DETAIL_Y, dpi),
            s(CONTENT_W, dpi),
            s(DETAIL_H, dpi),
        ),
        (
            ID_BTN_CANCEL_JOB,
            btn_xs[0],
            s(BUTTON_Y, dpi),
            s(BUTTON_WIDTHS[0], dpi),
            s(BUTTON_H, dpi),
        ),
        (
            ID_BTN_CLOSE,
            btn_xs[1],
            s(BUTTON_Y, dpi),
            s(BUTTON_WIDTHS[1], dpi),
            s(BUTTON_H, dpi),
        ),
    ]
}

/// The open lists, as pairs of (owner main window, list window) in raw handle values.
///
/// At most one list per owner. Kept free of Win32 calls so the pairing can be tested.
#[derive(Default)]
struct OpenLists {
    entries: Vec<(isize, isize)>,
}

impl OpenLists {
    /// Registers `list` as the list of `owner`, replacing a stale entry of the same owner.
    fn insert(&mut self, owner: isize, list: isize) {
        self.entries.retain(|&(o, _)| o != owner);
        self.entries.push((owner, list));
    }

    fn remove_list(&mut self, list: isize) {
        self.entries.retain(|&(_, l)| l != list);
    }

    /// The list of `owner`. **Never the list of another window** — that is what keeps the rows and
    /// the cancel of one window away from the other (#2938).
    fn find(&self, owner: isize) -> Option<isize> {
        self.entries
            .iter()
            .find(|&&(o, _)| o == owner)
            .map(|&(_, l)| l)
    }

    fn contains(&self, list: isize) -> bool {
        self.entries.iter().any(|&(_, l)| l == list)
    }
}

thread_local! {
    /// The open Job Lists, one per main window at most.
    ///
    /// For the UI thread only. Each list registers itself in `WM_CREATE` and removes itself in
    /// `WM_DESTROY` — **only the window itself knows its lifetime**, so the owner is this one
    /// place.
    static ACTIVE: RefCell<OpenLists> = RefCell::new(OpenLists::default());
}

/// The `HWND` of the Job List that `owner` (a main window) opened, if it is open.
pub fn active_for(owner: HWND) -> Option<HWND> {
    let raw = ACTIVE.with(|a| a.borrow().find(owner.0 as isize))?;
    let hwnd = HWND(raw as *mut _);
    // SAFETY: `hwnd` is a window this module created. If it was destroyed it was removed in
    // `WM_DESTROY`, but this is also checked with the OS to be safe.
    if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        Some(hwnd)
    } else {
        None
    }
}

/// Whether a list may take the rows that `sender` built. Only its own owner's rows are taken —
/// the `JobId`s of another window would be canceled in the owner by [Cancel Job] (#2938).
///
/// **Defense in depth; no current route reaches the refusal.** [`set_rows_for`] finds the list by
/// the same `owner` it sends, so the comparison is always true today. What actually keeps the rows
/// apart is that every caller names its own window (pinned by
/// `every_route_names_its_own_window`); this check makes a future route that bypasses the lookup
/// drop the rows instead of showing another window's `JobId`s.
fn accepts_rows_from(owner: HWND, sender: HWND) -> bool {
    owner == sender
}

/// Pre-processing for the message loop (called from `MainWindow::run`).
///
/// **A modeless window cannot receive the dialog key handling by itself.** The `Tab` cycle and
/// the `Esc` cancel are behavior that `IsDialogMessageW` produces, and the main window's loop does
/// not call it (this is why neither `Tab` nor `Esc` works in the progress dialog). Here only the
/// messages addressed to the list are let through.
///
/// The point is to **limit the target to this window and its children**; without that,
/// `IsDialogMessageW` would eat even the key input of the main window and the file list view for
/// as long as the list is open. If the return value is true, the caller skips `TranslateMessage` /
/// `DispatchMessageW`.
pub fn pretranslate(message: &MSG) -> bool {
    if message.hwnd.is_invalid() {
        return false;
    }
    // A list is a top-level popup, so the root of the list and of its children is the list itself.
    // SAFETY: `message.hwnd` is the destination of a retrieved message (it was checked not null).
    let root = unsafe { GetAncestor(message.hwnd, GA_ROOT) };
    if !ACTIVE.with(|a| a.borrow().contains(root.0 as isize)) {
        return false;
    }
    // SAFETY: `root` is a registered window of our own (a destroyed one is removed in
    // `WM_DESTROY`).
    unsafe { IsDialogMessageW(root, message) }.as_bool()
}

/// Pushes the rows that `owner` (a main window) rebuilt into **that window's** list. Does nothing
/// if it is not open.
///
/// There is no way to name the list directly: the rows of one window can reach only the list that
/// window owns (#2938).
///
/// If the content is the same as last time, the receiving side does not touch the ListView at all,
/// so the caller does not have to think about differences.
pub fn set_rows_for(owner: HWND, rows: JobListSnapshot) {
    let Some(window) = active_for(owner) else {
        return;
    };
    let boxed = Box::into_raw(Box::new(rows));
    // SAFETY: `window` is a window of our own. The receiving side reclaims the ownership of
    // `boxed`. `WPARAM` carries the window that built the rows, which the receiving side checks
    // against its owner.
    let consumed = unsafe {
        SendMessageW(
            window,
            WM_JOB_LIST_SET_ROWS,
            Some(WPARAM(owner.0 as usize)),
            Some(LPARAM(boxed as isize)),
        )
    }
    .0 != 0;
    if !consumed {
        // It did not reach the receiving side (the window is gone, or the state is borrowed). It
        // would leak unless dropped here.
        // SAFETY: Returns a pointer that nobody reclaimed, exactly once.
        unsafe {
            drop(Box::from_raw(boxed));
        }
    }
}

struct DialogState {
    /// The rows currently lined up in the two ListViews. **The selection is restored by this
    /// `id`** (not by the row number).
    rows: JobListSnapshot,
    /// The text currently shown in the detail EDIT. Setting the same string with `WM_SETTEXT` again
    /// would discard the range the user had selected in the EDIT every time (`WM_NOTIFY` arrives
    /// for more than selection changes), so it is written only when it has changed.
    shown_detail: String,
    /// Where to post `AppMessage` (the main window). Fixed for the life of the list: the rows come
    /// only from this window, so the `JobId` that Cancel Job posts is always one of its jobs.
    owner: HWND,
    h_font: HFONT,
    /// The font that is recreated when the DPI changes. At creation the caller's UI font
    /// ([`h_font`]) is used, and it is swapped for one of our own at the point where the DPI first
    /// changes (the same shape as the progress dialog).
    ///
    /// [`h_font`]: Self::h_font
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        let layout = control_layout(dpi);
        // SAFETY: Initializes the common controls. Repeated calls are harmless.
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        // The list of running and waiting jobs.
        Self::create_list_view(
            window,
            dpi,
            layout[0],
            &[
                crate::fl!("job-list-col-operation"),
                crate::fl!("job-list-col-target"),
                crate::fl!("job-list-col-submitted"),
                crate::fl!("job-list-col-status"),
            ],
            &COL_WIDTHS,
        )?;

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect_raw(layout[1].1, layout[1].2, layout[1].3, layout[1].4)
            .id(ID_SUMMARY)
            .build()?;

        // The completed section (#2020): heading → list → detail.
        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect_raw(layout[2].1, layout[2].2, layout[2].3, layout[2].4)
            .id(ID_COMPLETED_HEADER)
            .build()?;
        Self::create_list_view(
            window,
            dpi,
            layout[3],
            &[
                crate::fl!("job-list-col-operation"),
                crate::fl!("job-list-col-target"),
                crate::fl!("job-list-col-finished"),
                crate::fl!("job-list-col-outcome"),
            ],
            &COMPLETED_COL_WIDTHS,
        )?;
        // The detail is a **read-only EDIT**. With a STATIC the error text could not be selected
        // and copied, and it could not scroll even when dozens of items were not transferred.
        // `ES_WANTRETURN` is not set (there is no reason to eat Enter in a field you cannot write
        // to; it should flow to the default button).
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
            )
            .rect_raw(layout[4].1, layout[4].2, layout[4].3, layout[4].4)
            .id(ID_DETAIL)
            .build()?;

        // Right-aligned, in the order "Cancel Job" and "Close". The default button is placed on the
        // closing side — so that `Enter` does not fall to the side that stops a job by mistake.
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("job-list-cancel-selected"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(layout[5].1, layout[5].2, layout[5].3, layout[5].4)
            .id(ID_BTN_CANCEL_JOB)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            // The second one in the same band. The group is continued so that the arrow keys move
            // to the neighboring button (#1697).
            .group_member(GroupMember::Button)
            .rect_raw(layout[6].1, layout[6].2, layout[6].3, layout[6].4)
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, self.h_font);
        Ok(())
    }

    /// Creates one 4-column report-style ListView. So that the two lists (running and waiting /
    /// completed) match in column count and look, the way of creating them is placed in this one
    /// place.
    ///
    /// Single selection (`LVS_SINGLESEL`). What is canceled is exactly one job, and if several
    /// could be selected, "which one will be canceled" would not be known until you press. The
    /// same goes for the completed side, since only one row shows its detail.
    fn create_list_view(
        window: HWND,
        dpi: u32,
        (ctrl_id, x, y, w, h): (i32, i32, i32, i32, i32),
        columns: &[String; 4],
        widths: &[i32; 4],
    ) -> anyhow::Result<()> {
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
            .rect_raw(x, y, w, h)
            .id(ctrl_id)
            .build()?;
        // SAFETY: Sends the initialization message to the ListView just created.
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ctrl_id) {
                SendMessageW(
                    lv,
                    LVM_SETEXTENDEDLISTVIEWSTYLE,
                    Some(WPARAM(0)),
                    Some(LPARAM(
                        (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize,
                    )),
                );
                for (index, text) in columns.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH,
                        cx: s(widths[index], dpi),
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
        Ok(())
    }

    /// The number of the row currently selected in the ListView `list_id`. `None` if nothing is
    /// selected.
    fn selected_row(window: HWND, list_id: i32) -> Option<usize> {
        // SAFETY: Queries the ListView created as a child of `window`.
        unsafe {
            let lv = GetDlgItem(Some(window), list_id).ok()?;
            if SendMessageW(lv, LVM_GETSELECTEDCOUNT, None, None).0 == 0 {
                return None;
            }
            let index = SendMessageW(
                lv,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED)),
            )
            .0;
            if index < 0 {
                None
            } else {
                Some(index as usize)
            }
        }
    }

    /// The running or waiting job currently selected.
    ///
    /// **Carry the `JobId` around, not the row number** (the lesson of #1593). The order changes on
    /// every update, so pressing with the number as it was could stop a different job.
    fn selected_job(&self, window: HWND) -> Option<JobId> {
        self.rows
            .active
            .get(Self::selected_row(window, ID_LISTVIEW)?)
            .map(|row| row.id)
    }

    /// The completed job currently selected. Both restoring and showing the detail look it up by
    /// this `JobId`.
    fn selected_completed(&self, window: HWND) -> Option<JobId> {
        self.rows
            .completed
            .get(Self::selected_row(window, ID_COMPLETED_LIST)?)
            .map(|row| row.id)
    }

    fn select_row(window: HWND, list_id: i32, row: usize) {
        // SAFETY: Writes the selection state into the ListView created as a child of `window`.
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), list_id) else {
                return;
            };
            let flags = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);
            let mut item = LVITEMW {
                stateMask: flags,
                state: flags,
                ..Default::default()
            };
            SendMessageW(
                lv,
                LVM_SETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
            SendMessageW(lv, LVM_ENSUREVISIBLE, Some(WPARAM(row)), Some(LPARAM(0)));
        }
    }

    /// The [Cancel Job] button can be pressed only when something is selected.
    ///
    /// If it were always enabled, there would be a "button that does nothing when pressed" (the
    /// same way of breaking as #1183).
    fn update_button_states(window: HWND) {
        let enabled = Self::selected_row(window, ID_LISTVIEW).is_some();
        // SAFETY: A button created as a child of `window`.
        unsafe {
            if let Ok(btn) = GetDlgItem(Some(window), ID_BTN_CANCEL_JOB) {
                let _ = EnableWindow(btn, enabled);
            }
        }
    }

    /// Replaces the ListView `list_id` with `rows` (4 columns per row).
    fn fill_list<'a>(window: HWND, list_id: i32, rows: impl Iterator<Item = [&'a str; 4]>) {
        // SAFETY: Inserts rows into the ListView created as a child of `window`.
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), list_id) else {
                return;
            };
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
            for (row, cells) in rows.enumerate() {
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

    fn fill_active_list(&self, window: HWND) {
        Self::fill_list(
            window,
            ID_LISTVIEW,
            self.rows
                .active
                .iter()
                .map(|r| [&*r.operation, &*r.target, &*r.submitted, &*r.status]),
        );
    }

    fn fill_completed_list(&self, window: HWND) {
        Self::fill_list(
            window,
            ID_COMPLETED_LIST,
            self.rows
                .completed
                .iter()
                .map(|r| [&*r.operation, &*r.target, &*r.finished, &*r.outcome]),
        );
    }

    fn set_text(window: HWND, ctrl_id: i32, text: &str) {
        let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is null-terminated. It is passed only for the duration of the call.
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_mut_ptr()));
            }
        }
    }

    fn update_summary(&self, window: HWND) {
        // Zero items cannot tell "nothing yet" from "broken and unable to show", so a dedicated
        // text is shown instead of the count (the same decision as `notification_history_dialog`).
        let summary = if self.rows.active.is_empty() {
            crate::fl!("job-list-empty")
        } else {
            crate::fl!("job-list-summary", count = self.rows.active.len())
        };
        Self::set_text(window, ID_SUMMARY, &summary);
    }

    fn update_completed_header(&self, window: HWND) {
        let header = if self.rows.completed.is_empty() {
            crate::fl!("job-list-completed-empty")
        } else {
            crate::fl!(
                "job-list-completed-header",
                count = self.rows.completed.len()
            )
        };
        Self::set_text(window, ID_COMPLETED_HEADER, &header);
    }

    /// Shows the detail of the selected completed job in the EDIT. Empties it when nothing is
    /// selected.
    ///
    /// It is not written if it is the same as last time — `WM_NOTIFY` arrives for more than
    /// selection changes (focus, painting), and doing `WM_SETTEXT` each time would discard the
    /// range that was selected in the EDIT.
    fn update_detail(&mut self, window: HWND) {
        let detail = self
            .selected_completed(window)
            .and_then(|id| self.rows.completed.iter().find(|row| row.id == id))
            .map(|row| row.detail.clone())
            .unwrap_or_default();
        if detail == self.shown_detail {
            return;
        }
        Self::set_text(window, ID_DETAIL, &detail);
        self.shown_detail = detail;
    }

    /// Reflects the new rows.
    ///
    /// **If the content is the same, the ListView is never touched.** If it were refilled every
    /// [`REFRESH_INTERVAL_MS`], the selection would jump, flicker, and the [Cancel Job] button
    /// could not be pressed the whole time nothing is happening.
    ///
    /// When something has changed, the selection is remembered by `JobId`, the list is refilled,
    /// and **if the same job is still there** it is selected again. If not, the selection goes back
    /// to empty — what disappeared is a job that finished or stopped, so silently selecting a
    /// different job at that position is the more dangerous option.
    ///
    /// **The two sections are compared separately.** One more completed job appears at the same
    /// time as one running job disappears, so both often change, but there are also updates of
    /// only submission or only completion. Comparing them together would make the selection of one
    /// side jump even though only the other side changed.
    fn apply_rows(&mut self, window: HWND, rows: JobListSnapshot) {
        if self.rows.active != rows.active {
            let keep = self.selected_job(window);
            self.rows.active = rows.active;
            self.fill_active_list(window);
            if let Some(id) = keep
                && let Some(index) = self.rows.active.iter().position(|row| row.id == id)
            {
                Self::select_row(window, ID_LISTVIEW, index);
            }
            self.update_summary(window);
            Self::update_button_states(window);
        }
        if self.rows.completed != rows.completed {
            let keep = self.selected_completed(window);
            self.rows.completed = rows.completed;
            self.fill_completed_list(window);
            if let Some(id) = keep
                && let Some(index) = self.rows.completed.iter().position(|row| row.id == id)
            {
                Self::select_row(window, ID_COMPLETED_LIST, index);
            }
            self.update_completed_header(window);
            self.update_detail(window);
        }
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        self.fill_active_list(window);
        self.fill_completed_list(window);
        self.update_summary(window);
        self.update_completed_header(window);
        Self::update_button_states(window);
        ACTIVE.with(|a| {
            a.borrow_mut()
                .insert(self.owner.0 as isize, window.0 as isize)
        });
        // SAFETY: Sets a timer on itself. It is always killed in `WM_DESTROY`.
        unsafe {
            let _ = SetTimer(Some(window), REFRESH_TIMER_ID, REFRESH_INTERVAL_MS, None);
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            ID_BTN_CANCEL_JOB => {
                // The cancel mechanism already exists (`submit()` registers the token at submission
                // and `run_job` looks at it before `execute()`). This **only names the `JobId`**,
                // and drops into exactly the same merge point (`handle_file_op_cancel`) as the
                // cancel button of the progress dialog.
                if let Some(job_id) = self.selected_job(window) {
                    post_app_message(self.owner, AppMessage::FileOpCancel { job_id });
                }
            }
            // `Esc` can arrive as `IDCANCEL` and `Enter` as `IDOK` (see the doc of [`ID_BTN_CLOSE`]
            // in `notification_history_dialog`). Both close.
            ID_BTN_CLOSE | id::ID_OK => DialogHelper::restore_parent_and_close(window),
            _ => {}
        }
        LRESULT(0)
    }

    /// When the DPI changes, re-places the font, the window and the child controls at the new
    /// scale.
    ///
    /// **Required for a modeless window** — it can be moved to a monitor of another DPI while open
    /// (this application's manifest is `PerMonitorV2`, so `WM_DPICHANGED` really does arrive).
    /// Without re-placing, the physical size of the window, the size of the text, the column widths
    /// and the button positions stay fixed at the DPI at which it was opened. The same shape as the
    /// progress dialog it follows.
    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
            self.h_font = new_font;
            if let Some(old) = self.owned_font.replace(new_font) {
                // SAFETY: A font we created and only we held. It has been swapped out, so delete
                // it.
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // SAFETY: Moves the window to the rectangle the OS suggests and re-places the children at
        // the new scale.
        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            for (ctrl_id, x, y, w, h) in control_layout(new_dpi) {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(ctrl, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            // Column widths do not follow the re-placement of the children, so they are set
            // separately (for both lists).
            for (list_id, widths) in [
                (ID_LISTVIEW, &COL_WIDTHS),
                (ID_COMPLETED_LIST, &COMPLETED_COL_WIDTHS),
            ] {
                if let Ok(lv) = GetDlgItem(Some(window), list_id) {
                    for (index, width) in widths.iter().enumerate() {
                        SendMessageW(
                            lv,
                            LVM_SETCOLUMNWIDTH,
                            Some(WPARAM(index)),
                            Some(LPARAM(s(*width, new_dpi) as isize)),
                        );
                    }
                }
            }
            // **Invalidate the whole window.** The button band (the background and the separator
            // line that [`DialogHandler::button_area_top`] paints) is drawn by ourselves and is not
            // repainted by `SetWindowPos`. Moreover, the class of
            // `DialogHelper::register_and_create_window` is registered with the default `style`
            // (0) and **has neither `CS_HREDRAW` nor `CS_VREDRAW`**, so the area already drawn is
            // not invalidated even when the size changes — only the newly exposed part is painted,
            // and the band **remains cut off midway** (in the visual check of 2026-09-10, the band
            // of the list moved to 96 DPI did not reach the left edge). The same reason the
            // progress dialog does this at the end of its re-placement.
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        // SAFETY: Kills the timer set in `on_create`.
        unsafe {
            let _ = KillTimer(Some(window), REFRESH_TIMER_ID);
        }
        if let Some(font) = self.owned_font.take() {
            // SAFETY: A font of our own that `on_dpi_changed` created. Cleaned up together with
            // the window.
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        ACTIVE.with(|a| a.borrow_mut().remove_list(window.0 as isize));
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<LRESULT> {
        match message {
            WM_JOB_LIST_SET_ROWS => {
                // Rows built by another window are refused; returning 0 leaves the ownership of
                // the pointer with the sender, which drops it.
                if !accepts_rows_from(self.owner, HWND(wparam.0 as *mut _)) {
                    return Some(LRESULT(0));
                }
                // SAFETY: By the carrying convention, `LPARAM` is
                // `Box::into_raw(Box<JobListSnapshot>)`. Ownership is reclaimed here exactly once,
                // and that it was consumed is returned as non-zero.
                let rows = unsafe { *Box::from_raw(lparam.0 as *mut JobListSnapshot) };
                self.apply_rows(window, rows);
                Some(LRESULT(1))
            }
            WM_TIMER => {
                // Asks the main window to "rebuild and push it in". `WindowState` is not peeked
                // into from here — if it could be, this window would step outside the main window's
                // borrowing convention.
                post_app_message(self.owner, AppMessage::RefreshJobList);
                Some(LRESULT(0))
            }
            WM_NOTIFY => {
                // When the selection changes, whether [Cancel Job] is enabled changes, and on the
                // completed side the content of the detail changes too. It does not tell which
                // list it came from and updates both — both "do not touch if unchanged", so an
                // extra call does not move anything visible. It returns `None` so that the default
                // processing also goes through.
                Self::update_button_states(window);
                self.update_detail(window);
                None
            }
            _ => None,
        }
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// Opens the Job List (**modeless**).
///
/// Each main window gets its own list (the module comment). If `owner`'s list is already open, no
/// new one is created; it is brought to the front and only the rows are updated. The list of
/// another window is never reused — its rows and its Cancel Job belong to that window (#2938).
pub fn open(owner: HWND, rows: JobListSnapshot, h_font: HFONT) {
    if let Some(existing) = active_for(owner) {
        set_rows_for(owner, rows);
        // SAFETY: A window of our own whose liveness was checked.
        unsafe {
            let _ = SetForegroundWindow(existing);
        }
        return;
    }

    // SAFETY: `owner` is a valid window. 0 means the query failed (fall to the default 96).
    let dpi = unsafe { GetDpiForWindow(owner) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState {
        rows,
        shown_detail: String::new(),
        owner,
        h_font,
        owned_font: None,
        dpi,
    }));
    // A watcher for safely finding out, after the raw pointer is let go, **who reclaimed it**. Even
    // with zero strong references a `Weak` keeps the allocation alive, so the count can be read
    // even after it is freed.
    let ownership = Rc::downgrade(&state);
    let state_ptr = Rc::into_raw(state);

    // It is non-modal, so the `Rc` is released by `WM_DESTROY` inside `dialog_wnd_proc` (the doc
    // of `DialogHandler::is_modal`). It must not be held on to here.
    if let Err(e) = DialogHelper::register_and_create_window(WindowCreateParams {
        parent: owner,
        class_name: w!("NextFilerJobListWindow"),
        title: &crate::fl!("job-list-title"),
        width: s(DIALOG_CLIENT_WIDTH, dpi),
        height: s(DIALOG_CLIENT_HEIGHT, dpi),
        style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
        ex_style: WINDOW_EX_STYLE::default(),
        wnd_proc: dialog_wnd_proc::<DialogState>,
        state_ptr: state_ptr as *mut _,
        dpi,
    }) {
        log::error!("Failed to create the Job List: {e}");
        // **It must not be reclaimed unconditionally.** There are two kinds of creation failure,
        // and where the ownership went is opposite:
        //
        // - **A failure before reaching `WM_CREATE`** (a failure of the class registration or of
        //   `CreateWindowExW` itself) — `dialog_wnd_proc` has never run, so unless it is returned
        //   the `RefCell` leaks.
        // - **A failure where `on_create` returned `-1`** — Win32 then destroys the window and
        //   returns `CreateWindowExW` as failed. That destruction runs `WM_DESTROY`, and the
        //   non-modal route **has already done `Rc::from_raw`** (the doc of
        //   `DialogHandler::is_modal`). Returning it once more here would be a double free. This
        //   window really does return `-1` on a failure of `create_controls`, so this is not a
        //   paper route (a review finding of PR#2035).
        //
        // The two are told apart by **whether a strong reference remains**. A `Weak` can be read
        // safely even after the release.
        if ownership.strong_count() > 0 {
            // SAFETY: A strong reference remains, i.e. this raw pointer's share has not been
            // reclaimed by anyone yet. Returns it only once here.
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::components::job_list::JobRow;

    fn row(raw_id: u64, status: &str) -> JobRow {
        JobRow {
            id: JobId::from_raw(raw_id),
            operation: "コピー".to_string(),
            target: "a.txt".to_string(),
            submitted: "12:34:56".to_string(),
            status: status.to_string(),
        }
    }

    /// **The set where the font is handed out and the set re-placed on a DPI change are the same.**
    ///
    /// If only one side were extended, that part alone would be left behind at the DPI at which it
    /// was opened. The symptom appears **only when moving to a monitor of another DPI** — it does
    /// happen in practice because the list is modeless and left open, but it never shows while you
    /// look at the same screen, so it cannot be noticed by eye.
    #[test]
    fn every_control_is_both_fonted_and_relaid_out() {
        for dpi in [96u32, 144] {
            let laid: Vec<i32> = control_layout(dpi).iter().map(|e| e.0).collect();
            let mut unique = laid.clone();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(
                unique.len(),
                laid.len(),
                "{dpi} DPI: the same id appears twice in control_layout: {laid:?}"
            );
            for ctrl_id in ALL_CONTROL_IDS {
                assert!(
                    laid.contains(&ctrl_id),
                    "{dpi} DPI: id={ctrl_id} is not in control_layout \
                     (the font is handed out but it is not re-placed on a DPI change)"
                );
            }
            assert_eq!(
                laid.len(),
                ALL_CONTROL_IDS.len(),
                "{dpi} DPI: control_layout has an id that is not in ALL_CONTROL_IDS: {laid:?}"
            );
        }
    }

    /// **The whole window is invalidated after a DPI change.**
    ///
    /// The button band (the background and the separator line) is drawn by ourselves via
    /// `DialogHandler::button_area_top` and is not repainted by `SetWindowPos`. Moreover, the class
    /// of `register_and_create_window` is registered with the default `style` (0) and **has
    /// neither `CS_HREDRAW` nor `CS_VREDRAW`**, so the area already drawn is not invalidated even
    /// when the size changes — only the newly exposed part is painted, and **the band remains cut
    /// off midway** (that is what it actually looked like in the visual check of 2026-09-10).
    ///
    /// The symptom appears **only when moved to a monitor of another DPI**, and a test that
    /// measures the layout numbers catches none of it. So the way it is written is what is bound.
    #[test]
    fn the_dpi_change_invalidates_the_whole_window() {
        // `source_of!` normalizes line endings to LF (#2039).
        let source = crate::source_of!("job_list_dialog.rs");
        let source: &str = &source;
        const HEAD: &str =
            "fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT)";

        let start = source
            .find(HEAD)
            .expect("the definition of on_dpi_changed was not found (fix here too if the signature changes)");
        let body = &source[start + HEAD.len()..];
        let end = body
            .find("\n    }\n")
            .expect("the end of the body of on_dpi_changed was not found");
        let body = &body[..end];

        assert!(
            body.contains("InvalidateRect"),
            "on_dpi_changed does not invalidate the window. The self-drawn button band stays stale, \
             and only when moved to a monitor of another DPI does the band look cut off midway: \
             {body:?}"
        );
    }

    /// The placements fit inside the client area at every DPI.
    ///
    /// [`control_layout`] is the only table that **both** creation and a DPI change draw from, so
    /// if this breaks, it is broken from the initial display. Look at the scaled values, which
    /// include the truncation at every stage.
    #[test]
    fn every_control_stays_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client_w = s(DIALOG_CLIENT_WIDTH, dpi);
            let client_h = s(DIALOG_CLIENT_HEIGHT, dpi);
            for (ctrl_id, x, y, w, h) in control_layout(dpi) {
                assert!(
                    x >= 0 && y >= 0,
                    "{dpi} DPI: id={ctrl_id} is outside the top left ({x}, {y})"
                );
                assert!(
                    x + w <= client_w,
                    "{dpi} DPI: id={ctrl_id} sticks out {} past the right edge {client_w}",
                    x + w - client_w
                );
                assert!(
                    y + h <= client_h,
                    "{dpi} DPI: id={ctrl_id} sticks out {} past the bottom edge {client_h}",
                    y + h - client_h
                );
            }
        }
    }

    /// **The buttons do not stick out of the client area.**
    ///
    /// The position and the drawn width both come from [`BUTTON_WIDTHS`]. The text is not cut off
    /// by the client edge, so **a test that measures the length of the text does not catch it**.
    #[test]
    fn the_buttons_fit_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let xs = DialogHelper::right_aligned_button_xs(client, &BUTTON_WIDTHS, dpi);
            assert_eq!(xs.len(), 2);
            assert!(
                xs[0] >= 0,
                "{dpi} DPI: the button is outside the client left edge (x={})",
                xs[0]
            );
            assert!(
                xs[0] + s(BUTTON_WIDTHS[0], dpi) <= xs[1],
                "{dpi} DPI: the two buttons overlap ({} and {})",
                xs[0],
                xs[1]
            );
            assert!(
                xs[1] + s(BUTTON_WIDTHS[1], dpi) <= client,
                "{dpi} DPI: the button sticks out past the client right edge {client}"
            );
        }
    }

    /// The captions of the buttons fit their width in every catalog (#2988). [Cancel job] was cut
    /// off in en.
    #[test]
    fn job_list_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::assert_button_fits_in_every_catalog;

        assert_button_fits_in_every_catalog("job-list-cancel-selected", BUTTON_WIDTHS[0]);
        assert_button_fits_in_every_catalog("common-close", BUTTON_WIDTHS[1]);
    }

    /// The total width of the columns does not exceed the width of the list. If it does, a
    /// horizontal scroll bar appears in the initial display and hides the right end of "Target",
    /// the column you most want to read. For both lists.
    #[test]
    fn the_columns_fit_inside_the_list() {
        for (name, widths) in [
            ("running and waiting", &COL_WIDTHS),
            ("completed", &COMPLETED_COL_WIDTHS),
        ] {
            let total: i32 = widths.iter().sum();
            assert!(
                total <= CONTENT_W,
                "{name}: the column total {total}px exceeds the list width {CONTENT_W}px"
            );
        }
    }

    /// The vertically stacked elements do not overlap from the top down, and fit in the client
    /// area down to the button band.
    ///
    /// **Look at the scaled values for each DPI.** Comparing only the constants based on 96 makes
    /// the expression collapse by constant folding and measures nothing, while what matters on a
    /// real machine is the value after `scale_to_dpi`, which includes a truncation at every stage.
    #[test]
    fn the_rows_stack_downward_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            assert!(
                s(LIST_Y, dpi) + s(LIST_H, dpi) <= s(SUMMARY_Y, dpi),
                "{dpi} DPI: the list cuts into the summary row"
            );
            assert!(
                s(SUMMARY_Y, dpi) + s(ROW_H, dpi) <= s(COMPLETED_HEADER_Y, dpi),
                "{dpi} DPI: the summary row cuts into the completed heading"
            );
            assert!(
                s(COMPLETED_HEADER_Y, dpi) + s(ROW_H, dpi) <= s(COMPLETED_LIST_Y, dpi),
                "{dpi} DPI: the completed heading cuts into the completed list"
            );
            assert!(
                s(COMPLETED_LIST_Y, dpi) + s(COMPLETED_LIST_H, dpi) <= s(DETAIL_Y, dpi),
                "{dpi} DPI: the completed list cuts into the detail"
            );
            assert!(
                s(DETAIL_Y, dpi) + s(DETAIL_H, dpi) <= s(BUTTON_AREA_TOP, dpi),
                "{dpi} DPI: the detail cuts into the button band"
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

    /// **If the content is the same, the ListView is not touched.**
    ///
    /// An implementation that refills unconditionally every [`REFRESH_INTERVAL_MS`] would lose the
    /// selection and make [Cancel Job] unpressable the whole time nothing is happening. So that no
    /// real window has to be created, this measures the equality comparison of `JobRow` itself,
    /// which makes the early return of [`DialogState::apply_rows`] hold (without a window
    /// `GetDlgItem` fails and the refill is a no-op, so "whether it touched" cannot be observed
    /// without a window).
    #[test]
    fn identical_rows_compare_equal_so_the_refresh_is_skipped() {
        let before = vec![row(1, "実行中"), row(2, "待機中")];
        let same = vec![row(1, "実行中"), row(2, "待機中")];
        assert_eq!(
            before, same,
            "rows with the same content are not judged equal"
        );

        let promoted = vec![row(1, "実行中"), row(2, "実行中")];
        assert_ne!(
            before, promoted,
            "a change of status is lost in the equality comparison"
        );

        let finished = vec![row(2, "待機中")];
        assert_ne!(before, finished, "judged equal although a row was removed");
    }

    fn completed(
        raw_id: u64,
        outcome: &str,
    ) -> crate::presentation::components::job_history::CompletedRow {
        crate::presentation::components::job_history::CompletedRow {
            id: JobId::from_raw(raw_id),
            operation: "コピー".to_string(),
            target: "a.txt".to_string(),
            finished: "2026/09/12 12:34:56".to_string(),
            outcome: outcome.to_string(),
            detail: String::new(),
        }
    }

    /// **The two sections are compared separately.**
    ///
    /// [`DialogState::apply_rows`] compares each section with the previous one for equality and
    /// refills only the ListView of the side that changed. If both were refilled although only one
    /// changed, the selection of the running side would jump each time one more job completes, and
    /// [Cancel Job] could not be pressed. Here the per-section equality comparison itself is
    /// measured ("whether it touched" cannot be observed without a window — the same reason as the
    /// test above).
    #[test]
    fn the_two_sections_are_compared_separately() {
        let before = JobListSnapshot {
            active: vec![row(1, "実行中"), row(2, "待機中")],
            completed: vec![completed(9, "成功")],
        };
        let only_completed_changed = JobListSnapshot {
            active: vec![row(1, "実行中"), row(2, "待機中")],
            completed: vec![completed(10, "失敗"), completed(9, "成功")],
        };
        assert_eq!(
            before.active, only_completed_changed.active,
            "the running section is judged unequal although it has not changed"
        );
        assert_ne!(
            before.completed, only_completed_changed.completed,
            "the completed section is judged equal although it changed (the history would stop updating)"
        );

        let only_active_changed = JobListSnapshot {
            active: vec![row(2, "実行中")],
            completed: vec![completed(9, "成功")],
        };
        assert_ne!(before.active, only_active_changed.active);
        assert_eq!(before.completed, only_active_changed.completed);
    }

    /// **The selection is restored by `JobId`.**
    ///
    /// If it were remembered by row number, the moment the first job finishes and everything moves
    /// up by one, **a different job** would be selected (the same shape as the case in #1593 that
    /// deleted a user's connection). Here it is checked that the lookup used for the restore
    /// (`position(|row| row.id == id)`) points to the right row even in an order whose numbers have
    /// shifted.
    #[test]
    fn the_selection_is_restored_by_job_id_not_by_row_index() {
        let before = [row(1, "実行中"), row(2, "待機中"), row(3, "待機中")];
        let selected = before[2].id;

        // An order in which the first job finished and disappeared. The same row number 2 now
        // points to a different job.
        let after = [row(2, "実行中"), row(3, "待機中")];
        assert_ne!(
            after[2 - 1].id,
            after[0].id,
            "the premise of the check is broken (the order has not shifted)"
        );

        let restored = after
            .iter()
            .position(|r| r.id == selected)
            .expect("the job that was selected is still there but was not found");
        assert_eq!(after[restored].id, selected);
        assert_eq!(restored, 1, "the row number has shifted from 2 to 1");
    }

    /// Each main window finds only its own list (#2938). With one slot per process, the second
    /// window found the first window's list and its Cancel Job went to the first window.
    #[test]
    fn each_window_finds_only_its_own_list() {
        let (window_a, window_b) = (0x100, 0x200);
        let (list_a, list_b) = (0x1100, 0x1200);
        let mut lists = OpenLists::default();
        lists.insert(window_a, list_a);
        assert_eq!(
            lists.find(window_b),
            None,
            "the second window must not see the first window's list"
        );
        lists.insert(window_b, list_b);
        assert_eq!(lists.find(window_a), Some(list_a));
        assert_eq!(lists.find(window_b), Some(list_b));
        assert!(lists.contains(list_a) && lists.contains(list_b));
    }

    /// Closing one window's list leaves the other's registered, so its key handling and refresh
    /// keep working.
    #[test]
    fn closing_one_list_leaves_the_others_open() {
        let mut lists = OpenLists::default();
        lists.insert(0x100, 0x1100);
        lists.insert(0x200, 0x1200);
        lists.remove_list(0x1100);
        assert_eq!(lists.find(0x100), None);
        assert!(!lists.contains(0x1100));
        assert_eq!(lists.find(0x200), Some(0x1200));
    }

    /// A list refuses rows built by a window other than its owner — their `JobId`s would be
    /// canceled in the owner (#2938).
    #[test]
    fn rows_from_another_window_are_refused() {
        let owner = HWND(0x100 as *mut _);
        let other = HWND(0x200 as *mut _);
        assert!(accepts_rows_from(owner, owner));
        assert!(!accepts_rows_from(owner, other));
    }

    /// **Every route names the main window whose state it reads** (#2938). The pairing in
    /// `OpenLists` only helps if the list is registered under its owner, removed by its own handle,
    /// and the opening and refreshing routes pass the `hwnd` of the window whose `WindowState` built
    /// the rows. Before #2938 the refresh took no `hwnd` and pushed into the one list of the process.
    #[test]
    fn every_route_names_its_own_window() {
        let whole = crate::source_of!("job_list_dialog.rs");
        // Only the production part: the needles below are spelled out in this test too.
        let dialog = whole
            .split("#[cfg(test)]")
            .next()
            .expect("split returns at least one part")
            .to_owned();
        let handler = crate::source_of!("../windows/main_window/app_messages.rs");
        for (source, needle, what) in [
            (
                &dialog,
                ".insert(self.owner.0 as isize, window.0 as isize)",
                "a list registers under its owner",
            ),
            (
                &dialog,
                ".remove_list(window.0 as isize)",
                "a list removes itself by its own handle",
            ),
            (
                &dialog,
                "post_app_message(self.owner, AppMessage::FileOpCancel { job_id })",
                "Cancel Job goes to the owner",
            ),
            (
                &handler,
                "refresh_job_list(hwnd, state_ptr)",
                "the refresh is delivered with the receiving window",
            ),
            (
                &handler,
                "job_list_dialog::set_rows_for(hwnd, rows)",
                "the refresh pushes into the receiving window's list",
            ),
            (
                &handler,
                "job_list_dialog::open(hwnd, rows, ui_font)",
                "the list opens for the window that built the rows",
            ),
        ] {
            assert!(source.contains(needle), "{what}: `{needle}` is gone");
        }
    }
}
