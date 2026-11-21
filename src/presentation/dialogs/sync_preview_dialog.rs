//! The preview before running a folder sync (#940).
//!
//! It receives the scanned [`SyncScan`], shows "what is about to happen" in a list for each mode
//! (mirror / update), and returns the [`SyncPlan`] once approved.
//!
//! Switching the mode does not rescan. The scan result does not depend on the mode, so when the
//! radio button is switched it is enough to call [`SyncPlan::build`] again. That the scan happens
//! only once is what backs "what is shown in the preview is what gets executed"; scanning each
//! time the dialog is reopened would make the preview and the execution drift apart through
//! changes to the folders in between.
//!
//! # Judgment options and per-row overrides (#1383)
//!
//! - The list shows **every row of the differences** found by the scan, and marks the rows that
//!   will not be executed as "(nothing)". If only the rows that will be executed were shown, then
//!   in the update mode the rows "Right is newer" and "Right only" would be invisible, and there
//!   would be no way to turn the direction around and bring them back to the left. The order of
//!   the rows is fixed to the scan order, so an override does not move a row (the user can go on
//!   to the next operation with the selection kept).
//! - A per-row override (→ / ← / Exclude / Default) applies to all the selected rows. A row that
//!   cannot be reversed (exists only on the left, or differs in kind,
//!   [`SyncEntry::can_reverse`]) does not accept ←.
//! - "Ignore dates" works at the stage of the plan, so the plan is rebuilt on the spot. "Compare
//!   content" works at the stage of the scan, which involves reading, so switching it closes the
//!   preview and **asks for a rescan** ([`SyncPreviewOutcome::Rescan`]). The overrides are held by
//!   relative path, so they survive across the rescan.

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_FMT, LVCF_TEXT,
    LVCF_WIDTH, LVCFMT_RIGHT, LVCOLUMNW, LVIF_TEXT, LVITEMW, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW,
    LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMW, LVNI_SELECTED,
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

use crate::application::folder_sync::{
    RowAction, RowReason, SyncChoice, SyncDirection, SyncEntry, SyncMode, SyncOptions,
    SyncOverrides, SyncPlan, SyncScan, row_action,
};
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::utils::format_size;

/// `BS_AUTORADIOBUTTON`. The `windows` crate does not expose the constant, so the real value is
/// held here (the same as `batch_rename_dialog`).
const BS_AUTORADIOBUTTON: u32 = 0x0009;
const BST_CHECKED: usize = 1;

/// `SS_PATHELLIPSIS`. A STATIC style that abbreviates a long path in the middle and keeps the end.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

const ID_PATHS: i32 = 100;
const ID_MODE_LABEL: i32 = 101;
const ID_MODE_UPDATE: i32 = 102;
const ID_MODE_MIRROR: i32 = 103;
const ID_LISTVIEW: i32 = 104;
const ID_SUMMARY: i32 = 105;
const ID_OPTIONS_LABEL: i32 = 106;
const ID_OPT_IGNORE_DATE: i32 = 107;
const ID_OPT_CONTENT: i32 = 108;
const ID_ROW_FORWARD: i32 = 109;
const ID_ROW_REVERSE: i32 = 110;
const ID_ROW_SKIP: i32 = 111;
const ID_ROW_DEFAULT: i32 = 112;

// Layout (relative to 96 DPI)
/// 640 → 800 (#2988): the compare option and the fixed-text columns of the list need the room in
/// some catalogs; pinned by `sync_preview_text_fits_every_catalog`.
const DIALOG_CLIENT_WIDTH: i32 = 800;
const MARGIN_H: i32 = 16;
const CONTENT_W: i32 = DIALOG_CLIENT_WIDTH - MARGIN_H * 2;
const PATHS_Y: i32 = 14;
const ROW_H: i32 = 20;
const MODE_Y: i32 = PATHS_Y + ROW_H + 10;
const MODE_LABEL_W: i32 = 100;
const MODE_RADIO_W: i32 = 300;
/// The widths of the two compare option check boxes (the second caption is the longest).
const OPTION_CHECK_W: [i32; 2] = [MODE_RADIO_W, 364];
const OPTIONS_Y: i32 = MODE_Y + ROW_H + 6;
const LIST_Y: i32 = OPTIONS_Y + ROW_H + 12;
const LIST_H: i32 = 280;
const ROW_OPS_Y: i32 = LIST_Y + LIST_H + 8;
const ROW_OP_W: i32 = 148;
const ROW_OP_H: i32 = 26;
const ROW_OP_GAP: i32 = 8;
const SUMMARY_Y: i32 = ROW_OPS_Y + ROW_OP_H + 10;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 6;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + 12;
/// The widths of [Run] and [Cancel] (96 DPI) (#2988).
const BUTTON_WIDTHS: [i32; 2] = [116, 96];
const BUTTON_H: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_H + 12;

/// Action / Path / Reason / Size. The relative path is the column most worth reading, so it gets a
/// wide width.
///
/// The Action and Reason columns show the catalog's fixed wording, which needs up to 140 + the
/// manual mark and 170 px in some catalogs (#2988). The total leaves the scroll bar's 19 px of
/// [`CONTENT_W`].
const COL_WIDTHS: [i32; 4] = [190, 295, 180, 84];

fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        unsafe {
            SendMessageW(
                ctrl,
                BM_SETCHECK,
                Some(WPARAM(if checked { BST_CHECKED } else { 0 })),
                Some(LPARAM(0)),
            );
        }
    }
}

fn is_checked(window: HWND, ctrl_id: i32) -> bool {
    unsafe {
        GetDlgItem(Some(window), ctrl_id)
            .is_ok_and(|ctrl| SendMessageW(ctrl, BM_GETCHECK, None, None).0 as usize == BST_CHECKED)
    }
}

fn set_control_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Ok(ctrl) = unsafe { GetDlgItem(Some(window), ctrl_id) } {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
        }
    }
}

fn mode_ctrl_id(mode: SyncMode) -> i32 {
    match mode {
        SyncMode::Update => ID_MODE_UPDATE,
        SyncMode::Mirror => ID_MODE_MIRROR,
    }
}

/// How the preview was closed (#1383).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SyncPreviewOutcome {
    /// Run was chosen. The plan that was being shown is executed as it is.
    Execute(SyncPlan),
    /// "Compare content (rescans)" was switched. Scan the same origins again with this option and
    /// reopen the preview. The mode and the per-row overrides are carried over.
    Rescan {
        mode: SyncMode,
        options: SyncOptions,
        overrides: SyncOverrides,
    },
    /// Cancel (including the close button and Esc).
    #[default]
    Cancel,
}

fn action_label(action: RowAction) -> String {
    match action {
        RowAction::Copy {
            direction: SyncDirection::ToTarget,
            overwrite: false,
        } => crate::fl!("sync-preview-op-copy"),
        RowAction::Copy {
            direction: SyncDirection::ToTarget,
            overwrite: true,
        } => crate::fl!("sync-preview-op-overwrite"),
        RowAction::Copy {
            direction: SyncDirection::ToSource,
            overwrite: false,
        } => crate::fl!("sync-preview-op-copy-back"),
        RowAction::Copy {
            direction: SyncDirection::ToSource,
            overwrite: true,
        } => crate::fl!("sync-preview-op-overwrite-back"),
        RowAction::Delete => crate::fl!("sync-preview-op-delete"),
        RowAction::KeepUntrashable => crate::fl!("sync-preview-op-keep-untrashable"),
        RowAction::Nothing => crate::fl!("sync-preview-op-none"),
    }
}

fn reason_label(reason: RowReason) -> String {
    match reason {
        RowReason::SourceOnly => crate::fl!("sync-preview-reason-source-only"),
        RowReason::TargetOnly => crate::fl!("sync-preview-reason-target-only"),
        RowReason::ContentDiffers => crate::fl!("sync-preview-reason-content"),
        RowReason::SizeDiffers => crate::fl!("sync-preview-reason-size"),
        RowReason::SourceNewer => crate::fl!("sync-preview-reason-source-newer"),
        RowReason::TargetNewer => crate::fl!("sync-preview-reason-target-newer"),
        RowReason::Same => crate::fl!("sync-preview-reason-same"),
    }
}

/// The display of 1 row (Action / Path / Reason / Size).
fn row_texts(
    entry: &SyncEntry,
    mode: SyncMode,
    options: SyncOptions,
    overrides: &SyncOverrides,
) -> [String; 4] {
    let action = row_action(entry, mode, options, overrides);
    let mut op = action_label(action);
    // Mark only the rows where the override **produces a result different from the default** (the
    // mark states "changed by hand").
    if action != row_action(entry, mode, options, &SyncOverrides::default()) {
        op.push_str(&crate::fl!("sync-preview-manual-mark"));
    }
    // A row where the right version is carried, or that exists only on the right, shows the right
    // size. Showing the size of the left version would misread the amount carried when
    // overwriting with ←.
    let shows_target = entry.source.is_none()
        || matches!(
            action,
            RowAction::Copy {
                direction: SyncDirection::ToSource,
                ..
            }
        );
    // The size of a directory is always 0. Showing `0 B` would look like an empty folder.
    let size = if entry.is_dir {
        crate::fl!("sync-preview-folder")
    } else if shows_target {
        format_size(entry.target_size)
    } else {
        format_size(entry.size)
    };
    [
        op,
        entry.relative.clone(),
        reason_label(entry.reason()),
        size,
    ]
}

/// The display of all the rows of the preview. The order is the scan order (i.e. it matches the
/// index of `scan.entries`).
///
/// Cutting the assembly of the display at the stage where it is dropped into plain strings lets
/// unit tests pin the order and the contents of the rows (without creating a Win32 ListView). The
/// execution order (delete → copy) is decided by `SyncApplyJob`, so it is independent of the order
/// of the list.
pub fn preview_rows(
    scan: &SyncScan,
    mode: SyncMode,
    options: SyncOptions,
    overrides: &SyncOverrides,
) -> Vec<[String; 4]> {
    scan.entries
        .iter()
        .map(|e| row_texts(e, mode, options, overrides))
        .collect()
}

/// Applies what was chosen with the per-row operation buttons to the selected rows. `None` means
/// "Default".
///
/// If `source_writable` is false (the left = the sync source is a read-only file system), no ← is
/// queued at all. The sync before #1383 only read the left, but ← makes the left a write
/// destination. A copy to a left that cannot be written fails at run time, and the following →
/// copies are cut off as well (the deletions are already done, so it ends as a partial sync).
fn apply_choice(
    overrides: &mut SyncOverrides,
    scan: &SyncScan,
    rows: &[usize],
    choice: Option<SyncChoice>,
    source_writable: bool,
) {
    for entry in rows.iter().filter_map(|&i| scan.entries.get(i)) {
        match choice {
            None => overrides.clear(entry),
            // Do not queue onto a row that cannot be reversed (even if queued, it would just run
            // with the default, and would become garbage that survives across the rescan).
            Some(SyncChoice::Reverse) if !source_writable || !entry.can_reverse() => {}
            Some(choice) => overrides.set(entry, choice),
        }
    }
}

struct DialogState {
    /// The scan result (independent of the mode). Switching the mode only rebuilds from this.
    scan: SyncScan,
    /// The left and right origins (for the heading).
    source_path: String,
    target_path: String,
    mode: SyncMode,
    /// The judgment options. `compare_content` is always `scan.compared_content` (what the scan
    /// actually did).
    options: SyncOptions,
    overrides: SyncOverrides,
    /// Whether the left (the sync source) can be written. If false, ← is blocked
    /// ([`apply_choice`]).
    source_writable: bool,
    /// Whether the apply job copies the versions a mirror overwrites into the Virtual Trash
    /// (#3088). If false, the summary says how many overwrites go without a copy.
    overwrites_set_aside: bool,
    /// The plan built from the current mode, options and overrides. It is returned as it is on OK.
    plan: SyncPlan,
    result: SyncPreviewOutcome,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!(
                "sync-preview-paths",
                source = self.source_path.clone(),
                target = self.target_path.clone()
            ))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_H, PATHS_Y, CONTENT_W, ROW_H)
            .id(ID_PATHS)
            .build()?;

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("sync-preview-mode"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, MODE_Y + 2, MODE_LABEL_W, ROW_H)
            .id(ID_MODE_LABEL)
            .build()?;

        // In a radio group only the 2nd and later declare the continuation (the Win32 convention:
        // the arrow keys move within the group and Tab crosses groups). The end of the group is
        // inserted by default by the next control (the options label, a check box) (#1697).
        // Without an end, the mutual exclusion of auto radio buttons extends to what follows
        // (#936).
        for (index, (ctrl_id, text)) in [
            (ID_MODE_UPDATE, crate::fl!("sync-preview-mode-update")),
            (ID_MODE_MIRROR, crate::fl!("sync-preview-mode-mirror")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTORADIOBUTTON))
                .rect(
                    MARGIN_H + MODE_LABEL_W + MODE_RADIO_W * index as i32,
                    MODE_Y + 2,
                    MODE_RADIO_W,
                    ROW_H,
                )
                .id(*ctrl_id);
            let builder = if index == 0 {
                builder
            } else {
                builder.group_member(GroupMember::Radio)
            };
            builder.build()?;
        }

        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("sync-preview-options"))
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, OPTIONS_Y + 2, MODE_LABEL_W, ROW_H)
            .id(ID_OPTIONS_LABEL)
            .build()?;
        for (index, (ctrl_id, text)) in [
            (
                ID_OPT_IGNORE_DATE,
                crate::fl!("sync-preview-opt-ignore-date"),
            ),
            (ID_OPT_CONTENT, crate::fl!("sync-preview-opt-content")),
        ]
        .iter()
        .enumerate()
        {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WINDOW_STYLE(
                    WS_CHILD.0 | WS_VISIBLE.0 | BS_AUTOCHECKBOX as u32,
                ))
                .rect(
                    MARGIN_H + MODE_LABEL_W + MODE_RADIO_W * index as i32,
                    OPTIONS_Y + 2,
                    OPTION_CHECK_W[index],
                    ROW_H,
                )
                .id(*ctrl_id)
                .build()?;
        }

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
                let cols = [
                    crate::fl!("sync-preview-col-action"),
                    crate::fl!("sync-preview-col-path"),
                    crate::fl!("sync-preview-col-reason"),
                    crate::fl!("sync-preview-col-size"),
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

        // The per-row operations. The 2nd and later continue the button band (the arrow keys can
        // move to the neighbor).
        for (index, (ctrl_id, text)) in [
            (ID_ROW_FORWARD, crate::fl!("sync-preview-row-forward")),
            (ID_ROW_REVERSE, crate::fl!("sync-preview-row-reverse")),
            (ID_ROW_SKIP, crate::fl!("sync-preview-row-skip")),
            (ID_ROW_DEFAULT, crate::fl!("sync-preview-row-default")),
        ]
        .iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(text)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(
                    MARGIN_H + (ROW_OP_W + ROW_OP_GAP) * index as i32,
                    ROW_OPS_Y,
                    ROW_OP_W,
                    ROW_OP_H,
                )
                .id(*ctrl_id);
            let builder = if index == 0 {
                builder
            } else {
                builder.group_member(GroupMember::Button)
            };
            builder.build()?;
        }

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_H, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        let btn_xs =
            DialogHelper::right_aligned_button_xs(s(DIALOG_CLIENT_WIDTH, dpi), &BUTTON_WIDTHS, dpi);
        let btn_y = s(BUTTON_Y, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("sync-preview-execute"))
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | BS_DEFPUSHBUTTON as u32,
            ))
            .rect_raw(btn_xs[0], btn_y, s(BUTTON_WIDTHS[0], dpi), s(BUTTON_H, dpi))
            .id(id::ID_OK)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(btn_xs[1], btn_y, s(BUTTON_WIDTHS[1], dpi), s(BUTTON_H, dpi))
            .id(id::ID_CANCEL)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_PATHS,
                ID_MODE_LABEL,
                ID_MODE_UPDATE,
                ID_MODE_MIRROR,
                ID_OPTIONS_LABEL,
                ID_OPT_IGNORE_DATE,
                ID_OPT_CONTENT,
                ID_LISTVIEW,
                ID_ROW_FORWARD,
                ID_ROW_REVERSE,
                ID_ROW_SKIP,
                ID_ROW_DEFAULT,
                ID_SUMMARY,
                id::ID_OK,
                id::ID_CANCEL,
            ],
            self.h_font,
        );
        Ok(())
    }

    /// Rebuilds the plan with the selected mode, options and overrides, and updates the list, the
    /// summary and the Run button.
    fn refresh(&mut self, window: HWND) {
        self.plan = SyncPlan::build(&self.scan, self.mode, self.options, &self.overrides);
        self.fill_list(window, false);
        self.refresh_summary(window);
    }

    /// Writes the text of the list. `insert` is true only the first time (the rows are created).
    ///
    /// From the second time on, the rows are not recreated and only the text is swapped.
    /// Recreating them would lose the selection, and the user would have to choose again for each
    /// operation that applies overrides to several rows in succession. The number of rows is
    /// decided by the scan result and does not change.
    fn fill_list(&self, window: HWND, insert: bool) {
        unsafe {
            let Ok(lv) = GetDlgItem(Some(window), ID_LISTVIEW) else {
                return;
            };
            let rows = preview_rows(&self.scan, self.mode, self.options, &self.overrides);
            for (row, cols) in rows.iter().enumerate() {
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
                    let msg = if insert && col_index == 0 {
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

    fn selected_rows(&self, window: HWND) -> Vec<usize> {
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
            out.push(index as usize);
        }
        out
    }

    fn refresh_summary(&self, window: HWND) {
        set_control_text(
            window,
            ID_SUMMARY,
            &summary_text(&self.plan, &self.scan, self.overwrites_set_aside),
        );
        unsafe {
            if let Ok(btn) = GetDlgItem(Some(window), id::ID_OK) {
                // Do not let a plan in which nothing happens be run (only the progress dialog would
                // appear and end).
                let _ = EnableWindow(btn, !self.plan.is_empty());
            }
        }
    }
}

/// The count summary. What the scan skipped (reparse points, folders and files that could not be
/// read) is appended if there is any.
///
/// Silently skipping would make it look like "synced, yet the contents differ", so it is always
/// shown unless the count is 0. In particular, a folder that could not be read is a statement that
/// **the preview is incomplete**, and while it is shown the list is not the whole picture of the
/// sync target. Files whose contents could not be read (#1383) remain in the list judged by date,
/// so that count is appended too.
///
/// Right → left copies (#1383) are counted separately. Mixed into "N to copy", it could not be
/// read that **the data of the left (the sync source) is rewritten**.
///
/// Rows kept because their item cannot go to the Recycle Bin (#3072) are counted too, since
/// otherwise the right would silently stay different from the left.
///
/// When `overwrites_set_aside` is false (the Virtual Trash is off) and the mirror overwrites
/// right-side files, their count is appended: those versions are replaced without a copy (#3088).
pub fn summary_text(plan: &SyncPlan, scan: &SyncScan, overwrites_set_aside: bool) -> String {
    let back = plan
        .copies
        .iter()
        .filter(|c| c.direction == SyncDirection::ToSource)
        .count();
    let forward = plan.copies.len() - back;
    let mut text = crate::fl!(
        "sync-preview-summary",
        copies = forward,
        deletes = plan.deletes.len()
    );
    if back > 0 {
        text.push_str(&crate::fl!("sync-preview-summary-back", count = back));
    }
    if plan.kept_untrashable > 0 {
        text.push_str(&crate::fl!(
            "sync-preview-untrashable",
            count = plan.kept_untrashable
        ));
    }
    if !overwrites_set_aside && !plan.set_asides.is_empty() {
        text.push_str(&crate::fl!(
            "sync-preview-overwrite-no-copy",
            count = plan.set_asides.len()
        ));
    }
    if scan.unreadable > 0 {
        text.push_str(&crate::fl!(
            "sync-preview-unreadable",
            count = scan.unreadable
        ));
    }
    if scan.unreadable_files > 0 {
        text.push_str(&crate::fl!(
            "sync-preview-unreadable-files",
            count = scan.unreadable_files
        ));
    }
    if scan.skipped_links > 0 {
        text.push_str(&crate::fl!(
            "sync-preview-skipped-links",
            count = scan.skipped_links
        ));
    }
    text
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        set_checked(window, mode_ctrl_id(self.mode), true);
        set_checked(window, ID_OPT_IGNORE_DATE, self.options.ignore_date);
        set_checked(window, ID_OPT_CONTENT, self.options.compare_content);
        if !self.source_writable
            && let Ok(btn) = unsafe { GetDlgItem(Some(window), ID_ROW_REVERSE) }
        {
            // If the left cannot be written, ← queues nothing even when pressed (`apply_choice`).
            // If it looked pressable, the reason it has no effect would not be clear.
            unsafe {
                let _ = EnableWindow(btn, false);
            }
        }
        self.fill_list(window, true);
        self.refresh(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, ctrl_id: i32, _code: u32) -> LRESULT {
        match ctrl_id {
            ID_MODE_UPDATE | ID_MODE_MIRROR => {
                // Read again from the actual check state (deciding from the pressed ID would
                // disagree with the selection when the keyboard moves within the group).
                self.mode = if is_checked(window, ID_MODE_MIRROR) {
                    SyncMode::Mirror
                } else {
                    SyncMode::Update
                };
                self.refresh(window);
            }
            ID_OPT_IGNORE_DATE => {
                self.options.ignore_date = is_checked(window, ID_OPT_IGNORE_DATE);
                self.refresh(window);
            }
            ID_OPT_CONTENT => {
                // Content comparison works at the stage of the scan. The plan cannot be rebuilt
                // from the current scan result, so the dialog is closed and a rescan is requested
                // (the same when switching it back off — rows dropped as matching are not in the
                // current result).
                self.result = SyncPreviewOutcome::Rescan {
                    mode: self.mode,
                    options: SyncOptions {
                        compare_content: is_checked(window, ID_OPT_CONTENT),
                        ..self.options
                    },
                    overrides: self.overrides.clone(),
                };
                DialogHelper::restore_parent_and_close(window);
            }
            ID_ROW_FORWARD | ID_ROW_REVERSE | ID_ROW_SKIP | ID_ROW_DEFAULT => {
                let choice = match ctrl_id {
                    ID_ROW_FORWARD => Some(SyncChoice::Forward),
                    ID_ROW_REVERSE => Some(SyncChoice::Reverse),
                    ID_ROW_SKIP => Some(SyncChoice::Skip),
                    _ => None,
                };
                let rows = self.selected_rows(window);
                apply_choice(
                    &mut self.overrides,
                    &self.scan,
                    &rows,
                    choice,
                    self.source_writable,
                );
                self.refresh(window);
            }
            id::ID_OK => {
                self.result = SyncPreviewOutcome::Execute(self.plan.clone());
                DialogHelper::restore_parent_and_close(window);
            }
            id::ID_CANCEL => {
                self.result = SyncPreviewOutcome::Cancel;
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

/// The initial state handed to [`SyncPreviewDialog::show`] (#1383).
pub struct SyncPreviewRequest<'a> {
    pub scan: SyncScan,
    pub source_path: &'a str,
    pub target_path: &'a str,
    /// The mode selected at first (the previous choice is carried over).
    pub mode: SyncMode,
    /// The judgment options. `compare_content` is not looked at and `scan.compared_content` is
    /// used (the state of the check represents what the scan actually did).
    pub options: SyncOptions,
    /// The per-row overrides carried over across the rescan.
    pub overrides: SyncOverrides,
    /// Whether the file system of the left (the sync source) can be written
    /// (`as_writable().is_some()`). If false, ← is blocked.
    pub source_writable: bool,
    /// Whether the apply job will copy the versions a mirror overwrites into the Virtual Trash,
    /// i.e. the Virtual Trash policy is on (#3088).
    pub overwrites_set_aside: bool,
}

pub struct SyncPreviewDialog {
    parent: HWND,
}

impl SyncPreviewDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Shows the preview and returns how it was closed.
    pub fn show(
        &self,
        request: SyncPreviewRequest<'_>,
        h_font: HFONT,
    ) -> anyhow::Result<SyncPreviewOutcome> {
        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let options = SyncOptions {
            compare_content: request.scan.compared_content,
            ..request.options
        };
        let state = Rc::new(RefCell::new(DialogState {
            scan: request.scan,
            source_path: request.source_path.to_string(),
            target_path: request.target_path.to_string(),
            mode: request.mode,
            options,
            overrides: request.overrides,
            source_writable: request.source_writable,
            overwrites_set_aside: request.overwrites_set_aside,
            plan: SyncPlan::default(),
            result: SyncPreviewOutcome::Cancel,
            h_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerSyncPreviewDialog"),
            title: &crate::fl!("sync-preview-title"),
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
    use crate::application::folder_compare::ItemDiff;
    use crate::application::folder_sync::{ContentVerdict, SyncCopy, SyncDelete};
    use crate::domain::virtual_path::VirtualPath;
    use std::path::PathBuf;

    /// Every caption fits the control that shows it, in every catalog (#2988): the labels, the mode
    /// radio buttons and the compare check boxes, the row operation and the run / cancel buttons,
    /// and the fixed wording of the Action, Reason and Size columns of the list (the headers and
    /// the cell texts; the Action cell may carry the manual mark). The columns must also leave the
    /// scroll bar's room, and the button row must stay inside the dialog.
    #[test]
    fn sync_preview_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_button_fits_in_every_catalog, assert_check_fits_in_every_catalog,
            assert_label_fits_in_every_catalog, assert_line_fits_in_every_catalog,
        };

        for key in ["sync-preview-mode", "sync-preview-options"] {
            assert_label_fits_in_every_catalog(key, MODE_LABEL_W, ROW_H);
        }
        for key in ["sync-preview-mode-update", "sync-preview-mode-mirror"] {
            assert_check_fits_in_every_catalog(key, MODE_RADIO_W);
        }
        for (key, width) in [
            ("sync-preview-opt-ignore-date", OPTION_CHECK_W[0]),
            ("sync-preview-opt-content", OPTION_CHECK_W[1]),
        ] {
            assert_check_fits_in_every_catalog(key, width);
        }
        for key in [
            "sync-preview-row-forward",
            "sync-preview-row-reverse",
            "sync-preview-row-skip",
            "sync-preview-row-default",
        ] {
            assert_button_fits_in_every_catalog(key, ROW_OP_W);
        }
        assert_button_fits_in_every_catalog("sync-preview-execute", BUTTON_WIDTHS[0]);
        assert_button_fits_in_every_catalog("common-cancel", BUTTON_WIDTHS[1]);

        // The list: the headers and the catalog's fixed wording. 12 px of margin around the text;
        // the Action cell may also carry the manual mark (about 16 px).
        for key in ["sync-preview-col-action", "sync-preview-col-path"] {
            assert_line_fits_in_every_catalog(
                key,
                if key.ends_with("action") {
                    COL_WIDTHS[0]
                } else {
                    COL_WIDTHS[1]
                },
                12,
            );
        }
        for key in [
            "sync-preview-op-copy",
            "sync-preview-op-overwrite",
            "sync-preview-op-copy-back",
            "sync-preview-op-overwrite-back",
            "sync-preview-op-delete",
            "sync-preview-op-none",
        ] {
            assert_line_fits_in_every_catalog(key, COL_WIDTHS[0], 12 + 16);
        }
        assert_line_fits_in_every_catalog("sync-preview-col-reason", COL_WIDTHS[2], 12);
        for key in [
            "sync-preview-reason-source-only",
            "sync-preview-reason-target-only",
            "sync-preview-reason-content",
            "sync-preview-reason-size",
            "sync-preview-reason-source-newer",
            "sync-preview-reason-target-newer",
            "sync-preview-reason-same",
        ] {
            assert_line_fits_in_every_catalog(key, COL_WIDTHS[2], 12);
        }
        assert_line_fits_in_every_catalog("sync-preview-col-size", COL_WIDTHS[3], 12);
        assert_line_fits_in_every_catalog("sync-preview-folder", COL_WIDTHS[3], 12);

        // The columns leave room for the scroll bar (17 px) and the frame (2 px).
        let total: i32 = COL_WIDTHS.iter().sum();
        assert!(
            total + 19 <= CONTENT_W,
            "the columns exceed the list: {total}"
        );

        // The rows of controls stay inside the dialog, and the button row does not overlap.
        let row_ops = (ROW_OP_W + ROW_OP_GAP) * 4 - ROW_OP_GAP;
        assert!(row_ops <= CONTENT_W, "the row operations exceed the dialog");
        let options_end = MODE_LABEL_W + MODE_RADIO_W + OPTION_CHECK_W[1];
        assert!(
            options_end <= CONTENT_W,
            "the compare options exceed the dialog"
        );
        for dpi in [96u32, 120, 144, 150, 192] {
            let client = s(DIALOG_CLIENT_WIDTH, dpi);
            let xs = DialogHelper::right_aligned_button_xs(client, &BUTTON_WIDTHS, dpi);
            assert!(
                xs[0] + s(BUTTON_WIDTHS[0], dpi) <= xs[1],
                "{dpi} DPI: the buttons overlap"
            );
            assert!(
                xs[1] + s(BUTTON_WIDTHS[1], dpi) <= client,
                "{dpi} DPI: the cancel button sticks out"
            );
        }
    }

    fn vpath(path: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(path))
    }

    fn entry(relative: &str, left: bool, right: bool, diff: ItemDiff) -> SyncEntry {
        SyncEntry {
            relative: relative.to_string(),
            is_dir: false,
            size: 2048,
            source: left.then(|| vpath(&format!(r"C:\src\{relative}"))),
            target: right.then(|| vpath(&format!(r"D:\dst\{relative}"))),
            target_parent: vpath(r"D:\dst"),
            diff,
            source_parent: vpath(r"C:\src"),
            target_size: if right { 10 } else { 0 },
            kind_mismatch: false,
            target_is_link: false,
            content: ContentVerdict::NotCompared,
            target_untrashable: false,
        }
    }

    /// Applies overrides on the premise that the left can be written (most of the tests use this).
    fn choose(
        overrides: &mut SyncOverrides,
        scan: &SyncScan,
        rows: &[usize],
        choice: Option<SyncChoice>,
    ) {
        apply_choice(overrides, scan, rows, choice, true);
    }

    /// If the left (the sync source) is a read-only file system, ← is not queued (#1383).
    ///
    /// Fails when: `apply_choice` does not look at `source_writable` (a copy to a left that cannot
    /// be written fails at run time, and even the following → are cut off).
    #[test]
    fn reverse_is_not_recorded_when_the_source_is_read_only() {
        let scan = scan();
        let mut overrides = SyncOverrides::default();
        apply_choice(
            &mut overrides,
            &scan,
            &[1, 2, 3],
            Some(SyncChoice::Reverse),
            false,
        );
        assert!(overrides.is_empty());
        // Anything other than ← does not make the left a write destination, so it can be applied
        // even to a read-only one.
        apply_choice(&mut overrides, &scan, &[1], Some(SyncChoice::Skip), false);
        assert_eq!(overrides.get(&scan.entries[1]), Some(SyncChoice::Skip));
    }

    /// 4 rows: Left only / Left is newer / Right is newer / Right only.
    fn scan() -> SyncScan {
        SyncScan {
            entries: vec![
                entry(
                    "new.txt",
                    true,
                    false,
                    ItemDiff {
                        missing: true,
                        ..ItemDiff::default()
                    },
                ),
                entry(
                    "upd.txt",
                    true,
                    true,
                    ItemDiff {
                        newer: true,
                        ..ItemDiff::default()
                    },
                ),
                entry(
                    "theirs.txt",
                    true,
                    true,
                    ItemDiff {
                        older: true,
                        ..ItemDiff::default()
                    },
                ),
                entry("gone.txt", false, true, ItemDiff::default()),
            ],
            ..SyncScan::default()
        }
    }

    fn update_rows(scan: &SyncScan, overrides: &SyncOverrides) -> Vec<[String; 4]> {
        preview_rows(scan, SyncMode::Update, SyncOptions::default(), overrides)
    }

    #[test]
    fn rows_follow_the_scan_order_and_include_rows_that_do_nothing() {
        crate::tests::i18n::init_i18n();
        // Even in the update mode, the "Right is newer" and "Right only" rows are shown (if not
        // shown, they cannot be brought back with ←). The order is the scan order, and an
        // override does not move a row.
        let rows = update_rows(&scan(), &SyncOverrides::default());
        assert_eq!(
            rows.iter().map(|r| r[1].as_str()).collect::<Vec<_>>(),
            vec!["new.txt", "upd.txt", "theirs.txt", "gone.txt"]
        );
        assert_eq!(
            rows.iter().map(|r| r[0].clone()).collect::<Vec<_>>(),
            vec![
                crate::fl!("sync-preview-op-copy"),
                crate::fl!("sync-preview-op-overwrite"),
                crate::fl!("sync-preview-op-none"),
                crate::fl!("sync-preview-op-none"),
            ]
        );
    }

    #[test]
    fn mirror_mode_shows_the_deletion_on_the_target_only_row() {
        crate::tests::i18n::init_i18n();
        let rows = preview_rows(
            &scan(),
            SyncMode::Mirror,
            SyncOptions::default(),
            &SyncOverrides::default(),
        );
        assert_eq!(rows[2][0], crate::fl!("sync-preview-op-overwrite"));
        assert_eq!(rows[3][0], crate::fl!("sync-preview-op-delete"));
    }

    #[test]
    fn rows_name_the_reason_of_each_difference() {
        crate::tests::i18n::init_i18n();
        let rows = update_rows(&scan(), &SyncOverrides::default());
        assert_eq!(rows[0][2], crate::fl!("sync-preview-reason-source-only"));
        assert_eq!(rows[1][2], crate::fl!("sync-preview-reason-source-newer"));
        assert_eq!(rows[2][2], crate::fl!("sync-preview-reason-target-newer"));
        assert_eq!(rows[3][2], crate::fl!("sync-preview-reason-target-only"));
    }

    #[test]
    fn reversed_rows_are_marked_and_show_the_size_of_the_target_version() {
        crate::tests::i18n::init_i18n();
        // What ← carries is the right version. Unless the size column also shows the right
        // version, the amount carried is misread.
        let scan = scan();
        let mut overrides = SyncOverrides::default();
        choose(&mut overrides, &scan, &[2, 3], Some(SyncChoice::Reverse));
        let rows = update_rows(&scan, &overrides);
        let mark = crate::fl!("sync-preview-manual-mark");
        assert_eq!(
            rows[2][0],
            crate::fl!("sync-preview-op-overwrite-back") + &mark
        );
        assert_eq!(rows[3][0], crate::fl!("sync-preview-op-copy-back") + &mark);
        assert_eq!(rows[2][3], format_size(10));
        assert_eq!(rows[1][3], format_size(2048));
    }

    #[test]
    fn an_override_that_cannot_take_effect_is_not_recorded() {
        crate::tests::i18n::init_i18n();
        // ← on a row that exists only on the left would mean deleting the left, so it is not
        // accepted. If queued, it would become garbage that survives across the rescan.
        let scan = scan();
        let mut overrides = SyncOverrides::default();
        choose(&mut overrides, &scan, &[0], Some(SyncChoice::Reverse));
        assert!(overrides.is_empty());
        assert_eq!(
            update_rows(&scan, &overrides)[0][0],
            crate::fl!("sync-preview-op-copy")
        );
    }

    #[test]
    fn skip_and_default_round_trip_on_the_selected_rows() {
        crate::tests::i18n::init_i18n();
        let scan = scan();
        let mut overrides = SyncOverrides::default();
        choose(&mut overrides, &scan, &[0, 1], Some(SyncChoice::Skip));
        let rows = update_rows(&scan, &overrides);
        let skipped = crate::fl!("sync-preview-op-none") + &crate::fl!("sync-preview-manual-mark");
        assert_eq!(rows[0][0], skipped);
        assert_eq!(rows[1][0], skipped);
        choose(&mut overrides, &scan, &[0, 1], None);
        assert!(overrides.is_empty());
    }

    #[test]
    fn an_override_matching_the_default_is_not_marked() {
        crate::tests::i18n::init_i18n();
        // Applying → to a row that is → by default does not change how it looks (the mark states
        // "different from the default").
        let scan = scan();
        let mut overrides = SyncOverrides::default();
        choose(&mut overrides, &scan, &[1], Some(SyncChoice::Forward));
        assert_eq!(
            update_rows(&scan, &overrides)[1][0],
            crate::fl!("sync-preview-op-overwrite")
        );
    }

    #[test]
    fn size_column_shows_folders_as_such() {
        crate::tests::i18n::init_i18n();
        // The size of a directory is always 0. Showing `0 B` would look like an empty folder.
        let mut scan = scan();
        scan.entries[0].is_dir = true;
        let rows = update_rows(&scan, &SyncOverrides::default());
        assert_eq!(rows[0][3], crate::fl!("sync-preview-folder"));
        assert_eq!(rows[1][3], format_size(2048));
    }

    fn plan() -> SyncPlan {
        SyncPlan {
            mode: SyncMode::Mirror,
            deletes: vec![SyncDelete {
                target: vpath(r"D:\dst\gone.txt"),
                relative: "gone.txt".to_string(),
                is_dir: false,
            }],
            copies: vec![
                SyncCopy {
                    source: vpath(r"C:\src\new.txt"),
                    dest_dir: vpath(r"D:\dst"),
                    relative: "new.txt".to_string(),
                    is_dir: false,
                    size: 2048,
                    overwrite: false,
                    direction: SyncDirection::ToTarget,
                },
                SyncCopy {
                    source: vpath(r"D:\dst\upd.txt"),
                    dest_dir: vpath(r"C:\src"),
                    relative: "upd.txt".to_string(),
                    is_dir: false,
                    size: 10,
                    overwrite: true,
                    direction: SyncDirection::ToSource,
                },
            ],
            ..SyncPlan::default()
        }
    }

    #[test]
    fn summary_counts_reverse_copies_separately() {
        crate::tests::i18n::init_i18n();
        // Right → left rewrites the data of the left. Mixed into "N to copy", it could not be read
        // that the left changes.
        let text = summary_text(&plan(), &SyncScan::default(), true);
        let forward = crate::fl!("sync-preview-summary", copies = 1usize, deletes = 1usize);
        assert!(text.starts_with(&forward), "{text}");
        assert!(text.contains(&crate::fl!("sync-preview-summary-back", count = 1usize)));

        let forward_only = SyncPlan {
            copies: plan().copies[..1].to_vec(),
            ..plan()
        };
        assert_eq!(
            summary_text(&forward_only, &SyncScan::default(), true),
            forward
        );
    }

    #[test]
    fn summary_mentions_skipped_links_only_when_there_are_any() {
        let scan = SyncScan::default();
        let plain = summary_text(&plan(), &scan, true);
        let with_links = summary_text(
            &plan(),
            &SyncScan {
                skipped_links: 2,
                ..SyncScan::default()
            },
            true,
        );
        assert!(with_links.starts_with(&plain));
        assert!(with_links.len() > plain.len());
    }

    /// Fails when: the label of `RowAction::KeepUntrashable` falls back to another label (the user
    /// would read a kept row as a deletion or as "nothing").
    #[test]
    fn an_untrashable_row_is_labelled_as_kept() {
        crate::tests::i18n::init_i18n();
        let mut untrashable = scan();
        untrashable.entries[3].target_untrashable = true;
        let rows = preview_rows(
            &untrashable,
            SyncMode::Mirror,
            SyncOptions::default(),
            &SyncOverrides::default(),
        );
        assert_eq!(rows[3][0], crate::fl!("sync-preview-op-keep-untrashable"));

        let rows = preview_rows(
            &scan(),
            SyncMode::Mirror,
            SyncOptions::default(),
            &SyncOverrides::default(),
        );
        assert_eq!(rows[3][0], crate::fl!("sync-preview-op-delete"));
    }

    /// Fails when: `summary_text` does not append the kept count (or appends it at 0).
    #[test]
    fn summary_mentions_untrashable_rows_only_when_there_are_any() {
        crate::tests::i18n::init_i18n();
        let scan = SyncScan::default();
        let none = summary_text(&plan(), &scan, true);
        assert!(!none.contains(&crate::fl!("sync-preview-untrashable", count = 1usize)));
        let kept = SyncPlan {
            kept_untrashable: 2,
            ..plan()
        };
        let text = summary_text(&kept, &scan, true);
        assert!(text.contains(&crate::fl!("sync-preview-untrashable", count = 2usize)));
    }

    #[test]
    fn summary_reports_folders_and_files_that_could_not_be_read() {
        // While there is a branch that could not be read, this list is not the whole picture of
        // the sync target. It is always appended. (The wording itself belongs to i18n, so here
        // only the fact that "the count line is added" is checked.)
        let plain = summary_text(&plan(), &SyncScan::default(), true);
        let with_unreadable = summary_text(
            &plan(),
            &SyncScan {
                unreadable: 3,
                ..SyncScan::default()
            },
            true,
        );
        assert!(with_unreadable.starts_with(&plain));
        assert!(with_unreadable.len() > plain.len());

        // Files whose contents could not be read (#1383) are appended in the same way, and do not
        // hide the folder side.
        let with_files = summary_text(
            &plan(),
            &SyncScan {
                unreadable: 3,
                unreadable_files: 1,
                ..SyncScan::default()
            },
            true,
        );
        assert!(with_files.starts_with(&with_unreadable));
        assert!(with_files.len() > with_unreadable.len());

        // An unreadable branch and the exclusion of links can also happen at the same time. One
        // must not hide the other.
        let with_both = summary_text(
            &plan(),
            &SyncScan {
                unreadable: 3,
                skipped_links: 2,
                ..SyncScan::default()
            },
            true,
        );
        assert!(with_both.starts_with(&with_unreadable));
        assert!(with_both.len() > with_unreadable.len());
    }

    /// Fails when: the note is missing while the Virtual Trash is off and the mirror overwrites
    /// files, shows although the overwrites are copied aside, or shows with nothing to overwrite.
    #[test]
    fn summary_notes_overwrites_without_a_copy() {
        crate::tests::i18n::init_i18n();
        let scan = SyncScan::default();
        let with_overwrites = SyncPlan {
            set_asides: vec![SyncDelete {
                target: vpath(r"D:\dst\upd.txt"),
                relative: "upd.txt".to_string(),
                is_dir: false,
            }],
            ..plan()
        };
        let note = crate::fl!("sync-preview-overwrite-no-copy", count = 1usize);
        assert!(summary_text(&with_overwrites, &scan, false).contains(&note));
        assert!(!summary_text(&with_overwrites, &scan, true).contains(&note));
        assert!(!summary_text(&plan(), &scan, false).contains(&note));
    }
}
