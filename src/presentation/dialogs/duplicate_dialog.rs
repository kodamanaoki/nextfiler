//! The result dialog of the duplicate file search (#879).
//!
//! It receives the scanned [`DuplicateScan`], shows the duplicate groups in a list, and returns
//! the files the user chose. Deletion is not done here (the caller hands it to the existing
//! deletion job), so no file disappears inside the dialog.
//!
//! **The target is decided by selection (`LVIS_SELECTED`), not by check boxes.** Check boxes
//! (`LVS_EX_CHECKBOXES`) have no precedent in the app, and would newly bring the drawing of the
//! check mark in the dark theme and in high contrast. With selection, the route that
//! `file_verify_dialog` already takes (`LVM_SETITEMSTATE`) is enough, and narrowing down with
//! Shift / Ctrl works as it is.
//!
//! The assembly of the rows is dropped into the pure functions [`duplicate_rows`] /
//! [`summary_text`] / [`selection_text`] (the same shape as `sync_preview_dialog` /
//! `file_verify_dialog`). The order and the wording can be pinned by unit tests without creating
//! Win32 controls.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    BCM_GETIDEALSIZE, ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx,
    LIST_VIEW_ITEM_STATE_FLAGS, LVCF_FMT, LVCF_TEXT, LVCF_WIDTH, LVCFMT_RIGHT, LVCOLUMNW,
    LVIF_STATE, LVIF_TEXT, LVIS_SELECTED, LVITEMW, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVM_SETITEMW, LVN_ITEMCHANGED,
    LVN_ITEMCHANGING, LVNI_SELECTED, LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT,
    LVS_SHOWSELALWAYS, NMHDR, NMLISTVIEW, WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, GetDlgItem, MoveWindow, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_NOTIFY, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::duplicate_finder::DuplicateScan;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::utils::format_size;

/// One item handed to the deletion. The display name is attached because some file systems cannot
/// derive the name from the path (#467), and because the deletion confirmation dialog lists items
/// by name.
pub type DeleteTarget = (PathBuf, String);

/// `SS_PATHELLIPSIS`. A STATIC style that abbreviates a long path in the middle and keeps the end.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_ROOT: i32 = 100;
const ID_LISTVIEW: i32 = 101;
const ID_SUMMARY: i32 = 102;
const ID_SELECTION: i32 = 103;
const ID_SELECT_EXTRAS: i32 = 104;
const ID_CLEAR_SELECTION: i32 = 105;
const ID_DELETE: i32 = 106;

// Layout (relative to 96 DPI)
/// 720 → 840 (#2988), → 856 (#3020, the fr Delete button is 112): the two buttons on the left of
/// the band need up to 408 + 168 px in some catalogs, and they must end before the buttons at the
/// right; pinned by `duplicate_text_fits_every_catalog`.
const DIALOG_CLIENT_WIDTH: i32 = 856;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const ROW_H: i32 = 20;
const ROOT_Y: i32 = 14;
const LIST_Y: i32 = ROOT_Y + ROW_H + 8;
const LIST_H: i32 = 300;
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const SELECTION_Y: i32 = SUMMARY_Y + ROW_H + 4;
const BUTTON_AREA_TOP: i32 = SELECTION_Y + ROW_H + 6;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 12;
const BUTTON_H: i32 = 30;
/// The initial width of the 2 buttons on the left (the selection operations). The real width is
/// re-packed to the measurement of `BCM_GETIDEALSIZE`, so this is only "the width visible before
/// the re-packing" (and also the fallback value when the measurement could not be obtained).
const WIDE_BUTTON_W: i32 = 170;
/// The slack added to the measured text width (relative to 96 DPI). `BCM_GETIDEALSIZE` returns a
/// width that exactly fits the text, so applying it as it is makes the focus rectangle and the
/// underlined access key touch the edge.
const BUTTON_TEXT_SLACK: i32 = 16;
const BUTTON_GAP: i32 = 8;
/// The widths of the Delete and Close buttons on the right (96 DPI). Delete is 112 for the fr
/// caption `Supprimer(&D)` (#3020); pinned by `duplicate_text_fits_every_catalog`.
const RIGHT_BUTTON_WIDTHS: [i32; 2] = [112, BUTTON_WIDTH];
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;

/// Set / Name / Location / Size. The Location (folder) is the column most worth reading —
/// **lining up files with the same name is the normal state of this screen**, so a row cannot be
/// identified by its name alone.
const COL_WIDTHS: [i32; 4] = [76, 230, 390, 112];

fn set_control_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

/// One row of the list.
///
/// The display strings and the path to delete are built **from one and the same value**. If they
/// were built separately, adding sorting or filtering would make "the N-th row on the screen" and
/// "the N-th to delete" drift apart, and a different file from the one chosen would be deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateRow {
    /// The number of the duplicate group (1-based; for display).
    pub group: usize,
    /// The position within the group (0-based). 0 is "the one kept by default".
    pub index_in_group: usize,
    pub name: String,
    /// The folder it sits in (a path relative to the scan origin; empty if directly under the
    /// origin). The value the scan assembled is carried as it is — deriving it again from the path
    /// would give every row the same string on an ID-based cloud file system.
    pub location: String,
    pub size: u64,
    pub path: PathBuf,
    /// Whether this is the row of a reference file (#1466). A reference never becomes a deletion
    /// target (it cannot be selected, and does not enter the deletion targets).
    pub is_reference: bool,
}

impl DuplicateRow {
    /// The 4 columns fed to the list. A reference row gets a marker at the head of the Location
    /// column.
    pub fn columns(&self) -> [String; 4] {
        let location = if self.is_reference {
            format!(
                "{}{}",
                crate::fl!("duplicate-reference-marker"),
                self.location
            )
        } else {
            self.location.clone()
        };
        [
            self.group.to_string(),
            self.name.clone(),
            location,
            format_size(self.size),
        ]
    }
}

/// Drops the scan result into rows of the list.
///
/// The order of the groups is kept as the scan order. **Do not sort them largest first** — getting
/// the same screen when the same folder is examined twice matters more for following it by eye.
pub fn duplicate_rows(scan: &DuplicateScan) -> Vec<DuplicateRow> {
    let mut rows = Vec::new();
    for (index, group) in scan.groups.iter().enumerate() {
        for (position, file) in group.files.iter().enumerate() {
            rows.push(DuplicateRow {
                group: index + 1,
                index_in_group: position,
                name: file.name.clone(),
                location: file.location.clone(),
                size: group.size,
                path: file.path.clone(),
                is_reference: file.is_reference,
            });
        }
    }
    rows
}

/// The count summary. What could not be read and what was excluded are always appended.
///
/// If they were silently hidden, someone looking only at what is in the list would take it that
/// "every duplicate below is shown" (the same idea as `unreadable` / `skipped_links` of
/// `sync_preview_dialog`).
pub fn summary_text(scan: &DuplicateScan) -> String {
    let files: usize = scan.groups.iter().map(|g| g.files.len()).sum();
    // In a scan that includes references, the operation that can really be done is not "keeping
    // only one in each set" but "keeping the references" (the rows of references can be neither
    // selected nor deleted). The amount freed is also counted as the value with all the references
    // kept.
    let size = format_size(scan.total_reclaimable_bytes());
    let mut text = if scan
        .groups
        .iter()
        .any(|g| g.files.iter().any(|c| c.is_reference))
    {
        crate::fl!(
            "duplicate-summary-reference",
            groups = scan.groups.len(),
            files = files,
            size = size
        )
    } else {
        crate::fl!(
            "duplicate-summary",
            groups = scan.groups.len(),
            files = files,
            size = size
        )
    };
    if scan.unreadable_files > 0 {
        text.push_str(&crate::fl!(
            "duplicate-summary-unreadable-files",
            count = scan.unreadable_files
        ));
    }
    if scan.unreadable_dirs > 0 {
        text.push_str(&crate::fl!(
            "duplicate-summary-unreadable-dirs",
            count = scan.unreadable_dirs
        ));
    }
    if scan.skipped_links > 0 {
        text.push_str(&crate::fl!(
            "duplicate-summary-skipped-links",
            count = scan.skipped_links
        ));
    }
    text
}

/// The 1 line for the selection state. The point is that it **shows even the number of bytes
/// freed**; without it only "how many items will be deleted" is known, which does not answer the
/// motive for using this feature (freeing capacity).
pub fn selection_text(selected: &[&DuplicateRow]) -> String {
    // A reference row cannot be selected (`blocks_selection`), but it is not counted so that a
    // miscount is not shown on the display.
    let selected: Vec<&&DuplicateRow> = selected.iter().filter(|r| !r.is_reference).collect();
    if selected.is_empty() {
        return crate::fl!("duplicate-selection-none");
    }
    crate::fl!(
        "duplicate-selection",
        count = selected.len(),
        size = format_size(selected.iter().map(|r| r.size).sum::<u64>())
    )
}

/// The positions of the rows to select when keeping the first item of each group and selecting the
/// rest.
///
/// Since "keep 1" is decided mechanically, **a selection in which a whole group disappears cannot
/// be made**. There is no ground for which one to keep (it is merely the first in scan order), so
/// the premise is that the user can adjust by hand after pressing it.
pub fn extra_row_indices(rows: &[DuplicateRow]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, r)| r.index_in_group > 0)
        .map(|(i, _)| i)
        .collect()
}

/// Whether the scan includes references (whether it is a result of the reference mode).
pub fn has_reference(rows: &[DuplicateRow]) -> bool {
    rows.iter().any(|r| r.is_reference)
}

/// The positions of the rows chosen by the select-in-bulk button.
///
/// In a scan that includes references, **everything except the references** (the references remain
/// however many there are). In an all-duplicates scan, as before, everything but the first of each
/// set ([`extra_row_indices`]).
pub fn extras_to_select(rows: &[DuplicateRow]) -> Vec<usize> {
    if has_reference(rows) {
        rows.iter()
            .enumerate()
            .filter(|(_, r)| !r.is_reference)
            .map(|(i, _)| i)
            .collect()
    } else {
        extra_row_indices(rows)
    }
}

/// Builds the deletion targets from the selected rows. **Reference rows are not included** (a
/// double defense together with the gatekeeper [`blocks_selection`], which refuses the selection).
pub fn delete_targets(selected: &[&DuplicateRow]) -> Vec<DeleteTarget> {
    selected
        .iter()
        .filter(|r| !r.is_reference)
        .map(|r| (r.path.clone(), r.name.clone()))
        .collect()
}

/// Whether to reject the change in `LVN_ITEMCHANGING`. Only a change in which `LVIS_SELECTED` is
/// **newly set** on a reference row is rejected (deselection and other state changes are let
/// through). An `item` out of range (including -1, which points at all items) is let through.
pub fn blocks_selection(
    rows: &[DuplicateRow],
    item: i32,
    old_selected: bool,
    new_selected: bool,
) -> bool {
    new_selected
        && !old_selected
        && usize::try_from(item)
            .ok()
            .and_then(|i| rows.get(i))
            .is_some_and(|r| r.is_reference)
}

struct DialogState {
    rows: Vec<DuplicateRow>,
    scan: DuplicateScan,
    /// The origin that was scanned (for display).
    root: String,
    /// The targets confirmed with "Delete". `None` if the dialog was merely closed.
    result: Option<Vec<DeleteTarget>>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;

        ControlBuilder::new(window, dpi)
            .text(&self.root)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, ROOT_Y, CONTENT_W, ROW_H)
            .id(ID_ROOT)
            .build()?;

        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        // `LVS_SINGLESEL` is not set. Choosing several deletion targets is the main point of this
        // screen, and narrowing down with Shift / Ctrl can be used as it is.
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
                let cols = [
                    crate::fl!("duplicate-col-group"),
                    crate::fl!("duplicate-col-name"),
                    crate::fl!("duplicate-col-location"),
                    crate::fl!("duplicate-col-size"),
                ];
                for (index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    let mut col = LVCOLUMNW {
                        mask: LVCF_TEXT | LVCF_WIDTH | LVCF_FMT,
                        // Size is right-aligned (if the digits do not line up, the magnitudes
                        // cannot be read).
                        fmt: if index == 3 {
                            LVCFMT_RIGHT
                        } else {
                            Default::default()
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

        for (ctrl_id, y) in [(ID_SUMMARY, SUMMARY_Y), (ID_SELECTION, SELECTION_Y)] {
            ControlBuilder::new(window, dpi)
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
                .rect(MARGIN_H, y, CONTENT_W, ROW_H)
                .id(ctrl_id)
                .build()?;
        }

        let btn_y = s(BUTTON_Y, dpi);
        // The 2 buttons that operate on the selection go on the left. If they were lined up next to
        // "Delete" at the right end, a mistaken press would directly become an operation that
        // deletes files.
        for (index, (ctrl_id, text)) in [
            (
                ID_SELECT_EXTRAS,
                if has_reference(&self.rows) {
                    crate::fl!("duplicate-select-non-reference")
                } else {
                    crate::fl!("duplicate-select-extras")
                },
            ),
            (ID_CLEAR_SELECTION, crate::fl!("duplicate-clear-selection")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(
                    MARGIN_H + index as i32 * (WIDE_BUTTON_W + BUTTON_GAP),
                    BUTTON_Y,
                    WIDE_BUTTON_W,
                    BUTTON_H,
                )
                .id(*ctrl_id);
            // From the 2nd button of the band on, they are put in the same group so that the arrow
            // keys can move to the neighbor.
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        let btn_xs = DialogHelper::right_aligned_button_xs(
            s(DIALOG_CLIENT_WIDTH, dpi),
            &RIGHT_BUTTON_WIDTHS,
            dpi,
        );
        for (index, (ctrl_id, text, default)) in [
            (ID_DELETE, crate::fl!("duplicate-delete"), false),
            (id::ID_CANCEL, crate::fl!("common-close"), true),
        ]
        .iter()
        .enumerate()
        {
            // The default button is "Close". Deletion running when Enter is pressed in the list is
            // far from the user's intent, even for an operation that can be undone.
            let style = WS_CHILD | WS_VISIBLE;
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(if *default {
                    style | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32)
                } else {
                    style
                })
                .rect_raw(
                    btn_xs[index],
                    btn_y,
                    s(RIGHT_BUTTON_WIDTHS[index], dpi),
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
            &[
                ID_ROOT,
                ID_LISTVIEW,
                ID_SUMMARY,
                ID_SELECTION,
                ID_SELECT_EXTRAS,
                ID_CLEAR_SELECTION,
                ID_DELETE,
                id::ID_CANCEL,
            ],
            self.h_font,
        );
        // Re-pack the 2 left buttons to the measured width **after** applying the font (measuring
        // before applying would measure with the default system font, which does not match the
        // actual drawn width).
        self.fit_left_buttons(window);
        Ok(())
    }

    /// Re-packs the 2 left buttons to a width in which the text fits, and lays them out again.
    ///
    /// **Fixing the width in advance from the number of characters does not work** (the same as
    /// the hash column of #643). The UI font is proportional, and the width per character changes
    /// with the language and the DPI — when 170 relative to 96 DPI was given, "Select All But
    /// First in Each Set" was cut off at the right edge on a 150% real machine.
    /// `BCM_GETIDEALSIZE` corresponds to `LVSCW_AUTOSIZE` of a ListView, and returns the required
    /// width measured with the actual font.
    ///
    /// An upper limit is set so that it does not run into "Delete" at the right end. The text is
    /// cut off again as a result of the truncation, but that is **better than the buttons
    /// overlapping and being pressed by mistake** (the right end of this screen is the button that
    /// deletes files).
    fn fit_left_buttons(&self, window: HWND) {
        let dpi = self.dpi;
        // The left edge of the group of buttons at the right end. Fit in before this.
        let right_limit = DialogHelper::right_aligned_button_xs(
            s(DIALOG_CLIENT_WIDTH, dpi),
            &RIGHT_BUTTON_WIDTHS,
            dpi,
        )[0];
        let mut x = s(MARGIN_H, dpi);
        for ctrl_id in [ID_SELECT_EXTRAS, ID_CLEAR_SELECTION] {
            let Ok(btn) = (unsafe { GetDlgItem(Some(window), ctrl_id) }) else {
                continue;
            };
            let mut ideal = SIZE::default();
            unsafe {
                SendMessageW(
                    btn,
                    BCM_GETIDEALSIZE,
                    Some(WPARAM(0)),
                    Some(LPARAM(&mut ideal as *mut _ as isize)),
                );
            }
            // If the measurement could not be obtained, keep the original width (failing to obtain
            // it is an abnormal case, and the width must not become 0 there).
            let wanted = if ideal.cx > 0 {
                ideal.cx + s(BUTTON_TEXT_SLACK, dpi)
            } else {
                s(WIDE_BUTTON_W, dpi)
            };
            let width = wanted.min((right_limit - s(BUTTON_GAP, dpi) - x).max(s(BUTTON_GAP, dpi)));
            unsafe {
                let _ = MoveWindow(btn, x, s(BUTTON_Y, dpi), width, s(BUTTON_H, dpi), true);
            }
            x += width + s(BUTTON_GAP, dpi);
        }
    }

    fn fill_list(&self, window: HWND) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            for (row, cols) in self.rows.iter().map(|r| r.columns()).enumerate() {
                for (col_index, text) in cols.iter().enumerate() {
                    let mut wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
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
                    SendMessageW(
                        lv,
                        msg,
                        Some(WPARAM(0)),
                        Some(LPARAM(&mut item as *mut _ as isize)),
                    );
                }
            }
        }
    }

    /// Puts only the rows at the given positions into the selected state (the others are
    /// deselected).
    fn set_selection(&self, window: HWND, selected: &[usize]) {
        let Ok(lv) = (unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }) else {
            return;
        };
        for index in 0..self.rows.len() {
            let on = selected.contains(&index);
            let state = LVITEMW {
                mask: LVIF_STATE,
                state: if on {
                    LVIS_SELECTED
                } else {
                    LIST_VIEW_ITEM_STATE_FLAGS(0)
                },
                stateMask: LVIS_SELECTED,
                ..Default::default()
            };
            unsafe {
                SendMessageW(
                    lv,
                    LVM_SETITEMSTATE,
                    Some(WPARAM(index)),
                    Some(LPARAM(&state as *const _ as isize)),
                );
            }
        }
    }

    /// The rows currently selected.
    fn selected_rows(&self, window: HWND) -> Vec<&DuplicateRow> {
        let Ok(lv) = (unsafe { GetDlgItem(Some(window), ID_LISTVIEW) }) else {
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
            if let Some(row) = self.rows.get(index as usize)
                && !row.is_reference
            {
                out.push(row);
            }
        }
        out
    }

    /// Matches the selection-state line and the enabled/disabled state of "Delete" to the current
    /// selection.
    fn refresh_selection(&self, window: HWND) {
        let selected = self.selected_rows(window);
        set_control_text(window, ID_SELECTION, &selection_text(&selected));
        // A "Delete" that can be pressed with no selection becomes a button that does nothing when
        // pressed.
        if let Ok(btn) = unsafe { GetDlgItem(Some(window), ID_DELETE) } {
            unsafe {
                let _ = EnableWindow(btn, !selected.is_empty());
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
        set_control_text(window, ID_SUMMARY, &summary_text(&self.scan));
        // Open with nothing selected. If "everything but the first" were selected at the moment of
        // opening, the flow would delete a large amount with a single press through the
        // confirmation dialog.
        self.refresh_selection(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            ID_SELECT_EXTRAS => {
                self.set_selection(window, &extras_to_select(&self.rows));
                self.refresh_selection(window);
            }
            ID_CLEAR_SELECTION => {
                self.set_selection(window, &[]);
                self.refresh_selection(window);
            }
            ID_DELETE => {
                let targets = delete_targets(&self.selected_rows(window));
                if targets.is_empty() {
                    return LRESULT(0);
                }
                // The confirmation is shown by the caller's deletion route
                // (`handle_delete_paths_with_fs`). Confirming twice here would line up 2
                // confirmations for the same operation.
                self.result = Some(targets);
                DialogHelper::restore_parent_and_close(window);
            }
            id::ID_CANCEL => {
                self.result = None;
                DialogHelper::restore_parent_and_close(window);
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
        // A selection change by either mouse or keyboard comes here. `on_command` only looks at
        // WM_COMMAND, so the only way to pick up the selection of a ListView is WM_NOTIFY.
        if message == WM_NOTIFY {
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == ID_LISTVIEW as usize && header.code == LVN_ITEMCHANGED {
                self.refresh_selection(window);
            }
            // Reject a change that puts a reference row into the selected state (returning TRUE
            // cancels the change). The return value of the window procedure goes back to the
            // ListView as it is. Note that the route that selects with `LVM_SETITEMSTATE` from
            // inside `on_command` does not reach here because the state is borrowed, but that is
            // no problem because `extras_to_select` does not include references.
            if header.idFrom == ID_LISTVIEW as usize && header.code == LVN_ITEMCHANGING {
                let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                let selected = |flags: u32| flags & LVIS_SELECTED.0 != 0;
                if blocks_selection(
                    &self.rows,
                    nm.iItem,
                    selected(nm.uOldState),
                    selected(nm.uNewState),
                ) {
                    return Some(LRESULT(1));
                }
            }
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct DuplicateDialog {
    parent: HWND,
}

impl DuplicateDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Shows the scan result, and returns the targets as `(path, display name)` if deletion was
    /// chosen. `None` if the dialog was merely closed.
    pub fn show(
        &self,
        scan: DuplicateScan,
        root: &str,
        h_font: HFONT,
    ) -> anyhow::Result<Option<Vec<DeleteTarget>>> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let rows = duplicate_rows(&scan);
        let state = Rc::new(RefCell::new(DialogState {
            rows,
            scan,
            root: root.to_string(),
            result: None,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerDuplicateDialog"),
            title: &crate::fl!("duplicate-title"),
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

        let state = unsafe { Rc::from_raw(state_ptr) };
        let result = state.borrow().result.clone();
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::duplicate_finder::{DuplicateCandidate, DuplicateGroup};

    /// Every caption fits the control that shows it, in every catalog (#2988): the four column
    /// headers (about 12 px of margin around the text), the buttons at the right, and the two
    /// buttons at the left, which are fitted to their text at run time but must still end before
    /// the right ones.
    #[test]
    fn duplicate_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_line_fits_in_every_catalog,
        };

        for (key, width) in [
            ("duplicate-col-group", COL_WIDTHS[0]),
            ("duplicate-col-name", COL_WIDTHS[1]),
            ("duplicate-col-location", COL_WIDTHS[2]),
            ("duplicate-col-size", COL_WIDTHS[3]),
        ] {
            assert_line_fits_in_every_catalog(key, width, 12);
        }
        assert_button_fits_in_every_catalog("duplicate-delete", RIGHT_BUTTON_WIDTHS[0]);
        assert_button_fits_in_every_catalog("common-close", RIGHT_BUTTON_WIDTHS[1]);

        // What the left buttons may take, plus the text slack the run-time fitting adds.
        let (extras_w, clear_w) = (412, 172);
        for key in ["duplicate-select-extras", "duplicate-select-non-reference"] {
            assert_button_fits_in_every_catalog(key, extras_w);
        }
        assert_button_fits_in_every_catalog("duplicate-clear-selection", clear_w);
        for dpi in [96u32, 120, 144, 150, 192] {
            let right_limit = DialogHelper::right_aligned_button_xs(
                s(DIALOG_CLIENT_WIDTH, dpi),
                &RIGHT_BUTTON_WIDTHS,
                dpi,
            )[0];
            let left_end = s(MARGIN_H + extras_w + BUTTON_GAP + clear_w + BUTTON_GAP, dpi);
            assert!(
                left_end <= right_limit,
                "{dpi} DPI: the left buttons run into the right ones"
            );
        }
        let columns: i32 = COL_WIDTHS.iter().sum();
        assert!(columns <= CONTENT_W, "the columns exceed the list");
    }

    fn candidate(dir: &str, name: &str) -> DuplicateCandidate {
        DuplicateCandidate {
            path: PathBuf::from(format!(r"C:\work\{dir}\{name}")),
            name: name.to_string(),
            size: 100,
            modified: None,
            location: dir.to_string(),
            source: 0,
            is_reference: false,
        }
    }

    fn reference(dir: &str, name: &str) -> DuplicateCandidate {
        DuplicateCandidate {
            is_reference: true,
            ..candidate(dir, name)
        }
    }

    /// A group of 2 references + 2 non-references (the references line up at the head).
    fn reference_scan() -> DuplicateScan {
        DuplicateScan {
            groups: vec![DuplicateGroup {
                files: vec![
                    reference("a", "x.bin"),
                    reference("a", "y.bin"),
                    candidate("o", "x.bin"),
                    candidate("p", "x.bin"),
                ],
                size: 100,
                hex: "cc".into(),
            }],
            ..Default::default()
        }
    }

    /// Reference rows do not enter the deletion targets (even if one slips past the gatekeeper that
    /// refuses the selection, it is not handed to the deletion).
    #[test]
    fn reference_rows_are_not_delete_targets() {
        crate::tests::i18n::init_i18n();
        let rows = duplicate_rows(&reference_scan());
        let all: Vec<&DuplicateRow> = rows.iter().collect();
        let targets = delete_targets(&all);
        assert_eq!(
            targets.iter().map(|t| t.0.clone()).collect::<Vec<_>>(),
            vec![
                PathBuf::from(r"C:\work\o\x.bin"),
                PathBuf::from(r"C:\work\p\x.bin")
            ]
        );
        // They are not counted in the number of selected items either.
        assert!(selection_text(&all).contains('2'));
        assert_eq!(selection_text(&all[..2]), selection_text(&[]));
        // A reference row is not put into the selected state. Deselection and non-reference rows
        // are let through.
        assert!(blocks_selection(&rows, 0, false, true));
        assert!(!blocks_selection(&rows, 0, true, false));
        assert!(!blocks_selection(&rows, 2, false, true));
        assert!(!blocks_selection(&rows, -1, false, true));
    }

    /// In a scan that includes references, everything "except the references" is selected (the 2nd
    /// reference is not selected). An all-duplicates scan is as before.
    #[test]
    fn select_extras_skips_references() {
        let rows = duplicate_rows(&reference_scan());
        assert!(has_reference(&rows));
        assert_eq!(extras_to_select(&rows), vec![2, 3]);
        let plain = duplicate_rows(&scan());
        assert!(!has_reference(&plain));
        assert_eq!(extras_to_select(&plain), vec![1, 3, 4]);
    }

    /// A reference row gets a marker at the head of the Location column, and a non-reference row
    /// does not.
    #[test]
    fn reference_marker_prefixes_the_location() {
        crate::tests::i18n::init_i18n();
        let rows = duplicate_rows(&reference_scan());
        let marker = crate::fl!("duplicate-reference-marker");
        assert!(rows[0].columns()[2].starts_with(&marker));
        assert_eq!(rows[2].columns()[2], "o");
    }

    fn scan() -> DuplicateScan {
        DuplicateScan {
            groups: vec![
                DuplicateGroup {
                    files: vec![candidate("a", "photo.jpg"), candidate("b", "photo.jpg")],
                    size: 100,
                    hex: "aa".into(),
                },
                DuplicateGroup {
                    files: vec![
                        candidate("a", "notes.txt"),
                        candidate("b", "notes.txt"),
                        candidate("c", "copy.txt"),
                    ],
                    size: 100,
                    hex: "bb".into(),
                },
            ],
            ..Default::default()
        }
    }

    /// Rows carry the group number and line up in scan order.
    #[test]
    fn rows_carry_group_numbers_in_scan_order() {
        let rows = duplicate_rows(&scan());
        assert_eq!(
            rows.iter().map(|r| r.group).collect::<Vec<_>>(),
            vec![1, 1, 2, 2, 2]
        );
        assert_eq!(
            rows.iter().map(|r| r.index_in_group).collect::<Vec<_>>(),
            vec![0, 1, 0, 1, 2]
        );
    }

    /// The location shows **the value the scan assembled, as it is**. Deriving it again from the
    /// path would give every row the same string on an ID-based cloud file system
    /// (`gdrive://{id}`), and the column would lose its role of telling same-named files apart.
    #[test]
    fn location_column_carries_the_scanned_location() {
        let rows = duplicate_rows(&scan());
        assert_eq!(rows[0].location, "a");
        assert_eq!(rows[1].location, "b");
        assert_eq!(rows[0].name, "photo.jpg");
        assert_eq!(
            rows[1].name, "photo.jpg",
            "the name alone cannot tell them apart"
        );
    }

    /// It does not depend on how the path looks. Even if the real path is an ID, the location the
    /// scan attached is shown as it is.
    #[test]
    fn location_is_not_derived_from_the_path() {
        let scan = DuplicateScan {
            groups: vec![DuplicateGroup {
                files: vec![DuplicateCandidate {
                    path: PathBuf::from("gdrive://0BxAbC123"),
                    name: "photo.jpg".into(),
                    size: 100,
                    modified: None,
                    location: "写真/2026".into(),
                    source: 0,
                    is_reference: false,
                }],
                size: 100,
                hex: "aa".into(),
            }],
            ..Default::default()
        };
        assert_eq!(duplicate_rows(&scan)[0].location, "写真/2026");
    }

    /// The 4 columns of the list and the path of the deletion target come from the same row (the
    /// screen and the operation target do not drift apart).
    #[test]
    fn columns_and_delete_target_come_from_the_same_row() {
        crate::tests::i18n::init_i18n();
        let rows = duplicate_rows(&scan());
        let cols = rows[1].columns();
        assert_eq!(cols[0], "1");
        assert_eq!(cols[1], "photo.jpg");
        assert_eq!(cols[2], "b");
        assert_eq!(rows[1].path, PathBuf::from(r"C:\work\b\photo.jpg"));
    }

    /// "Select All But First in Each Set" always keeps the head of each group. **A selection in
    /// which everything disappears cannot be made.**
    #[test]
    fn extra_selection_always_keeps_one_per_group() {
        let rows = duplicate_rows(&scan());
        let extras = extra_row_indices(&rows);
        assert_eq!(extras, vec![1, 3, 4]);
        for group in 1..=2 {
            let kept = rows
                .iter()
                .enumerate()
                .filter(|(i, r)| r.group == group && !extras.contains(i))
                .count();
            assert_eq!(kept, 1, "group {group} should keep exactly 1");
        }
    }

    /// The summary shows the number of groups and files, and the amount freed when 1 is kept in
    /// each.
    #[test]
    fn summary_reports_groups_files_and_reclaimable_size() {
        crate::tests::i18n::init_i18n();
        let text = summary_text(&scan());
        // 2 groups, 5 files. Keeping 1 in each frees 100 × 1 + 100 × 2 = 300 bytes.
        assert!(text.contains('2'), "the set count is not shown: {text}");
        assert!(text.contains('5'), "the file count is not shown: {text}");
        assert!(
            text.contains(&format_size(300)),
            "the amount freed is not shown: {text}"
        );
    }

    /// The summary of a scan that includes references uses the wording that keeps the references,
    /// and the amount freed is the value with all the references kept (PR#2566 review P3). With 2
    /// references + 1 copy (1000 bytes each), it is 1000 bytes.
    #[test]
    fn summary_in_reference_mode_keeps_every_reference() {
        crate::tests::i18n::init_i18n();
        let file = |name: &str, is_reference: bool| DuplicateCandidate {
            is_reference,
            size: 1000,
            ..candidate("", name)
        };
        let scan = DuplicateScan {
            groups: vec![DuplicateGroup {
                files: vec![file("r1", true), file("r2", true), file("copy", false)],
                size: 1000,
                hex: "x".into(),
            }],
            ..Default::default()
        };
        let text = summary_text(&scan);
        assert_eq!(
            text,
            crate::fl!(
                "duplicate-summary-reference",
                groups = 1,
                files = 3,
                size = format_size(1000)
            )
        );
    }

    /// What could not be read and what was excluded are not hidden. If hidden, it would be taken
    /// that "every duplicate below is shown".
    #[test]
    fn summary_never_hides_unreadable_or_skipped() {
        crate::tests::i18n::init_i18n();
        let scan = DuplicateScan {
            unreadable_files: 3,
            unreadable_dirs: 2,
            skipped_links: 7,
            ..scan()
        };
        let text = summary_text(&scan);
        for needle in ["3", "2", "7"] {
            assert!(text.contains(needle), "{needle} is not shown: {text}");
        }
    }

    /// The selection state shows not only the count but also **the amount freed** (to answer the
    /// motive for using this feature).
    #[test]
    fn selection_text_reports_count_and_size() {
        crate::tests::i18n::init_i18n();
        let rows = duplicate_rows(&scan());
        let selected: Vec<&DuplicateRow> = vec![&rows[1], &rows[3]];
        let text = selection_text(&selected);
        assert!(text.contains('2'), "the count is not shown: {text}");
        assert!(
            text.contains(&format_size(200)),
            "the total of the selection is not shown: {text}"
        );

        let empty = selection_text(&[]);
        assert_ne!(empty, text);
    }
}
