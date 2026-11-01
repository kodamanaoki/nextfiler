//! The preview of the automatic sort into similarly named folders (#1368).
//!
//! For each selected item, it lists the destination that the matching
//! ([`similar_name`](crate::domain::similar_name)) chose and the degree of match, and the user
//! confirms after unchecking individual rows. The transfer is not done here — the dialog only
//! returns the confirmed "which row goes to which folder", and the caller
//! (`FileOperationController::finish_similar_sort`) hands the submission to the merge point of the
//! ordinary transfer.
//!
//! - The **scan target** (where the candidate folders are taken from) is chosen in the combo box.
//!   When it is switched, the matching is redone and the checks are set again to match whether
//!   there is a candidate (a check removed for the previous target is not carried over — the
//!   destinations of the rows change completely, so the reason for removing it is not necessarily
//!   the same).
//! - A **row without a candidate** shows "(no match)" and has its check removed, so that it cannot
//!   be checked (rejected in `LVN_ITEMCHANGING`). If it could be checked, a row that carries
//!   nothing when run would be counted on the "chosen" side.
//! - The **operation** (Move / Copy) starts from "Move" every time — the main use is an operation
//!   that tidies up a messy place. For a selection that cannot be removed from the source (a
//!   read-only place, the root of a synced folder), only Copy is listed.
//!
//! The assembly of the rows and the confirmed value are dropped into pure functions
//! ([`initial_checks`] / [`build_choice`] / [`sort_counts`]), and can be tested without creating
//! Win32 controls (the same shape as `transfer_report_dialog`).

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::Controls::{
    ICC_LISTVIEW_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, LVCF_TEXT, LVCF_WIDTH,
    LVCOLUMNW, LVIF_STATE, LVIF_TEXT, LVIS_STATEIMAGEMASK, LVITEMW, LVM_DELETEALLITEMS,
    LVM_GETITEMSTATE, LVM_INSERTCOLUMNW, LVM_INSERTITEMW, LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVM_SETITEMSTATE, LVM_SETITEMW, LVN_ITEMCHANGED, LVN_ITEMCHANGING, LVS_EX_CHECKBOXES,
    LVS_EX_DOUBLEBUFFER, LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, NMHDR, NMLISTVIEW,
    WC_LISTVIEWW,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CBN_SELCHANGE, CBS_DROPDOWNLIST, GetDlgItem,
    SM_CXVSCROLL, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_NOTIFY,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{HSTRING, w};

use crate::domain::similar_name::{SortItem, SortMatch, plan_sort};
use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;

/// One of the places from which candidate folders are taken (the scan targets).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimilarSortTarget {
    /// The wording shown in the combo box (already resolved).
    pub label: String,
    /// The names of the folders that can become candidates (directly under that place).
    pub folders: Vec<String>,
    /// The indexes into `folders` that are not made candidates (the items being sorted
    /// themselves).
    pub excluded: Vec<usize>,
}

/// The material handed to the dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimilarSortRequest {
    /// The items to sort (in selection order).
    pub items: Vec<SortItem>,
    /// The scan targets. The first is the initial value. Never empty (the caller refuses).
    pub targets: Vec<SimilarSortTarget>,
    /// Whether Move can be chosen. If false, only Copy is listed.
    pub move_allowed: bool,
}

/// The confirmed sort.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimilarSortChoice {
    /// The chosen scan target (an index into `targets`).
    pub target: usize,
    pub is_move: bool,
    /// The rows to carry: (index into `items`, index into `folders` of that target). Only the rows
    /// with a check, and never empty.
    pub rows: Vec<(usize, usize)>,
}

/// Decides the initial values of the checks from the result of the matching (only the rows with a
/// candidate get one).
pub fn initial_checks(plan: &[Option<SortMatch>]) -> Vec<bool> {
    plan.iter().map(Option::is_some).collect()
}

/// Builds the confirmed value. `None` if there is not a single row to carry (so "Run" cannot be
/// pressed).
pub fn build_choice(
    plan: &[Option<SortMatch>],
    checks: &[bool],
    target: usize,
    is_move: bool,
) -> Option<SimilarSortChoice> {
    let rows: Vec<(usize, usize)> = plan
        .iter()
        .enumerate()
        .filter(|(index, _)| checks.get(*index).copied().unwrap_or(false))
        .filter_map(|(index, m)| m.map(|m| (index, m.folder_index)))
        .collect();
    if rows.is_empty() {
        return None;
    }
    Some(SimilarSortChoice {
        target,
        is_move,
        rows,
    })
}

/// The counts of the summary: (rows to carry, number of destination folders, rows without a
/// candidate).
pub fn sort_counts(plan: &[Option<SortMatch>], checks: &[bool]) -> (usize, usize, usize) {
    let mut folders = std::collections::BTreeSet::new();
    let mut sorted = 0;
    let mut none = 0;
    for (index, m) in plan.iter().enumerate() {
        match m {
            None => none += 1,
            Some(m) if checks.get(index).copied().unwrap_or(false) => {
                sorted += 1;
                folders.insert(m.folder_index);
            }
            Some(_) => {}
        }
    }
    (sorted, folders.len(), none)
}

/// Whether to reject in `LVN_ITEMCHANGING`: only a change in which a check is **newly set** on a
/// row without a candidate.
pub fn blocks_check(plan: &[Option<SortMatch>], item: i32, old_state: u32, new_state: u32) -> bool {
    let checked = |state: u32| (state & LVIS_STATEIMAGEMASK.0) >> 12 == 2;
    checked(new_state)
        && !checked(old_state)
        && usize::try_from(item)
            .ok()
            .and_then(|i| plan.get(i))
            .is_some_and(Option::is_none)
}

/// Whether `LVN_ITEMCHANGED` includes a change of the check (the state image).
pub fn check_changed(changed: u32, old_state: u32, new_state: u32) -> bool {
    changed & LVIF_STATE.0 != 0 && (old_state ^ new_state) & LVIS_STATEIMAGEMASK.0 != 0
}

const ID_TARGET_LABEL: i32 = 101;
const ID_TARGET_COMBO: i32 = 102;
const ID_OP_LABEL: i32 = 103;
const ID_OP_COMBO: i32 = 104;
const ID_LISTVIEW: i32 = 105;
const ID_SUMMARY: i32 = 106;

/// BS_DEFPUSHBUTTON: the default button, fired by Enter.
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);

const COL_NAME: i32 = 0;
const COL_DEST: i32 = 1;
const COL_SCORE: i32 = 2;

// Layout (relative to 96 DPI).
const DIALOG_WIDTH: i32 = 640;
const MARGIN_X: i32 = 16;
const CONTENT_W: i32 = DIALOG_WIDTH - MARGIN_X * 2;
const ROW_H: i32 = 22;
const LABEL_W: i32 = 110;
const COMBO_DROPPED_H: i32 = 200;
const TARGET_Y: i32 = 12;
const TARGET_COMBO_W: i32 = CONTENT_W - LABEL_W;
const OP_Y: i32 = TARGET_Y + 32;
const OP_COMBO_W: i32 = 140;
const LIST_Y: i32 = OP_Y + 34;
const LIST_H: i32 = 260;
/// The widths of the Destination and Match columns. The Name column gets the rest.
const FIXED_COLUMN_WIDTHS: [i32; 2] = [200, 70];
const SUMMARY_Y: i32 = LIST_Y + LIST_H + 8;
const BUTTON_AREA_TOP: i32 = SUMMARY_Y + ROW_H + 4;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

/// Puts the state image index (1 = unchecked, 2 = checked) at the position of
/// `LVIS_STATEIMAGEMASK`.
fn state_image(checked: bool) -> u32 {
    (if checked { 2 } else { 1 }) << 12
}

fn control(window: HWND, ctrl_id: i32) -> Option<HWND> {
    unsafe { GetDlgItem(Some(window), ctrl_id).ok() }
}

fn set_text(window: HWND, ctrl_id: i32, text: &str) {
    if let Some(c) = control(window, ctrl_id) {
        unsafe {
            let _ = SetWindowTextW(c, &HSTRING::from(text));
        }
    }
}

fn add_string(combo: HWND, text: &str) {
    let wide = HSTRING::from(text);
    unsafe {
        let _ = SendMessageW(
            combo,
            CB_ADDSTRING,
            None,
            Some(LPARAM(wide.as_ptr() as isize)),
        );
    }
}

fn combo_index(window: HWND, ctrl_id: i32) -> Option<usize> {
    let combo = control(window, ctrl_id)?;
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None).0 };
    usize::try_from(index).ok()
}

fn set_combo_index(window: HWND, ctrl_id: i32, index: usize) {
    if let Some(combo) = control(window, ctrl_id) {
        unsafe {
            let _ = SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(index)), None);
        }
    }
}

struct DialogState {
    request: SimilarSortRequest,
    /// The matching result for the current scan target (in the same order and number as
    /// `request.items`).
    plan: Vec<Option<SortMatch>>,
    /// The check of each row. Mirrored from the ListView by `LVN_ITEMCHANGED`.
    ///
    /// The notifications that the ListView sends synchronously during a rebuild
    /// ([`rebuild`](Self::rebuild)) do not reach here — `rebuild` runs inside `on_create` /
    /// `on_command`, i.e. while `dialog_wnd_proc` is borrowing the state, so the re-entered
    /// `WM_NOTIFY` fails to borrow and falls through to `DefWindowProcW`.
    checks: Vec<bool>,
    result: Option<SimilarSortChoice>,
    h_font: HFONT,
    dpi: u32,
}

impl DialogState {
    fn target(window: HWND) -> usize {
        combo_index(window, ID_TARGET_COMBO).unwrap_or(0)
    }

    /// The operation combo box lists "Move, Copy" (only "Copy" when Move cannot be chosen).
    fn is_move(&self, window: HWND) -> bool {
        self.request.move_allowed && combo_index(window, ID_OP_COMBO).unwrap_or(0) == 0
    }

    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;
        unsafe {
            let icce = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_LISTVIEW_CLASSES,
            };
            let _ = InitCommonControlsEx(&icce);
        }
        let label = |id: i32, text: &str, y: i32| {
            ControlBuilder::new(window, dpi)
                .text(text)
                .rect(MARGIN_X, y + 3, LABEL_W, ROW_H)
                .id(id)
                .build()
        };
        let combo_style =
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32);
        let combo = |id: i32, y: i32, w: i32| {
            ControlBuilder::new(window, dpi)
                .class(w!("COMBOBOX"))
                .style(combo_style)
                .rect(MARGIN_X + LABEL_W, y, w, COMBO_DROPPED_H)
                .id(id)
                .build()
        };

        label(
            ID_TARGET_LABEL,
            &crate::fl!("similar-sort-target-label"),
            TARGET_Y,
        )?;
        let target = combo(ID_TARGET_COMBO, TARGET_Y, TARGET_COMBO_W)?;
        for t in &self.request.targets {
            add_string(target, &t.label);
        }
        label(ID_OP_LABEL, &crate::fl!("similar-sort-op-label"), OP_Y)?;
        let op = combo(ID_OP_COMBO, OP_Y, OP_COMBO_W)?;
        if self.request.move_allowed {
            add_string(op, &crate::fl!("similar-sort-op-move"));
        }
        add_string(op, &crate::fl!("similar-sort-op-copy"));

        // Rows are removed with check boxes (`LVS_EX_CHECKBOXES`, the same as
        // `transfer_report_dialog`).
        let lv = ControlBuilder::new(window, dpi)
            .class(WC_LISTVIEWW)
            .style(WINDOW_STYLE(
                WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | LVS_REPORT | LVS_SHOWSELALWAYS,
            ))
            .rect(MARGIN_X, LIST_Y, CONTENT_W, LIST_H)
            .id(ID_LISTVIEW)
            .build()?;
        unsafe {
            SendMessageW(
                lv,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                Some(WPARAM(0)),
                Some(LPARAM(
                    (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_CHECKBOXES) as isize,
                )),
            );
            // The Name column gets the remaining width. Subtract the width of the vertical scroll
            // bar so that a horizontal scroll does not appear even when it shows.
            let scrollbar = GetSystemMetricsForDpi(SM_CXVSCROLL, dpi);
            let fixed: i32 = FIXED_COLUMN_WIDTHS.iter().map(|w| s(*w, dpi)).sum();
            let name_w = s(CONTENT_W, dpi) - fixed - scrollbar - s(4, dpi);
            let headers = [
                (crate::fl!("similar-sort-col-name"), name_w),
                (
                    crate::fl!("similar-sort-col-dest"),
                    s(FIXED_COLUMN_WIDTHS[0], dpi),
                ),
                (
                    crate::fl!("similar-sort-col-score"),
                    s(FIXED_COLUMN_WIDTHS[1], dpi),
                ),
            ];
            for (index, (header, width)) in headers.iter().enumerate() {
                let mut wide: Vec<u16> = header.encode_utf16().chain(std::iter::once(0)).collect();
                let mut col = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH,
                    cx: *width,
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

        ControlBuilder::new(window, dpi)
            .style(WS_CHILD | WS_VISIBLE)
            .rect(MARGIN_X, SUMMARY_Y, CONTENT_W, ROW_H)
            .id(ID_SUMMARY)
            .build()?;

        let buttons = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        for (index, (id, text, style)) in [
            (
                ID_OK,
                crate::fl!("similar-sort-run"),
                WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON,
            ),
            (
                ID_CANCEL,
                crate::fl!("common-cancel"),
                WS_CHILD | WS_VISIBLE,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let builder = ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&text)
                .style(style)
                .rect_raw(
                    buttons[index],
                    s(BUTTON_Y, dpi),
                    s(BUTTON_WIDTH, dpi),
                    s(BUTTON_HEIGHT, dpi),
                )
                .id(id);
            if index == 0 {
                builder.build()?
            } else {
                builder.group_member(GroupMember::Button).build()?
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_TARGET_LABEL,
                ID_TARGET_COMBO,
                ID_OP_LABEL,
                ID_OP_COMBO,
                ID_LISTVIEW,
                ID_SUMMARY,
                ID_OK,
                ID_CANCEL,
            ],
            self.h_font,
        );
        Ok(())
    }

    fn set_cell(lv: HWND, row: usize, col: i32, text: &str, insert: bool) {
        let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let mut item = LVITEMW {
            mask: LVIF_TEXT,
            iItem: row as i32,
            iSubItem: col,
            pszText: windows::core::PWSTR(wide.as_mut_ptr()),
            cchTextMax: wide.len() as i32,
            ..Default::default()
        };
        let msg = if insert {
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

    fn set_checked(lv: HWND, row: usize, checked: bool) {
        let mut item = LVITEMW {
            stateMask: LVIS_STATEIMAGEMASK,
            state: windows::Win32::UI::Controls::LIST_VIEW_ITEM_STATE_FLAGS(state_image(checked)),
            ..Default::default()
        };
        unsafe {
            SendMessageW(
                lv,
                LVM_SETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(&mut item as *mut _ as isize)),
            );
        }
    }

    fn is_row_checked(lv: HWND, row: usize) -> bool {
        let state = unsafe {
            SendMessageW(
                lv,
                LVM_GETITEMSTATE,
                Some(WPARAM(row)),
                Some(LPARAM(LVIS_STATEIMAGEMASK.0 as isize)),
            )
        };
        (state.0 as u32) >> 12 == 2
    }

    /// Redoes the matching for the current scan target and rebuilds the list and the checks.
    fn rebuild(&mut self, window: HWND) {
        let target = Self::target(window);
        let Some(t) = self.request.targets.get(target) else {
            return;
        };
        self.plan = plan_sort(&self.request.items, &t.folders, &t.excluded);
        self.checks = initial_checks(&self.plan);
        let Some(lv) = control(window, ID_LISTVIEW) else {
            return;
        };
        unsafe {
            SendMessageW(lv, LVM_DELETEALLITEMS, None, None);
        }
        let none = crate::fl!("similar-sort-no-candidate");
        for (index, item) in self.request.items.iter().enumerate() {
            Self::set_cell(lv, index, COL_NAME, &item.name, true);
            let (dest, score) = match self.plan[index] {
                Some(m) => (
                    t.folders[m.folder_index].clone(),
                    format!("{}%", (m.score * 100.0).round() as u32),
                ),
                None => (none.clone(), String::new()),
            };
            Self::set_cell(lv, index, COL_DEST, &dest, false);
            Self::set_cell(lv, index, COL_SCORE, &score, false);
            Self::set_checked(lv, index, self.checks[index]);
        }
        self.refresh_summary(window);
    }

    /// Matches the summary and the enabled/disabled state of the Run button to the current checks.
    fn refresh_summary(&self, window: HWND) {
        let (sorted, folders, none) = sort_counts(&self.plan, &self.checks);
        set_text(
            window,
            ID_SUMMARY,
            &crate::fl!(
                "similar-sort-summary",
                count = sorted,
                folders = folders,
                none = none
            ),
        );
        if let Some(ok) = control(window, ID_OK) {
            unsafe {
                let _ = EnableWindow(ok, sorted > 0);
            }
        }
    }

    /// Mirrors the change of the check of 1 row into `checks` (after `LVN_ITEMCHANGED`).
    ///
    /// **Read only the row that changed.** The same notification also arrives for a change of the
    /// selection (highlight), so re-reading every row at each notification would turn just
    /// pressing Ctrl+A with thousands of rows into a number of queries quadratic in the row count.
    fn sync_check(&mut self, window: HWND, nm: &NMLISTVIEW) {
        if !check_changed(nm.uChanged.0, nm.uOldState, nm.uNewState) {
            return;
        }
        let Some(lv) = control(window, ID_LISTVIEW) else {
            return;
        };
        let Some(index) = usize::try_from(nm.iItem).ok() else {
            // -1 is a change to every row.
            for (index, check) in self.checks.iter_mut().enumerate() {
                *check = Self::is_row_checked(lv, index);
            }
            self.refresh_summary(window);
            return;
        };
        if let Some(check) = self.checks.get_mut(index) {
            *check = Self::is_row_checked(lv, index);
        }
        self.refresh_summary(window);
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{e}");
            return LRESULT(-1);
        }
        set_combo_index(window, ID_TARGET_COMBO, 0);
        set_combo_index(window, ID_OP_COMBO, 0);
        self.rebuild(window);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        match id {
            ID_OK => {
                let Some(choice) = build_choice(
                    &self.plan,
                    &self.checks,
                    Self::target(window),
                    self.is_move(window),
                ) else {
                    return LRESULT(0);
                };
                self.result = Some(choice);
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => DialogHelper::restore_parent_and_close(window),
            ID_TARGET_COMBO if code == CBN_SELCHANGE => self.rebuild(window),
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
        // ListView notifications do not arrive as WM_COMMAND (the same as `duplicate_dialog`).
        if message == WM_NOTIFY {
            let header = unsafe { &*(lparam.0 as *const NMHDR) };
            if header.idFrom == ID_LISTVIEW as usize {
                if header.code == LVN_ITEMCHANGING {
                    // Reject a change that sets a check on a row without a candidate (TRUE cancels
                    // it).
                    let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    if blocks_check(&self.plan, nm.iItem, nm.uOldState, nm.uNewState) {
                        return Some(LRESULT(1));
                    }
                }
                if header.code == LVN_ITEMCHANGED {
                    let nm = unsafe { &*(lparam.0 as *const NMLISTVIEW) };
                    self.sync_check(window, nm);
                }
            }
        }
        None
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }
}

pub struct SimilarSortDialog {
    parent: HWND,
}

impl SimilarSortDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Shows the preview of the sort and has it confirmed. `None` means abort (cancel or close).
    pub fn show(&self, request: &SimilarSortRequest, h_font: HFONT) -> Option<SimilarSortChoice> {
        if request.targets.is_empty() {
            return None;
        }
        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = initial_font.unwrap_or(h_font);

        let state = Rc::new(RefCell::new(DialogState {
            request: request.clone(),
            plan: Vec::new(),
            checks: Vec::new(),
            result: None,
            h_font: effective_font,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = crate::fl!("similar-sort-title");
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerSimilarSortDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                if let Some(f) = initial_font {
                    unsafe {
                        let _ = DeleteObject(f.into());
                    }
                }
                return None;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        if let Some(f) = initial_font {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(folder_index: usize) -> Option<SortMatch> {
        Some(SortMatch {
            folder_index,
            score: 1.0,
        })
    }

    #[test]
    fn rows_without_candidate_start_unchecked() {
        assert_eq!(initial_checks(&[m(0), None, m(1)]), vec![true, false, true]);
    }

    #[test]
    fn choice_takes_only_checked_rows_with_candidate() {
        let plan = [m(0), None, m(1), m(0)];
        let choice = build_choice(&plan, &[true, true, false, true], 1, true).unwrap();
        assert_eq!(choice.rows, vec![(0, 0), (3, 0)]);
        assert_eq!(choice.target, 1);
        assert!(choice.is_move);
    }

    #[test]
    fn choice_is_none_when_nothing_checked() {
        assert_eq!(build_choice(&[m(0), None], &[false, true], 0, false), None);
    }

    #[test]
    fn counts_folders_once() {
        let plan = [m(0), m(0), m(2), None];
        assert_eq!(sort_counts(&plan, &[true, true, true, false]), (3, 2, 1));
        assert_eq!(sort_counts(&plan, &[false, true, false, false]), (1, 1, 1));
    }

    #[test]
    fn check_is_blocked_only_on_rows_without_candidate() {
        let plan = [m(0), None];
        let on = state_image(true);
        let off = state_image(false);
        assert!(blocks_check(&plan, 1, off, on));
        assert!(!blocks_check(&plan, 0, off, on));
        // A change that removes a check, a change that leaves the state unchanged, and an
        // out-of-range item are let through.
        assert!(!blocks_check(&plan, 1, on, off));
        assert!(!blocks_check(&plan, 1, off, off));
        assert!(!blocks_check(&plan, -1, off, on));
    }

    #[test]
    fn only_state_image_changes_count_as_check_changes() {
        let on = state_image(true);
        let off = state_image(false);
        assert!(check_changed(LVIF_STATE.0, off, on));
        // A change of the selection only (LVIS_SELECTED = 2) is not a change of the check.
        assert!(!check_changed(LVIF_STATE.0, off, off | 2));
        // A change other than the state (text, and so on).
        assert!(!check_changed(LVIF_TEXT.0, off, on));
    }
}
