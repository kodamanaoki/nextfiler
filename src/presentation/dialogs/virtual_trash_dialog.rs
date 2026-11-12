//! The restore screen of the Virtual Trash (#2714; Go menu > "Open Virtual Trash" / command palette
//! `open-virtual-trash`).
//!
//! What the Virtual Trash (#1434) set aside can be undone with `Z`, but the Undo history is lost
//! on restart. This screen reads the `manifest.toml` of the set-aside folder, lists the set-aside
//! items newest first by "Deleted / Name / Original location / Status", and is the entry point for
//! [Restore], [Delete] and [Empty all].
//!
//! The screen **only returns the rows chosen and the button pressed**, and touches neither files
//! nor jobs (the same design as the Undo history, #1463). The confirmation for permanent deletion
//! is also shown by the caller after this window closes — if the confirmation's modal loop ran
//! while this window's state was still borrowed, a notification arriving during the loop would
//! borrow that state again.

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

use crate::presentation::components::virtual_trash::{RowStatus, VirtualTrashRow};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

/// `SS_PATHELLIPSIS`. A STATIC style that abbreviates a long text in the middle and keeps its end.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_BTN_RESTORE: i32 = 102;
const ID_BTN_DISCARD: i32 = 103;
const ID_BTN_EMPTY: i32 = 104;
const ID_BTN_OPEN_FOLDER: i32 = 105;
/// The Close button. `IsDialogMessageW` delivers `Esc` as `IDCANCEL`, so it is received by this id.
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;
/// Re-reading the selection (posted so that it is coalesced; the same as `undo_history_dialog`).
const WM_REFRESH_SELECTION: u32 = WM_APP + 1;

// Layout (based on 96 DPI). The width matches `undo_history_dialog`.
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 300;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
const BUTTON_H: i32 = 26;
/// The widths of the right-aligned band (Restore, Delete, Empty all, Close), at 96 DPI. The captions
/// of en need 134 / 82 / 98 (#2988), and Empty all is 108 for pt-BR (#3019); pinned by
/// `virtual_trash_text_fits_every_catalog`.
const BUTTON_WIDTHS: [i32; 4] = [140, 96, 108, 96];
/// [Open folder] at the left edge. Its text is long, so it is wider than the buttons of the right
/// band.
const OPEN_FOLDER_W: i32 = 130;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// The initial widths of "Deleted / Name / Original location / Status". The total is a little
/// smaller than [`CONTENT_W`] to leave room for the vertical scroll bar.
const COL_WIDTHS: [i32; 4] = [130, 190, 280, 120];

/// The button that was pressed. Rows are indices into the `rows` that were shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VirtualTrashChoice {
    /// Restores the chosen rows to their original location (every row of the selection is
    /// restorable).
    Restore(Vec<usize>),
    /// Permanently deletes the chosen rows (the caller confirms).
    Discard(Vec<usize>),
    /// Permanently deletes every set-aside item that was visible when the dialog opened (the
    /// caller confirms).
    EmptyAll,
    /// Opens the set-aside folder in a file list (to look at the contents or carry them by hand).
    OpenFolder,
}

struct DialogState {
    rows: Vec<VirtualTrashRow>,
    /// Whether there is even one set-aside unit (including a unit with a manifest but no rows).
    /// Whether [Empty all] is available.
    has_entries: bool,
    h_font: HFONT,
    dpi: u32,
    selected: Vec<usize>,
    refresh_posted: bool,
    result: Option<VirtualTrashChoice>,
}

/// The verdict on the selection. The summary line and the enabled state of the buttons are decided
/// from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    NoneSelected,
    /// All are restorable. `partial` tells whether it includes a "Partly deleted" row.
    Restorable {
        count: usize,
        partial: bool,
    },
    /// Includes a row that cannot be restored (permanent deletion is still possible).
    HasUnrestorable {
        unrestorable: usize,
    },
}

fn verdict(rows: &[VirtualTrashRow], selected: &[usize]) -> Verdict {
    if selected.is_empty() {
        return Verdict::NoneSelected;
    }
    let statuses = selected
        .iter()
        .filter_map(|&r| rows.get(r))
        .map(|r| r.status);
    let unrestorable = statuses.clone().filter(|s| !s.is_restorable()).count();
    if unrestorable > 0 {
        return Verdict::HasUnrestorable { unrestorable };
    }
    Verdict::Restorable {
        count: selected.len(),
        partial: statuses.clone().any(|s| s == RowStatus::Partial),
    }
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        // SAFETY: Initializes the common controls. Calling it several times is harmless.
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        // Multiple selection (without `LVS_SINGLESEL`).
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
            ))
            .rect(MARGIN_H, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        // SAFETY: Sends the initialization messages to the ListView just created.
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
                    crate::fl!("virtual-trash-col-time"),
                    crate::fl!("virtual-trash-col-name"),
                    crate::fl!("virtual-trash-col-location"),
                    crate::fl!("virtual-trash-col-status"),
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

        // [Open folder] at the left edge. It can be pressed even when there is no set-aside folder
        // (the caller tells the user with a toast).
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("virtual-trash-button-open-folder"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_PUSHBUTTON as u32))
            .rect(MARGIN_H, BUTTON_Y, OPEN_FOLDER_W, BUTTON_H)
            .id(ID_BTN_OPEN_FOLDER)
            .build()?;

        // The right band. [Restore] and [Delete] are disabled until something is chosen, and [Empty
        // all] is disabled when nothing is set aside. The default button is [Close] — Enter with
        // nothing chosen does nothing (Enter on a restorable selection restores in the `ID_OK`
        // arm).
        let btn_xs =
            DialogHelper::right_aligned_button_xs(s(DIALOG_CLIENT_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
        let right = [
            (
                ID_BTN_RESTORE,
                crate::fl!("virtual-trash-button-restore"),
                true,
            ),
            (
                ID_BTN_DISCARD,
                crate::fl!("virtual-trash-button-discard"),
                true,
            ),
            (
                ID_BTN_EMPTY,
                crate::fl!("virtual-trash-button-empty"),
                !self.has_entries,
            ),
        ];
        for (i, (ctrl_id, text, disabled)) in right.into_iter().enumerate() {
            let mut style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_PUSHBUTTON as u32);
            if disabled {
                style |= WS_DISABLED;
            }
            let mut builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&text)
                .style(style)
                .rect_raw(
                    btn_xs[i],
                    s(BUTTON_Y, dpi),
                    s(BUTTON_WIDTHS[i], dpi),
                    s(BUTTON_H, dpi),
                )
                .id(ctrl_id);
            if i > 0 {
                // The buttons of the band go in the same group so that the arrow keys move to the
                // neighbor (#1697).
                builder = builder.group_member(GroupMember::Button);
            }
            builder.build()?;
        }
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-close"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(
                btn_xs[3],
                s(BUTTON_Y, dpi),
                s(BUTTON_WIDTHS[3], dpi),
                s(BUTTON_H, dpi),
            )
            .id(ID_BTN_CLOSE)
            .group_member(GroupMember::Button)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_LISTVIEW,
                ID_SUMMARY,
                ID_BTN_OPEN_FOLDER,
                ID_BTN_RESTORE,
                ID_BTN_DISCARD,
                ID_BTN_EMPTY,
                ID_BTN_CLOSE,
            ],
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
                let cells = [&item.time, &item.name, &item.location, &status];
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

    /// Re-reads the ListView's selection and reflects it in the summary line and the enabled state
    /// of the buttons.
    fn refresh_selection(&mut self, window: HWND) {
        self.selected = selected_rows(window);
        let verdict = verdict(&self.rows, &self.selected);
        let summary = if self.rows.is_empty() {
            crate::fl!("virtual-trash-empty")
        } else {
            summary_text(verdict)
        };
        let mut wide: Vec<u16> = summary.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is null-terminated and is passed only for the duration of the call. The
        // child windows were created by `window`.
        unsafe {
            if let Ok(label) = GetDlgItem(Some(window), ID_SUMMARY) {
                let _ = SetWindowTextW(label, windows::core::PCWSTR(wide.as_mut_ptr()));
            }
            if let Ok(btn) = GetDlgItem(Some(window), ID_BTN_RESTORE) {
                let _ = EnableWindow(btn, matches!(verdict, Verdict::Restorable { .. }));
            }
            if let Ok(btn) = GetDlgItem(Some(window), ID_BTN_DISCARD) {
                let _ = EnableWindow(btn, verdict != Verdict::NoneSelected);
            }
        }
    }

    /// Notes the button that was pressed and closes. If it cannot be pressed in this state, it does
    /// nothing (even when the button is disabled, Enter and a double click do not go through the
    /// button and arrive here as [Restore]).
    fn choose(&mut self, window: HWND, ctrl_id: i32) {
        self.selected = selected_rows(window);
        let verdict = verdict(&self.rows, &self.selected);
        let choice = match ctrl_id {
            ID_BTN_RESTORE if matches!(verdict, Verdict::Restorable { .. }) => {
                VirtualTrashChoice::Restore(self.selected.clone())
            }
            ID_BTN_DISCARD if verdict != Verdict::NoneSelected => {
                VirtualTrashChoice::Discard(self.selected.clone())
            }
            ID_BTN_EMPTY if self.has_entries => VirtualTrashChoice::EmptyAll,
            ID_BTN_OPEN_FOLDER => VirtualTrashChoice::OpenFolder,
            _ => return,
        };
        self.result = Some(choice);
        DialogHelper::restore_parent_and_close(window);
    }
}

/// Collects the ListView's selected rows from the top.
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
        RowStatus::Ready => crate::fl!("virtual-trash-status-ready"),
        RowStatus::Partial => crate::fl!("virtual-trash-status-partial"),
        RowStatus::Unresolvable => crate::fl!("virtual-trash-status-unresolvable"),
        RowStatus::Unreadable => crate::fl!("virtual-trash-status-unreadable"),
    }
}

fn summary_text(verdict: Verdict) -> String {
    match verdict {
        Verdict::NoneSelected => crate::fl!("virtual-trash-summary-none"),
        Verdict::Restorable {
            count,
            partial: false,
        } => crate::fl!("virtual-trash-summary-ready", count = count),
        Verdict::Restorable {
            count,
            partial: true,
        } => crate::fl!("virtual-trash-summary-partial", count = count),
        Verdict::HasUnrestorable { unrestorable } => {
            crate::fl!("virtual-trash-summary-unrestorable", count = unrestorable)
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
        self.refresh_selection(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            // Enter cannot look up the default button and arrives as `IDOK` (the same as
            // `undo_history_dialog`). Pressing Enter after choosing in the list means the intent is
            // to restore, so it is confirmed only for a restorable selection.
            id::ID_OK => self.choose(window, ID_BTN_RESTORE),
            ID_BTN_RESTORE | ID_BTN_DISCARD | ID_BTN_EMPTY | ID_BTN_OPEN_FOLDER => {
                self.choose(window, ctrl_id)
            }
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
        // A change of the ListView's selection and a double click arrive only through WM_NOTIFY.
        if message == WM_NOTIFY {
            // SAFETY: The lParam of WM_NOTIFY points to the sender's NMHDR.
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == ID_LISTVIEW as usize {
                if header.code == LVN_ITEMCHANGED {
                    // SAFETY: The lParam of LVN_ITEMCHANGED points to an NMLISTVIEW.
                    let change = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    let selection_changed = change.uChanged.contains(LVIF_STATE)
                        && ((change.uOldState ^ change.uNewState) & LVIS_SELECTED.0) != 0;
                    // Select all (Ctrl+A) sends as many notifications as there are rows at once, so
                    // the re-read is posted and coalesced into one.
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
                    // So as not to destroy the parent in the middle of the processing of the
                    // ListView that sent the notification, post it as a press of [Restore] and
                    // settle it after returning from the notification.
                    // SAFETY: Only posts to its own window.
                    unsafe {
                        let _ = PostMessageW(
                            Some(window),
                            WM_COMMAND,
                            WPARAM(ID_BTN_RESTORE as usize),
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

/// Opens the restore screen of the Virtual Trash (modal). If it is closed with a button, it
/// returns that choice.
///
/// The rows are a snapshot taken when it opened
/// ([`trash_rows`](crate::presentation::components::virtual_trash::trash_rows)). What the returned
/// indices map to is decided by the caller from the same snapshot.
pub fn show(
    parent: HWND,
    rows: Vec<VirtualTrashRow>,
    has_entries: bool,
    h_font: HFONT,
) -> Option<VirtualTrashChoice> {
    // SAFETY: `parent` is a valid window. 0 means the query failed (fall to the default of 96).
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let state = Rc::new(RefCell::new(DialogState {
        rows,
        has_entries,
        h_font,
        dpi,
        selected: Vec::new(),
        refresh_posted: false,
        result: None,
    }));
    let state_ptr = Rc::into_raw(state);

    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerVirtualTrashDialog"),
        title: &crate::fl!("virtual-trash-title"),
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
            log::error!("Could not create the Virtual Trash screen: {e}");
            // SAFETY: If `register_and_create_window` failed, ownership has not been transferred.
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
            return None;
        }
    };

    DialogHelper::run_modal_loop(parent, handle);
    // SAFETY: By the time the modal loop exits, the window has been destroyed. Ownership is
    // reclaimed here.
    let state = unsafe { Rc::from_raw(state_ptr) };
    state.borrow_mut().result.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The captions of the buttons fit their width in every catalog (#2988). [Restore] and
    /// [Empty all] were cut off in en.
    #[test]
    fn virtual_trash_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::assert_button_fits_in_every_catalog;

        for (key, width) in [
            ("virtual-trash-button-restore", BUTTON_WIDTHS[0]),
            ("virtual-trash-button-discard", BUTTON_WIDTHS[1]),
            ("virtual-trash-button-empty", BUTTON_WIDTHS[2]),
            ("common-close", BUTTON_WIDTHS[3]),
            ("virtual-trash-button-open-folder", OPEN_FOLDER_W),
        ] {
            assert_button_fits_in_every_catalog(key, width);
        }
    }

    fn row(status: RowStatus) -> VirtualTrashRow {
        VirtualTrashRow {
            entry: 0,
            item: Some(0),
            time: String::new(),
            name: String::new(),
            location: String::new(),
            status,
        }
    }

    /// If even one row that cannot be restored is mixed in, [Restore] cannot be pressed. A partly
    /// deleted row can be restored, but the summary tells that it becomes a merge. Fails when these
    /// are mixed up.
    #[test]
    fn verdict_blocks_restore_on_any_unrestorable_row() {
        let rows = vec![
            row(RowStatus::Ready),
            row(RowStatus::Partial),
            row(RowStatus::Unresolvable),
            row(RowStatus::Unreadable),
        ];
        assert_eq!(verdict(&rows, &[]), Verdict::NoneSelected);
        assert_eq!(
            verdict(&rows, &[0]),
            Verdict::Restorable {
                count: 1,
                partial: false
            }
        );
        assert_eq!(
            verdict(&rows, &[0, 1]),
            Verdict::Restorable {
                count: 2,
                partial: true
            }
        );
        assert_eq!(
            verdict(&rows, &[0, 2, 3]),
            Verdict::HasUnrestorable { unrestorable: 2 }
        );
    }

    /// The left [Open folder] and the right band fit inside the client area and do not overlap (at
    /// each DPI).
    #[test]
    fn the_buttons_fit_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let xs = DialogHelper::right_aligned_button_xs(client, &BUTTON_WIDTHS, dpi);
            assert_eq!(xs.len(), BUTTON_WIDTHS.len());
            assert!(
                s(MARGIN_H, dpi) + s(OPEN_FOLDER_W, dpi) < xs[0],
                "{dpi} DPI: [Open folder] overlaps the right band"
            );
            for (i, pair) in xs.windows(2).enumerate() {
                assert!(
                    pair[0] + s(BUTTON_WIDTHS[i], dpi) <= pair[1],
                    "{dpi} DPI: the buttons overlap each other"
                );
            }
            assert!(
                xs[xs.len() - 1] + s(BUTTON_WIDTHS[BUTTON_WIDTHS.len() - 1], dpi) <= client,
                "{dpi} DPI: a button extends past the right edge of the client area"
            );
        }
    }

    /// The total width of the columns does not exceed the width of the list (if it did, a
    /// horizontal scroll bar would appear in the initial display).
    #[test]
    fn the_columns_fit_inside_the_list() {
        let total: i32 = COL_WIDTHS.iter().sum();
        assert!(
            total <= CONTENT_W,
            "the column total {total}px exceeds the list width {CONTENT_W}px"
        );
    }

    /// The elements stacked vertically do not overlap, and everything down to the button band fits
    /// inside the client area.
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
