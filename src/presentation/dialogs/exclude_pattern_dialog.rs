//! The exclude-pattern input dialog of copy / move excluding (#1406).
//!
//! It is opened from the `copy-excluding` / `move-excluding` entry points. The input is several
//! patterns separated by `;`, and
//! [`ExcludePatterns`](crate::domain::exclude_patterns::ExcludePatterns) parses it — this module
//! only hands the raw string over; parsing and saving the history are the caller's job
//! (`FileOperationController::handle_transfer_excluding`).
//!
//! The edit part is an **editable COMBOBOX** (`CBS_DROPDOWN`). The drop-down lists the past input
//! history from the top, and the user can either pick a candidate or type a new one — for the same
//! reason as the named preset field of batch rename (`batch_rename_dialog.rs`), the field to pick
//! from and the field to type into are not separated.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CB_ADDSTRING, CBS_AUTOHSCROLL, CBS_DROPDOWN, GetDlgItem, GetWindowTextLengthW, GetWindowTextW,
    SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;
use std::cell::RefCell;
use std::rc::Rc;

const ID_HINT: i32 = 101;
const ID_LABEL: i32 = 102;
const ID_COMBO: i32 = 103;

/// BS_DEFPUSHBUTTON: the default button, fired by Enter.
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);

// Layout constants (based on 96 DPI).
const DIALOG_WIDTH: i32 = 490;
const MARGIN_X: i32 = 16;
const HINT_Y: i32 = 16;
/// Room for three lines is reserved for the description that shows the example and the format
/// (a STATIC wraps by default; #967). ja fits in 2 lines, but a line is about 20px high, and at
/// 34px the bottom of the second line was cut off (measured on a real machine at 144/96 DPI). en
/// is longer than ja and takes 3 lines.
const HINT_H: i32 = 64;
const ROW_GAP: i32 = 12;
/// A width in which the label fits on one line in every catalog. At 88px the last character of the
/// ja label `除外するパターン` was cut off, and `Muster ausschließen` (de) wrapped at 120px (#2988);
/// pinned by `exclude_pattern_label_fits_every_catalog`. The dialog is wider by the same amount, so
/// the combo keeps its width.
const LABEL_W: i32 = 150;
const LABEL_GAP: i32 = 8;
/// The apparent height while closed. The font decides the actual height (the COMBOBOX convention).
const COMBO_CLOSED_H: i32 = 24;
/// The height of a COMBOBOX is interpreted as **the height when the drop-down is open** (the same
/// as `batch_rename_dialog` / `file_operation_dialog`). Enough to show a few history entries.
const COMBO_DROP_H: i32 = COMBO_CLOSED_H + 18 * 6;
const COMBO_Y: i32 = HINT_Y + HINT_H + ROW_GAP;
const BUTTON_AREA_TOP: i32 = COMBO_Y + COMBO_CLOSED_H + ROW_GAP;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

struct DialogState {
    /// The description (hint).
    hint: String,
    /// The past input history. The newest is first (already ordered by the caller).
    history: Vec<String>,
    /// The initial value of the edit part.
    initial: String,
    /// The input confirmed with OK. It stays `None` on Cancel or close.
    result: Option<String>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn combo_text(window: HWND) -> String {
        unsafe {
            let Ok(combo) = GetDlgItem(Some(window), ID_COMBO) else {
                return String::new();
            };
            let len = GetWindowTextLengthW(combo);
            if len <= 0 {
                return String::new();
            }
            let mut buffer = vec![0u16; (len + 1) as usize];
            let read = GetWindowTextW(combo, &mut buffer);
            String::from_utf16_lossy(&buffer[..read as usize])
        }
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        let dpi = self.dpi;

        let content_w = DIALOG_WIDTH - MARGIN_X * 2;
        let _ = ControlBuilder::new(window, dpi)
            .text(&self.hint)
            .rect(MARGIN_X, HINT_Y, content_w, HINT_H)
            .id(ID_HINT)
            .build();

        let _ = ControlBuilder::new(window, dpi)
            .text(&crate::fl!("dialog-exclude-label"))
            .rect(MARGIN_X, COMBO_Y + 4, LABEL_W, COMBO_CLOSED_H)
            .id(ID_LABEL)
            .build();

        let combo_x = MARGIN_X + LABEL_W + LABEL_GAP;
        let combo = ControlBuilder::new(window, dpi)
            .class(w!("COMBOBOX"))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WS_VSCROLL
                    | WINDOW_STYLE(CBS_DROPDOWN as u32)
                    | WINDOW_STYLE(CBS_AUTOHSCROLL as u32),
            )
            .rect(
                combo_x,
                COMBO_Y,
                DIALOG_WIDTH - MARGIN_X - combo_x,
                COMBO_DROP_H,
            )
            .id(ID_COMBO)
            .build();

        let buttons = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        for (index, (id, text, style)) in [
            (
                ID_OK,
                crate::fl!("common-ok"),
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
            let _ = if index == 0 {
                builder.build()
            } else {
                builder.group_member(GroupMember::Button).build()
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_HINT, ID_LABEL, ID_COMBO, ID_OK, ID_CANCEL],
            self.h_font,
        );

        if let Ok(combo) = combo {
            unsafe {
                for item in &self.history {
                    let wide: Vec<u16> = item.encode_utf16().chain(std::iter::once(0)).collect();
                    let _ = SendMessageW(
                        combo,
                        CB_ADDSTRING,
                        Some(WPARAM(0)),
                        Some(LPARAM(wide.as_ptr() as isize)),
                    );
                }
                let wide: Vec<u16> = self
                    .initial
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let _ = SetWindowTextW(combo, PCWSTR(wide.as_ptr()));
                let _ = SetFocus(Some(combo));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        // The combo's notifications (CBN_*) arrive with `id` still `ID_COMBO`. Only the OK /
        // Cancel ids are looked at here, so a combo notification alone does not close the dialog
        // (a lesson from #2240, which exposed an existing dialog that closed without checking the
        // id).
        match id {
            ID_OK => {
                self.result = Some(Self::combo_text(window));
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        // Cleanup of the font created by the DPI change (`on_dpi_changed`). `show` deletes only the
        // first font, so unless it is deleted here one leaks each time the window crosses monitors.
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;

        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_HINT, ID_LABEL, ID_COMBO, ID_OK, ID_CANCEL],
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
            self.h_font = new_font;
        }

        let scale = |v: i32| s(v, new_dpi);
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

            let content_w = DIALOG_WIDTH - MARGIN_X * 2;
            let combo_x = MARGIN_X + LABEL_W + LABEL_GAP;
            let buttons = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, new_dpi);
            let places: [(i32, (i32, i32, i32, i32)); 5] = [
                (ID_HINT, (MARGIN_X, HINT_Y, content_w, HINT_H)),
                (ID_LABEL, (MARGIN_X, COMBO_Y + 4, LABEL_W, COMBO_CLOSED_H)),
                (
                    ID_COMBO,
                    (
                        combo_x,
                        COMBO_Y,
                        DIALOG_WIDTH - MARGIN_X - combo_x,
                        COMBO_DROP_H,
                    ),
                ),
                (ID_OK, (0, BUTTON_Y, BUTTON_WIDTH, BUTTON_HEIGHT)),
                (ID_CANCEL, (0, BUTTON_Y, BUTTON_WIDTH, BUTTON_HEIGHT)),
            ];
            for (index, (id, (x, y, w, h))) in places.into_iter().enumerate() {
                let Ok(ctrl) = GetDlgItem(Some(window), id) else {
                    continue;
                };
                let x = if id == ID_OK || id == ID_CANCEL {
                    buttons[index - 3]
                } else {
                    scale(x)
                };
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x,
                    scale(y),
                    scale(w),
                    scale(h),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }
}

pub struct ExcludePatternDialog {
    parent: HWND,
}

impl ExcludePatternDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Asks for the exclude patterns. `None` is an abort (Cancel or close).
    ///
    /// `is_move` selects the title. `initial` is the initial value of the edit part (the head of
    /// the history, or an empty string if there is none; the caller decides). `history` is the
    /// past input listed in the drop-down.
    pub fn show(
        &self,
        is_move: bool,
        initial: &str,
        history: &[String],
        h_font: HFONT,
    ) -> Option<String> {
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
            hint: crate::fl!("dialog-exclude-hint"),
            history: history.to_vec(),
            initial: initial.to_string(),
            result: None,
            h_font: effective_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = if is_move {
            crate::fl!("dialog-exclude-title-move")
        } else {
            crate::fl!("dialog-exclude-title-copy")
        };
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerExcludePatternDialog"),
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
    use crate::presentation::dialogs::layout_constants::assert_label_fits_in_every_catalog;

    /// The caption of the pattern field stays on one line in every catalog (#2988). It is drawn in
    /// a box one row high, so a second line is cut off.
    #[test]
    fn exclude_pattern_label_fits_every_catalog() {
        assert_label_fits_in_every_catalog("dialog-exclude-label", LABEL_W, COMBO_CLOSED_H);
    }
}
