//! The condition-selection dialog of the folder-comparison mark (#861).
//!
//! After showing the path of the opposite pane, it lets the user pick with check boxes which
//! differences to mark (missing / newer / different size / also in the other pane / same name and
//! size / identical contents, #1349). The judgment itself belongs to
//! [`folder_compare`](crate::application::folder_compare); this dialog only builds a
//! [`CompareCriteria`].

use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::application::folder_compare::CompareCriteria;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

// Layout constants (relative to 96 DPI)
/// Wide enough for the longest check box caption of every catalog (#2988); pinned by
/// `folder_compare_text_fits_every_catalog`.
const DIALOG_CLIENT_WIDTH: i32 = 460;
const MARGIN_LEFT: i32 = 20;
const MARGIN_RIGHT: i32 = 12; // Right margin of the buttons (same value as dialog_helper)
const CONTENT_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_LEFT - MARGIN_RIGHT;
const LABEL_Y: i32 = 16;
const LABEL_HEIGHT: i32 = 20;
const ROW0_Y: i32 = LABEL_Y + LABEL_HEIGHT + 14;
const ROW_HEIGHT: i32 = 22;
const ROW_SPACING: i32 = 26;
const BUTTON_AREA_TOP: i32 = ROW0_Y + ROW_SPACING * (ROW_COUNT as i32 - 1) + ROW_HEIGHT + 16;
const BUTTON_AREA_TOP_MARGIN: i32 = 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const BUTTON_WIDTH: i32 = 96;
const BUTTON_HEIGHT: i32 = 30;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

/// The row order matches the field order of [`CompareCriteria`] (missing / newer / different size
/// / also in the other pane / same name and size / identical contents, #1349).
const ROW_COUNT: usize = 6;
const CHK_IDS: [i32; ROW_COUNT] = [101, 102, 103, 104, 105, 106];
const LABEL_ID: i32 = 100;

type RowLabel = fn() -> String;
type CriteriaGetter = fn(&CompareCriteria) -> bool;
type CriteriaSetter = fn(&mut CompareCriteria, bool);

/// The label and the condition accessors of each row. The order is the same as [`CHK_IDS`] (the
/// display order of the check boxes).
///
/// **Keep the label and the accessors in the same element.** With separate tables, reordering
/// either one still type-checks, and a mix-up such as the "Files with the same name and size" check
/// box selecting "Files with identical contents (reads files)" appears silently. `chk_label` /
/// `initial_for` / `read_criteria` only look this table up.
const ROWS: [(RowLabel, CriteriaGetter, CriteriaSetter); ROW_COUNT] = [
    (
        || crate::fl!("dialog-compare-missing"),
        |c| c.missing,
        |c, v| c.missing = v,
    ),
    (
        || crate::fl!("dialog-compare-newer"),
        |c| c.newer,
        |c, v| c.newer = v,
    ),
    (
        || crate::fl!("dialog-compare-size-differs"),
        |c| c.size_differs,
        |c, v| c.size_differs = v,
    ),
    (
        || crate::fl!("dialog-compare-exists"),
        |c| c.exists,
        |c, v| c.exists = v,
    ),
    (
        || crate::fl!("dialog-compare-same-name-size"),
        |c| c.same_name_size,
        |c, v| c.same_name_size = v,
    ),
    (
        || crate::fl!("dialog-compare-content-equal"),
        |c| c.content_equal,
        |c, v| c.content_equal = v,
    ),
];

/// `SS_PATHELLIPSIS`. A STATIC style that abbreviates a long path in the middle and keeps its end
/// (the part that makes it easy to tell which folder it is). The windows crate does not expose the
/// constant, so the real value is held here.
const SS_PATHELLIPSIS: u32 = 0x0000_8000;

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

fn row_y(idx: usize) -> i32 {
    ROW0_Y + ROW_SPACING * idx as i32
}

fn chk_label(idx: usize) -> String {
    ROWS[idx].0()
}

/// Takes out the initial value of the condition that corresponds to a row index.
fn initial_for(criteria: CompareCriteria, idx: usize) -> bool {
    ROWS[idx].1(&criteria)
}

fn is_checked(hwnd: HWND) -> bool {
    unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None).0 != 0 }
}

fn set_checked(hwnd: HWND, checked: bool) {
    let v = if checked { 1 } else { 0 };
    unsafe {
        SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(v)), Some(LPARAM(0)));
    }
}

struct DialogState {
    chk: [HWND; ROW_COUNT],
    /// The path of the opposite pane (only shown in the heading).
    other_path: String,
    initial: CompareCriteria,
    result: Option<CompareCriteria>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(&self, window: HWND) -> anyhow::Result<()> {
        let dpi = self.dpi;

        // Heading: shows which folder is compared against. A long path is abbreviated in the
        // middle by SS_PATHELLIPSIS, keeping its end (i.e. the part that makes it easy to tell
        // which folder it is).
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!(
                "dialog-compare-other-pane",
                path = self.other_path.clone()
            ))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(SS_PATHELLIPSIS))
            .rect(MARGIN_LEFT, LABEL_Y, CONTENT_WIDTH, LABEL_HEIGHT)
            .id(LABEL_ID)
            .build()?;

        for (idx, &chk_id) in CHK_IDS.iter().enumerate() {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&chk_label(idx))
                .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32))
                .rect(MARGIN_LEFT, row_y(idx), CONTENT_WIDTH, ROW_HEIGHT)
                .id(chk_id)
                .build()?;
        }

        // OK/Cancel buttons (right-aligned).
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        DialogHelper::create_ok_cancel_buttons(
            window,
            btn_xs[0],
            s(BUTTON_Y, dpi),
            btn_xs[1],
            s(BUTTON_Y, dpi),
            self.h_font,
            dpi,
        )?;

        let mut ids = vec![LABEL_ID];
        ids.extend_from_slice(&CHK_IDS);
        DialogHelper::apply_font_to_controls(window, &ids, self.h_font);
        Ok(())
    }

    /// Reads the criteria from the current check states.
    fn read_criteria(&self) -> CompareCriteria {
        let mut criteria = CompareCriteria {
            missing: false,
            newer: false,
            size_differs: false,
            exists: false,
            same_name_size: false,
            content_equal: false,
        };
        for (idx, &(_, _, set)) in ROWS.iter().enumerate() {
            set(&mut criteria, is_checked(self.chk[idx]));
        }
        criteria
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = self.create_controls(window) {
            log::error!("{}", e);
            return LRESULT(-1);
        }
        for (idx, &chk_id) in CHK_IDS.iter().enumerate() {
            if let Ok(chk) = unsafe { GetDlgItem(Some(window), chk_id) } {
                self.chk[idx] = chk;
            }
            set_checked(self.chk[idx], initial_for(self.initial, idx));
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        use crate::presentation::constants::id as const_id;

        if id == const_id::ID_OK {
            self.result = Some(self.read_criteria());
            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            self.result = None;
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        self.dpi = new_dpi;
        let dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            let mut ids = vec![LABEL_ID];
            ids.extend_from_slice(&CHK_IDS);
            ids.push(const_id::ID_OK);
            ids.push(const_id::ID_CANCEL);
            DialogHelper::apply_font_to_controls(window, &ids, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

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

            let mut placements = vec![(LABEL_ID, LABEL_Y, LABEL_HEIGHT, CONTENT_WIDTH)];
            for (idx, &chk_id) in CHK_IDS.iter().enumerate() {
                placements.push((chk_id, row_y(idx), ROW_HEIGHT, CONTENT_WIDTH));
            }
            for (ctrl_id, y, h, w) in placements {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(MARGIN_LEFT, dpi),
                        s(y, dpi),
                        s(w, dpi),
                        s(h, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }

            let btn_xs =
                DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
            for (btn_id, x) in [
                (const_id::ID_OK, btn_xs[0]),
                (const_id::ID_CANCEL, btn_xs[1]),
            ] {
                if let Ok(ctrl) = GetDlgItem(Some(window), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, dpi),
                        s(BUTTON_WIDTH, dpi),
                        s(BUTTON_HEIGHT, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

pub struct FolderCompareDialog {
    parent: HWND,
}

impl FolderCompareDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Shows the dialog that selects the comparison criteria (#861).
    ///
    /// `other_path` is the display path of the comparison counterpart (the opposite pane), and
    /// `initial` is the initial value of the check boxes (the caller passes the criteria chosen
    /// last time). The return value is the [`CompareCriteria`] chosen on OK, or `None` on cancel.
    pub fn show(
        &self,
        other_path: &str,
        initial: CompareCriteria,
        h_font: HFONT,
    ) -> anyhow::Result<Option<CompareCriteria>> {
        let class_name = w!("NextFilerFolderCompareDialog");
        let title_str = crate::fl!("dialog-compare-title");

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            chk: [HWND(std::ptr::null_mut()); ROW_COUNT],
            other_path: other_path.to_string(),
            initial,
            result: None,
            h_font,
            owned_font: None,
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title_str,
                width: s(DIALOG_CLIENT_WIDTH, dpi),
                height: s(DIALOG_CLIENT_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        let result = state.borrow().result;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::dialogs::layout_constants::{
        assert_button_fits_in_every_catalog, assert_check_fits_in_every_catalog,
    };

    /// Every check box caption fits the row, in every catalog (#2988). The "exists" caption of de
    /// ran past the old width.
    #[test]
    fn folder_compare_text_fits_every_catalog() {
        for key in [
            "dialog-compare-missing",
            "dialog-compare-newer",
            "dialog-compare-size-differs",
            "dialog-compare-exists",
            "dialog-compare-same-name-size",
            "dialog-compare-content-equal",
        ] {
            assert_check_fits_in_every_catalog(key, CONTENT_WIDTH);
        }
        assert_button_fits_in_every_catalog("common-ok", BUTTON_WIDTH);
        assert_button_fits_in_every_catalog("common-cancel", BUTTON_WIDTH);
    }
}
