//! The list of the file type summary (#1467, the menu bar "Tools > File Type Summary..." / the
//! command palette).
//!
//! The aggregation itself is already done by
//! [`file_type_summary`](crate::application::file_type_summary), and this is a read-only screen
//! that **only lines up the results it receives** (the same shape as
//! `notification_history_dialog` / `transfer_report_dialog`). The assembly of the rows is dropped
//! into the pure functions [`display_rows`] / [`summary_line`], so the format and the order can be
//! tested without creating Win32 controls.
//!
//! # Switching the target ("Selected items only")
//!
//! **The aggregations of all items and of the selection are both finished before the dialog
//! opens.** The reason for not aggregating again when the check is toggled is that navigation and
//! automatic refresh are still delivered during the modal loop (see the module comment of
//! `popup_host`), and re-fetching the list after closing or at the time of the switch would
//! **count a different place**. If it just holds 2 snapshots taken at the moment of opening and
//! swaps the display, that mismatch cannot occur structurally.
//!
//! The "selected items" here are the **check set** (what enters with `Space` / `Ctrl`·`Shift`
//! click), the same as what the other commands act on. The highlight is effectively the
//! **cursor**: it moves to the first row each time the list is replaced, and to the cursor row
//! with the arrows. If that were counted, "Selected items only" would by default be a table of
//! just the 1 cursor row, and no item chosen with `Space` would be in it.
//!
//! When there is no check, the check box is disabled. The fallback of
//! `Pane::get_selected_file_items`, "if the checks are empty, the 1 focused row", is not brought in
//! either — it is a rule for deciding the target of an operation as 1 item, not the target of an
//! aggregation.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCFMT_LEFT, LVCFMT_RIGHT, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_DELETEALLITEMS,
    LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, GetDlgItem, SendMessageW,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::file_type_summary::{FileTypeSummary, SummaryKey};
use crate::application::item_model::format_with_commas;
use crate::domain::file_type_group::FileTypeGroup;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::utils::format_size;

/// `SS_PATHELLIPSIS`. A STATIC style that abbreviates long wording in the middle and keeps the
/// end.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

/// The cell for a value that is not counted (the size and share of a folder row).
///
/// Writing `0 B` / `0.0%` would read as "every folder is empty". Counting what is under a folder
/// is the job of the folder size calculation (#39), so this cell **shows that it is not
/// counted**.
const NOT_COUNTED: &str = "—";

const ID_LISTVIEW: i32 = 100;
const ID_SUMMARY: i32 = 101;
const ID_CHK_SELECTION_ONLY: i32 = 102;
/// The Close button. `IsDialogMessageW` delivers `Esc` as `IDCANCEL`, so it is received with this
/// id (handled the same as `notification_history_dialog`; `Enter` can arrive as `IDOK`, so both
/// close).
const ID_BTN_CLOSE: i32 = id::ID_CANCEL;

// Layout (relative to 96 DPI). The width is aligned with `notification_history_dialog` /
// `transfer_report_dialog` / `file_verify_dialog` — **do not solve it by widening** (#643 widened
// it to 880 and it stuck out of the screen on a 150% real machine).
const DIALOG_CLIENT_WIDTH: i32 = 780;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const LIST_Y: i32 = 14;
const LIST_H: i32 = 300;
const CHECK_Y: i32 = LIST_Y + LIST_H + 10;
const CHECK_W: i32 = 300;
const SUMMARY_Y: i32 = CHECK_Y + ROW_H + 6;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 10;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 8;
/// The width of the button. **It must be the same value as
/// [`DialogHelper::calc_right_aligned_buttons`], which decides the position**
/// (`transfer_report_dialog`, which put its own value, stuck out by 3px on a 144 DPI real machine).
const BUTTON_W: i32 = crate::presentation::dialogs::dialog_helper::BUTTON_WIDTH;
const BUTTON_H: i32 = 26;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 14;

/// The initial widths of "Type / Group / Count / Size / Share".
///
/// The type is about `.jpeg`, the group is 1 word, and the count, size and share are right-aligned
/// numbers, so the surplus goes to the 2 left columns that are meant to be read. The total is made
/// smaller than [`CONTENT_W`] by the amount of the vertical scroll bar.
const COL_WIDTHS: [i32; 5] = [170, 150, 110, 150, 110];

/// Number columns are right-aligned (if the digits do not line up, the magnitudes cannot be read).
/// The **first column of a ListView cannot be right-aligned** (`LVCFMT_RIGHT` is ignored if
/// specified), so the first one is always left-aligned.
const COL_RIGHT_ALIGNED: [bool; 5] = [false, false, true, true, true];

/// The cells of 1 display row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryDisplayRow {
    pub kind: String,
    pub group: String,
    pub count: String,
    pub size: String,
    pub share: String,
}

impl SummaryDisplayRow {
    fn cells(&self) -> [&str; 5] {
        [
            &self.kind,
            &self.group,
            &self.count,
            &self.size,
            &self.share,
        ]
    }
}

/// Drops the aggregation result into display rows (pure). The order of [`FileTypeSummary::rows`]
/// is kept as it is.
///
/// The wording is resolved in the current locale **at every call** (`fl!` returns the message-id
/// as it is when the loader is not initialized, so the order and the format alone can be verified
/// from tests too).
pub fn display_rows(summary: &FileTypeSummary) -> Vec<SummaryDisplayRow> {
    summary
        .rows
        .iter()
        .map(|row| {
            // A folder row does not count the size, so it shows no share either (there is no
            // numerator).
            let counted = row.key != SummaryKey::Folder;
            SummaryDisplayRow {
                kind: kind_label(&row.key),
                group: group_label(row.group),
                count: format_with_commas(row.count as u64),
                size: if counted {
                    format_size(row.size)
                } else {
                    NOT_COUNTED.to_string()
                },
                share: if counted {
                    format!("{:.1}%", summary.size_ratio(row.size) * 100.0)
                } else {
                    NOT_COUNTED.to_string()
                },
            }
        })
        .collect()
}

/// The 1 line shown under the list (pure).
///
/// If there is even 1 folder, the caveat "not counted below themselves" is always added. A total
/// shown without the caveat looks like a value that counted the contents of the folders as well
/// (the same reason as "partly unreadable" of #39). A list with nothing to count **does not come
/// here in the first place** (`FileOpsHandler` returns with a toast without opening), so there is
/// no dedicated wording for the empty case.
pub fn summary_line(summary: &FileTypeSummary) -> String {
    let count = format_with_commas(summary.total_count as u64);
    let size = format_size(summary.total_size);
    if summary.folder_count > 0 {
        crate::fl!(
            "file-type-summary-total-with-folders",
            count = count,
            size = size,
            folders = format_with_commas(summary.folder_count as u64)
        )
    } else {
        crate::fl!("file-type-summary-total", count = count, size = size)
    }
}

fn kind_label(key: &SummaryKey) -> String {
    match key {
        SummaryKey::Folder => crate::fl!("file-type-summary-kind-folder"),
        SummaryKey::NoExtension => crate::fl!("file-type-summary-kind-no-extension"),
        // The extension is shown with its dot (a bare `jpg` cannot be read as to what kind of
        // value it is without a column heading).
        SummaryKey::Extension(ext) => format!(".{ext}"),
    }
}

/// The display name of a group. An extension that is not in the table (`group` is `None`) is left
/// blank — writing "Other" would look as if it were classified, but in fact it is merely not in
/// the table.
///
/// It is not received with a wildcard so that this becomes a compile error when a group is added to
/// [`FileTypeGroup`] (if the table and the display split apart, updating only one of them would
/// slip through).
fn group_label(group: Option<FileTypeGroup>) -> String {
    let Some(group) = group else {
        return String::new();
    };
    match group {
        FileTypeGroup::Executable => crate::fl!("file-type-group-executable"),
        FileTypeGroup::Image => crate::fl!("file-type-group-image"),
        FileTypeGroup::Audio => crate::fl!("file-type-group-audio"),
        FileTypeGroup::Video => crate::fl!("file-type-group-video"),
        FileTypeGroup::Document => crate::fl!("file-type-group-document"),
        FileTypeGroup::Archive => crate::fl!("file-type-group-archive"),
        FileTypeGroup::Folder => crate::fl!("file-type-group-folder"),
        // A pseudo group for search only (`type=file`). It never becomes the heading of an
        // aggregation row.
        FileTypeGroup::File => String::new(),
    }
}

struct DialogState {
    /// The aggregation of all items shown in the list (after the filter is applied, i.e. what is
    /// visible on the screen).
    all: FileTypeSummary,
    /// The aggregation of only the checked items. `None` if nothing is checked (the check box is
    /// disabled).
    selected: Option<FileTypeSummary>,
    /// Which of the two is being shown now.
    showing_selected: bool,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    /// The aggregation to show now.
    fn current(&self) -> &FileTypeSummary {
        match (self.showing_selected, self.selected.as_ref()) {
            (true, Some(selected)) => selected,
            _ => &self.all,
        }
    }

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
        // No row check boxes (`LVS_EX_CHECKBOXES`) — there is no operation that can be started by
        // choosing rows, and the list is read-only (the "Selected items only" below is a switch of
        // the target, not a selection of rows).
        ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
            ))
            .rect(MARGIN_H, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        // SAFETY: Sends the initialization messages to the ListView created just before.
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
                    crate::fl!("file-type-summary-col-kind"),
                    crate::fl!("file-type-summary-col-group"),
                    crate::fl!("file-type-summary-col-count"),
                    crate::fl!("file-type-summary-col-size"),
                    crate::fl!("file-type-summary-col-share"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        fmt: if COL_RIGHT_ALIGNED[index] {
                            LVCFMT_RIGHT
                        } else {
                            LVCFMT_LEFT
                        },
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
            .class(w!("BUTTON"))
            .text(&crate::fl!("file-type-summary-selection-only"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32))
            .rect(MARGIN_H, CHECK_Y, CHECK_W, ROW_H)
            .id(ID_CHK_SELECTION_ONLY)
            .build()?;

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
            &[ID_LISTVIEW, ID_CHK_SELECTION_ONLY, ID_SUMMARY, ID_BTN_CLOSE],
            self.h_font,
        );
        Ok(())
    }

    /// Rebuilds the list and the summary line for the current target ([`Self::current`]).
    fn refresh(&self, window: HWND) {
        let rows = display_rows(self.current());
        // SAFETY: Replaces the ListView created as a child of `window`.
        unsafe {
            if let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) {
                SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
                for (row_index, row) in rows.iter().enumerate() {
                    for (col_index, text) in row.cells().iter().enumerate() {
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

        let mut wide: Vec<u16> = summary_line(self.current())
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is null-terminated. It is passed only for the duration of the call.
        unsafe {
            if let Ok(label) = GetDlgItem(Some(window), ID_SUMMARY) {
                let _ = SetWindowTextW(label, windows::core::PCWSTR(wide.as_mut_ptr()));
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
        // SAFETY: Sends the initial state to the check box created just before.
        unsafe {
            if let Ok(chk) = GetDlgItem(Some(window), ID_CHK_SELECTION_ONLY) {
                let has_selection = self.selected.is_some();
                let _ = EnableWindow(chk, has_selection);
                SendMessageW(
                    chk,
                    BM_SETCHECK,
                    Some(WPARAM(usize::from(self.showing_selected))),
                    Some(LPARAM(0)),
                );
            }
        }
        self.refresh(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        if ctrl_id == ID_CHK_SELECTION_ONLY {
            // `BS_AUTOCHECKBOX` toggles its own check state **before** sending the notification, so
            // the real state can simply be read without branching on the notification code (since
            // `BS_NOTIFY` is not set, only `BN_CLICKED` / `BN_DBLCLK` come here). Reading the
            // actual state rather than the state a comment assumes is the lesson of #1946.
            // SAFETY: Queries our own child control.
            let checked = unsafe {
                GetDlgItem(Some(window), ID_CHK_SELECTION_ONLY)
                    .is_ok_and(|chk| SendMessageW(chk, BM_GETCHECK, None, None).0 != 0)
            };
            // Without checks, `selected` is `None` and `current()` falls to all items.
            self.showing_selected = checked;
            self.refresh(window);
            return LRESULT(0);
        }
        // `Esc` is `IDCANCEL` and `Enter` is `IDOK` (see the doc of [`ID_BTN_CLOSE`]). It is a
        // read-only screen, so both just close.
        if ctrl_id == ID_BTN_CLOSE || ctrl_id == id::ID_OK {
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// Opens the file type summary (modal).
///
/// `all` is the aggregation of all items shown in the list, and `selected` is the aggregation of
/// only the checked items (`None` if nothing is checked). **Both are snapshots fixed before
/// opening** (see the module documentation). When there are checks, the selection side is shown
/// first — a check is an explicit operation, so it can be taken that the user is asking about it
/// (that the highlight cannot be the default is as the module documentation says).
pub fn show(parent: HWND, all: FileTypeSummary, selected: Option<FileTypeSummary>, h_font: HFONT) {
    // SAFETY: `parent` is a valid window. 0 means failure to obtain it (falls to the default 96).
    let dpi = unsafe { GetDpiForWindow(parent) };
    let dpi = if dpi == 0 { 96 } else { dpi };

    let showing_selected = selected.is_some();
    let state = Rc::new(RefCell::new(DialogState {
        all,
        selected,
        showing_selected,
        h_font,
        dpi,
    }));
    let state_ptr = Rc::into_raw(state);

    let handle = DialogHelper::register_and_create_window(WindowCreateParams {
        parent,
        class_name: w!("NextFilerFileTypeSummaryDialog"),
        title: &crate::fl!("file-type-summary-title"),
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
            log::error!("Could not create the file type summary: {e}");
            // SAFETY: If `register_and_create_window` failed, ownership has not been transferred.
            unsafe {
                let _ = Rc::from_raw(state_ptr);
            }
            return;
        }
    };

    DialogHelper::run_modal_loop(parent, handle);
    // SAFETY: By the time the modal loop is left, the window has been destroyed. Ownership is taken
    // back here.
    unsafe {
        let _ = Rc::from_raw(state_ptr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::file_type_summary::summarize;
    use crate::domain::FileItem;
    use crate::domain::file_system::FileType;
    use std::path::PathBuf;

    fn item(name: &str, file_type: FileType, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("gdrive://{}", name.len())),
            file_type,
            size,
            None,
            0,
        )
    }

    fn file(name: &str, size: u64) -> FileItem {
        item(name, FileType::File, size)
    }

    #[test]
    fn rows_keep_the_summary_order_and_format_the_cells() {
        let items = [file("a.zip", 750), file("b.txt", 250)];
        let rows = display_rows(&summarize(items.iter()));

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, ".zip");
        assert_eq!(rows[0].count, "1");
        assert_eq!(rows[0].size, format_size(750));
        assert_eq!(rows[0].share, "75.0%");
        assert_eq!(rows[1].kind, ".txt");
        assert_eq!(rows[1].share, "25.0%");
    }

    #[test]
    fn the_folder_row_says_it_is_not_counted() {
        // Writing `0 B` / `0.0%` would read as "every folder is empty".
        let items = [item("src", FileType::Directory, 4096), file("a.txt", 10)];
        let rows = display_rows(&summarize(items.iter()));

        assert_eq!(rows[0].count, "1");
        assert_eq!(rows[0].size, NOT_COUNTED);
        assert_eq!(rows[0].share, NOT_COUNTED);
        assert_eq!(rows[1].size, format_size(10));
    }

    #[test]
    fn counts_are_grouped_with_commas() {
        let items: Vec<FileItem> = (0..1234).map(|i| file(&format!("f{i}.txt"), 1)).collect();
        let rows = display_rows(&summarize(items.iter()));

        assert_eq!(rows[0].count, "1,234");
    }

    #[test]
    fn shares_stay_finite_for_an_all_zero_listing() {
        // Even with a total of 0 bytes it does not become `NaN%` (the division happens in 1 place,
        // `size_ratio`).
        let items = [file("a.txt", 0), file("b.zip", 0)];
        let rows = display_rows(&summarize(items.iter()));

        for row in &rows {
            assert_eq!(row.share, "0.0%", "the share of {:?} is broken", row.kind);
        }
    }

    #[test]
    fn an_unknown_extension_has_no_group_label() {
        let items = [file("a.unknownext", 1)];
        let rows = display_rows(&summarize(items.iter()));

        assert_eq!(
            rows[0].group, "",
            "writing a group name for an extension not in the table makes it look classified"
        );
    }

    /// **The button does not stick out of the client area.** The position is decided by
    /// [`DialogHelper::calc_right_aligned_buttons`] and the drawn width by [`BUTTON_W`], so unless
    /// both look at the same value they silently drift apart (the 3px overhang of
    /// `transfer_report_dialog`).
    #[test]
    fn the_close_button_fits_inside_the_dialog() {
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let width = s(BUTTON_W, dpi);
            let xs = DialogHelper::calc_right_aligned_buttons(client, 1, dpi);
            assert_eq!(xs.len(), 1);
            assert!(
                xs[0] >= 0,
                "{dpi} DPI: the button is outside the left edge of the client area (x={})",
                xs[0]
            );
            assert!(
                xs[0] + width <= client,
                "{dpi} DPI: the button sticks out {} past the right edge {client} of the client area",
                xs[0] + width - client
            );
        }
    }

    /// The total width of the columns does not exceed the width of the list. If it did, a
    /// horizontal scroll bar would appear in the initial display and hide the rightmost "Share".
    #[test]
    fn the_columns_fit_inside_the_list() {
        let total: i32 = COL_WIDTHS.iter().sum();
        assert!(
            total <= CONTENT_W,
            "the total of the columns {total}px exceeds the list width {CONTENT_W}px"
        );
    }

    /// The first column of a ListView cannot be right-aligned (it is ignored if specified), so the
    /// right-alignment must not be specified for the first column.
    #[test]
    fn the_first_column_is_left_aligned() {
        assert!(!COL_RIGHT_ALIGNED[0]);
        assert_eq!(COL_RIGHT_ALIGNED.len(), COL_WIDTHS.len());
    }

    /// The vertically stacked elements do not overlap from the top down, and fit inside the client
    /// area down to the button band.
    ///
    /// **Look at the scaled values for each DPI.** Comparing only the constants relative to 96
    /// makes the expression collapse by constant folding and measure nothing, whereas what matters
    /// on a real machine is the value after `scale_to_dpi`.
    #[test]
    fn the_rows_stack_downward_inside_the_client_area() {
        for dpi in [96u32, 120, 144, 150, 192] {
            assert!(
                s(LIST_Y, dpi) + s(LIST_H, dpi) <= s(CHECK_Y, dpi),
                "{dpi} DPI: the list runs into the check box"
            );
            assert!(
                s(CHECK_Y, dpi) + s(ROW_H, dpi) <= s(SUMMARY_Y, dpi),
                "{dpi} DPI: the check box runs into the summary line"
            );
            assert!(
                s(SUMMARY_Y, dpi) + s(ROW_H, dpi) <= s(BUTTON_AREA_TOP, dpi),
                "{dpi} DPI: the summary line runs into the button band"
            );
            assert!(
                s(BUTTON_AREA_TOP, dpi) <= s(BUTTON_Y, dpi),
                "{dpi} DPI: the button sticks out above the top edge of the band"
            );
            assert!(
                s(BUTTON_Y, dpi) + s(BUTTON_H, dpi) <= s(DIALOG_CLIENT_HEIGHT, dpi),
                "{dpi} DPI: the button sticks out past the bottom edge of the client area"
            );
        }
    }
}
