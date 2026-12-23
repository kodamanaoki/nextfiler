use crate::application::job_manager::JobId;
use crate::domain::file_system::ProgressInfo;
use crate::domain::finish_action::FinishAction;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, MARGIN_RIGHT, scale_to_dpi,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{
    BASE_DPI, BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH,
};
use crate::presentation::dialogs::service::ProgressDialog;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::Controls::{PBM_SETPOS, PBM_SETRANGE32};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, SW_SHOW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowPos,
    SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

// Layout constants (based on 96 DPI)
const DIALOG_MARGIN_X: i32 = 12;
const OPERATION_LABEL_Y: i32 = 15;
const OPERATION_LABEL_H: i32 = 20;
const LABEL_TO_CONTENT_MARGIN: i32 = 8;
const LAYOUT_SHIFT: i32 = OPERATION_LABEL_H + LABEL_TO_CONTENT_MARGIN;
const ITEM_TEXT_Y: i32 = OPERATION_LABEL_Y + LAYOUT_SHIFT; // 43
const ITEM_TEXT_H: i32 = 20;
const PROGRESS_BAR_H: i32 = 20;
/// The row that shows the transfer speed and remaining time (#904). While there is no value, only
/// the height is reserved with an empty string.
const RATE_TEXT_H: i32 = 20;
const CANCEL_BUTTON_ID: i32 = 2; // IDCANCEL
/// The offset of one step of the cascade display (based on 96 DPI, #2021).
///
/// One progress dialog appears per job (the verification, duplicate search, etc. of the Concurrent
/// lane run at the same time as an Exclusive copy). `DialogHelper::register_and_create_window`
/// **always places the window at the center of the parent**, so left as it is the second one would
/// lie exactly over the first and hide what is below. The window at step `slot` is shifted down
/// and to the right by this value × `slot`. The step is decided by the caller
/// (`FileOperationController`) as "the smallest step not used by an open window", so a third
/// window opened after the one opened earlier has closed goes back to the vacated step.
const CASCADE_STEP: i32 = 24;
/// The control id of the row for speed and remaining time (100/101/102/103 are the existing
/// labels and bars).
const RATE_TEXT_ID: i32 = 104;
/// The "When done:" label and combo box (#1460). They are placed in a separate row outside the
/// button band (see the note on the layout constants below).
const FINISH_LABEL_ID: i32 = 105;
const FINISH_COMBO_ID: i32 = 106;
/// Wide enough for the longest caption of every catalog on one line (#2988); pinned by
/// `file_progress_text_fits_every_catalog`.
const FINISH_LABEL_W: i32 = 130;
const FINISH_COMBO_W: i32 = 164;
/// The height including the dropdown of the combo box (at most 4 items).
const FINISH_COMBO_DROP_H: i32 = 160;
/// The height of the "When done" row (a height that fits the selection field of the combo box).
const FINISH_ROW_H: i32 = 24;
/// The offset for aligning the text of the label with the text of the combo box within the row.
const FINISH_LABEL_DY: i32 = 4;

// Layout constants of the single-file dialog (no file-count bar, based on 96 DPI)
// Gaps: op_label→item_text=8px, item_text→bar=8px, bar→rate=8px, rate→finish=8px,
// finish→separator=12px, separator→button=12px
//
// The "When done" row (#1460) is placed **outside the button band**. The band is painted with
// `button_area_bg`, but the background of a STATIC becomes the window's background
// (`static_bg_brush`) via `WM_CTLCOLORSTATIC`, and the two colors are different things (the test
// of `dialog_theme` states this with `assert_ne!`). Placed inside the band, only the rectangle of
// the label would float as a box of a different color.
const SINGLE_FILE_BYTES_BAR_Y: i32 = 71; // ITEM_TEXT_Y(43) + ITEM_TEXT_H(20) + 8
const SINGLE_FILE_RATE_Y: i32 = 99; // SINGLE_FILE_BYTES_BAR_Y(71) + PROGRESS_BAR_H(20) + 8
const SINGLE_FILE_FINISH_Y: i32 = 127; // SINGLE_FILE_RATE_Y(99) + RATE_TEXT_H(20) + 8
const SINGLE_FILE_CANCEL_Y: i32 = 175; // SINGLE_FILE_FINISH_Y(127) + FINISH_ROW_H(24) + 12 + 12
const SINGLE_FILE_DIALOG_HEIGHT: i32 = 217; // SINGLE_FILE_CANCEL_Y(175) + CANCEL_BUTTON_H(30) + 12

// Layout constants of the multi-file dialog (file-count bar + byte bar, based on 96 DPI)
const MULTI_FILE_COUNT_BAR_Y: i32 = 71; // ITEM_TEXT_Y(43) + ITEM_TEXT_H(20) + 8
const MULTI_FILE_BYTES_BAR_Y: i32 = 99; // MULTI_FILE_COUNT_BAR_Y(71) + PROGRESS_BAR_H(20) + 8
const MULTI_FILE_RATE_Y: i32 = 127; // MULTI_FILE_BYTES_BAR_Y(99) + PROGRESS_BAR_H(20) + 8
const MULTI_FILE_FINISH_Y: i32 = 155; // MULTI_FILE_RATE_Y(127) + RATE_TEXT_H(20) + 8
const MULTI_FILE_CANCEL_Y: i32 = 203; // MULTI_FILE_FINISH_Y(155) + FINISH_ROW_H(24) + 12 + 12
const MULTI_FILE_DIALOG_HEIGHT: i32 = 245; // MULTI_FILE_CANCEL_Y(203) + CANCEL_BUTTON_H(30) + 12

// ── Common helpers ───────────────────────────────────────────────────────────

fn create_operation_label(window: HWND, text: &str, dpi: u32) -> HWND {
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .text(text)
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(OPERATION_LABEL_Y, dpi),
            control_width,
            scale_to_dpi(OPERATION_LABEL_H, dpi),
        )
        .id(100)
        .build()
        .unwrap_or_default()
}

fn create_item_text(window: HWND, dpi: u32) -> HWND {
    let ss_pathellipsis = 0x00008000u32;
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ss_pathellipsis))
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(ITEM_TEXT_Y, dpi),
            control_width,
            scale_to_dpi(ITEM_TEXT_H, dpi),
        )
        .id(101)
        .build()
        .unwrap_or_default()
}

/// Creates the row for the transfer speed and remaining time (#904). It is left as an empty string
/// until a value appears (changing the height later would move even the button positions, so the
/// space is reserved from the start).
fn create_rate_text(window: HWND, y_base: i32, dpi: u32) -> HWND {
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(y_base, dpi),
            control_width,
            scale_to_dpi(RATE_TEXT_H, dpi),
        )
        .id(RATE_TEXT_ID)
        .build()
        .unwrap_or_default()
}

fn create_progress_bar_control(window: HWND, id: i32, y_base: i32, dpi: u32) -> HWND {
    let control_width = scale_to_dpi(DIALOG_WIDTH, dpi)
        - scale_to_dpi(DIALOG_MARGIN_X, dpi)
        - scale_to_dpi(MARGIN_RIGHT, dpi);
    ControlBuilder::new(window, dpi)
        .class(w!("msctls_progress32"))
        .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(1)) // PBS_SMOOTH
        .rect_raw(
            scale_to_dpi(DIALOG_MARGIN_X, dpi),
            scale_to_dpi(y_base, dpi),
            control_width,
            scale_to_dpi(PROGRESS_BAR_H, dpi),
        )
        .id(id)
        .build()
        .unwrap_or_default()
}

fn create_cancel_button(window: HWND, y_base: i32, dpi: u32) -> HWND {
    let x = DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];
    ControlBuilder::new(window, dpi)
        .class(w!("BUTTON"))
        .text(&crate::fl!("common-cancel"))
        .style(WS_CHILD | WS_VISIBLE)
        .rect_raw(
            x,
            scale_to_dpi(y_base, dpi),
            scale_to_dpi(BUTTON_WIDTH, dpi),
            scale_to_dpi(BUTTON_HEIGHT, dpi),
        )
        .id(CANCEL_BUTTON_ID)
        .build()
        .unwrap_or_default()
}

/// Where the "When done" label and combo box go (`(id, x, y, w, h)`). Both creation and a DPI
/// change take it from here.
fn finish_action_layout(row_y: i32, dpi: u32) -> [(i32, i32, i32, i32, i32); 2] {
    let mx = scale_to_dpi(DIALOG_MARGIN_X, dpi);
    [
        (
            FINISH_LABEL_ID,
            mx,
            scale_to_dpi(row_y + FINISH_LABEL_DY, dpi),
            scale_to_dpi(FINISH_LABEL_W, dpi),
            // Stops at the bottom edge of the row (does not stick out into the band).
            scale_to_dpi(FINISH_ROW_H - FINISH_LABEL_DY, dpi),
        ),
        (
            FINISH_COMBO_ID,
            mx + scale_to_dpi(FINISH_LABEL_W + 4, dpi),
            scale_to_dpi(row_y, dpi),
            scale_to_dpi(FINISH_COMBO_W, dpi),
            scale_to_dpi(FINISH_COMBO_DROP_H, dpi),
        ),
    ]
}

/// Creates the "When done" label and combo box, and registers the combo box in the ledger as one
/// that reflects the reservation (#1460).
///
/// The reservation is **one per process**, not per dialog — changing it in any dialog is reflected
/// in all of them (`finish_action::set_reservation`).
fn create_finish_action_controls(window: HWND, row_y: i32, dpi: u32) {
    use crate::presentation::windows::finish_action;
    use windows::Win32::UI::WindowsAndMessaging::{CBS_DROPDOWNLIST, WS_VSCROLL};

    let [label, combo] = finish_action_layout(row_y, dpi);
    let _ = ControlBuilder::new(window, dpi)
        .text(&crate::fl!("finish-action-label"))
        .rect_raw(label.1, label.2, label.3, label.4)
        .id(label.0)
        .build();
    let Ok(combo) = ControlBuilder::new(window, dpi)
        .class(w!("COMBOBOX"))
        .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32))
        .rect_raw(combo.1, combo.2, combo.3, combo.4)
        .id(combo.0)
        .build()
    else {
        return;
    };
    finish_action::fill_combo(
        combo,
        crate::presentation::dialogs::finish_action_countdown_dialog::action_label,
    );
    finish_action::register_combo(combo);
}

/// When the DPI changes, re-places the "When done" label and combo box.
fn place_finish_action_controls(window: HWND, row_y: i32, dpi: u32) {
    use windows::Win32::UI::WindowsAndMessaging::GetDlgItem;
    for (ctrl_id, x, y, w, h) in finish_action_layout(row_y, dpi) {
        // SAFETY: Only re-places child controls of our own.
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetWindowPos(ctrl, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }
}

/// Rewrites the reservation when the selection of the combo box changes (`CBN_SELCHANGE`).
///
/// In a process where a window was closed while still processing (there are orphans), the
/// reservation does not fire, so instead of **letting the user choose and then silently doing
/// nothing**, it returns the selection to "Do nothing" and reports it in `parent` (the main
/// window).
fn handle_finish_action_command(window: HWND, parent: HWND, id: i32, code: u32) {
    use crate::presentation::windows::finish_action;
    use windows::Win32::UI::WindowsAndMessaging::{CBN_SELCHANGE, GetDlgItem};

    if id != FINISH_COMBO_ID || code != CBN_SELCHANGE {
        return;
    }
    // SAFETY: A child control of our own.
    let Ok(combo) = (unsafe { GetDlgItem(Some(window), FINISH_COMBO_ID) }) else {
        return;
    };
    let Some(action) = finish_action::combo_selection(combo) else {
        return;
    };
    if action.is_reserved() && finish_action::has_orphans() {
        finish_action::set_reservation(FinishAction::None);
        post_app_message(
            parent,
            AppMessage::FinishActionNotice {
                message: crate::fl!("finish-action-unavailable"),
            },
        );
        return;
    }
    finish_action::set_reservation(action);
}

/// Removes the registration of the combo box before the window is destroyed.
fn unregister_finish_action_combo(window: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::GetDlgItem;
    // SAFETY: At the time of `WM_DESTROY` the children are still alive.
    if let Ok(combo) = unsafe { GetDlgItem(Some(window), FINISH_COMBO_ID) } {
        crate::presentation::windows::finish_action::unregister_combo(combo);
    }
}

/// Shifts the window down and to the right by `slot` steps ([`CASCADE_STEP`]). `slot == 0` stays at
/// the center of the parent and is not touched.
///
/// It is called right after `show()`, while the window is still hidden (before `reveal()`), so
/// moving it does not flicker.
fn cascade(window: HWND, slot: usize, dpi: u32) {
    if slot == 0 {
        return;
    }
    let offset = scale_to_dpi(CASCADE_STEP, dpi) * slot as i32;
    let mut rect = windows::Win32::Foundation::RECT::default();
    unsafe {
        if GetWindowRect(window, &mut rect).is_err() {
            return;
        }
        let _ = SetWindowPos(
            window,
            None,
            rect.left + offset,
            rect.top + offset,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Posts the cancellation of the transfer to the parent and replaces the item text with
/// "Canceling...".
///
/// **There are two entry points by which the user reaches the cancel** — the "Cancel" button
/// (`on_command`) and the X of the title bar / Alt+F4 (`WM_CLOSE` → `on_close`, #2037) — and both
/// fall here. The window is not closed here. The only thing that closes it is
/// `close_progress_dialog` → [`close`] on receiving the completion notification, and whether the
/// cancel took effect can be seen from the "Canceling..." window remaining until that
/// notification arrives.
///
/// [`close`]: MultiFileProgressDialog::close
fn handle_cancel_click(item_text: HWND, parent: HWND, job_id: JobId) {
    post_app_message(parent, AppMessage::FileOpCancel { job_id });
    unsafe {
        let text = crate::fl!("progress-dialog-cancelling");
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = SetWindowTextW(item_text, PCWSTR(wide.as_ptr()));
    }
}

fn update_bytes_bar(bar: HWND, info: &ProgressInfo) {
    if bar.0.is_null() {
        return;
    }
    let (range, pos) = if let Some(pos) =
        (info.processed_bytes.min(info.total_bytes) * 1000).checked_div(info.total_bytes)
    {
        (1000usize, pos as usize)
    } else {
        (0, 0)
    };
    unsafe {
        let _ = SendMessageW(
            bar,
            PBM_SETRANGE32,
            Some(WPARAM(0)),
            Some(LPARAM(range as isize)),
        );
        let _ = SendMessageW(bar, PBM_SETPOS, Some(WPARAM(pos)), None);
    }
}

fn update_count_bar(bar: HWND, info: &ProgressInfo) {
    if bar.0.is_null() {
        return;
    }
    unsafe {
        let _ = SendMessageW(
            bar,
            PBM_SETRANGE32,
            Some(WPARAM(0)),
            Some(LPARAM(info.total_items as isize)),
        );
        let _ = SendMessageW(bar, PBM_SETPOS, Some(WPARAM(info.processed_items)), None);
    }
}

fn set_item_text(item_text: HWND, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(item_text, PCWSTR(wide.as_ptr()));
    }
}

/// When creating the window fails, returns the share of the `Rc` handed to the window **only when
/// necessary** (#2036).
///
/// **It must not be reclaimed unconditionally.** There are two kinds of creation failure, and
/// where the share went is opposite:
///
/// - **A failure before reaching `WM_CREATE`** (a failure of the class registration or of
///   `CreateWindowExW` itself) — [`dialog_wnd_proc`] has never run, so unless it is returned here
///   the share leaks.
/// - **A failure where `on_create` returned `-1`** — Win32 then destroys the window and returns
///   `CreateWindowExW` as failed. That destruction runs `WM_DESTROY`, and the non-modal route
///   **has already done `Rc::from_raw`** (the doc of [`DialogHandler::is_modal`]). Returning it
///   once more would be a double free (the shape `job_list_dialog` actually stepped on in
///   PR#2035).
///
/// The two are told apart only by `destroyed` — whether `WM_DESTROY` ran. The `Rc::downgrade`
/// watcher of `job_list_dialog` **cannot be used here**: here the dialog's object side also holds a
/// strong reference, so `strong_count > 0` is always true and it is dead as a discriminator.
///
/// At present this second route is not reached (neither `on_create` returns `-1`, and a failure to
/// create a control is swallowed by `unwrap_or_default()`). It becomes reachable when error
/// handling is added there, and the current shape is so that nothing breaks then.
fn reclaim_window_share<T>(destroyed: bool, state_ptr: *const RefCell<T>) {
    if destroyed {
        return;
    }
    // SAFETY: `WM_DESTROY` has not run, i.e. nobody has reclaimed the share handed to the window.
    unsafe {
        let _ = Rc::from_raw(state_ptr);
    }
}

/// A copy of the controls' `HWND`s that is handed out only while the window is alive (#2036).
///
/// **It exists to close the borrow here.** If a `Ref` to the state were returned as it is,
/// `SetWindowTextW` and `SendMessageW` — both of which reach the child control **synchronously** —
/// would be called across the borrow. If [`dialog_wnd_proc`] then tried to process a message coming
/// back to the parent during that, `try_borrow_mut()` would fail and it would silently fall to
/// `DefWindowProcW`.
///
/// `count_bar` is the file-count bar, which does not exist in the single-file dialog (always null;
/// that side does not read it).
#[derive(Clone, Copy)]
struct LiveHandles {
    window: HWND,
    count_bar: HWND,
    bytes_bar: HWND,
    item_text: HWND,
    operation_label: HWND,
    rate_text: HWND,
    canceling: bool,
}

impl LiveHandles {
    /// Shows the name of the current item, unless the user has canceled: a report that was queued
    /// before the job learned of it must not replace "Canceling..." (#3484).
    fn show_item(&self, info: &ProgressInfo) {
        if !self.canceling {
            set_item_text(self.item_text, &info.current_item_name);
        }
    }
}

// ── Single-file dialog ───────────────────────────────────────────────────────

struct SingleFileDialogState {
    window: HWND,
    bytes_progress_bar: HWND,
    item_text: HWND,
    operation_label: HWND,
    rate_text: HWND,
    _cancel_button: HWND,
    parent: HWND,
    job_id: JobId,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    operation: String,
    dpi: u32,
    /// Whether the window has received `WM_DESTROY`. **This is the only place that expresses "the
    /// window is gone"** (#2036).
    ///
    /// Only the window itself knows its death. A raw pointer does not become null when destroyed,
    /// so no number of `is_null()` checks reveals the death of the window, and the guard is passed
    /// through.
    destroyed: bool,
    /// Whether the user canceled in this dialog, for [`LiveHandles::show_item`].
    canceling: bool,
}

impl DialogHandler for SingleFileDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let dpi = self.dpi;

        self.operation_label = create_operation_label(window, &self.operation, dpi);
        self.item_text = create_item_text(window, dpi);
        self.bytes_progress_bar =
            create_progress_bar_control(window, 103, SINGLE_FILE_BYTES_BAR_Y, dpi);
        self.rate_text = create_rate_text(window, SINGLE_FILE_RATE_Y, dpi);
        self._cancel_button = create_cancel_button(window, SINGLE_FILE_CANCEL_Y, dpi);
        create_finish_action_controls(window, SINGLE_FILE_FINISH_Y, dpi);

        DialogHelper::apply_font_to_controls(
            window,
            &[
                100,
                101,
                103,
                RATE_TEXT_ID,
                CANCEL_BUTTON_ID,
                FINISH_LABEL_ID,
                FINISH_COMBO_ID,
            ],
            self.h_font,
        );
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        if id == CANCEL_BUTTON_ID {
            self.canceling = true;
            handle_cancel_click(self.item_text, self.parent, self.job_id);
        }
        handle_finish_action_command(window, self.parent, id, code);
        LRESULT(0)
    }

    /// The X of the title bar / Alt+F4 gets the same meaning as the "Cancel" button (#2037).
    ///
    /// The default `on_close` only destroyed the window while the transfer kept running, and
    /// **for a window of the same shape the meaning was the opposite of Explorer** (the Issue has a
    /// measurement of a 23GB copy that ran to completion unseen). Here it only posts the cancel and
    /// **does not destroy the window** — what destroys it is [`close`], which comes from the
    /// completion notification and does not go through `WM_CLOSE` (going through it would post a
    /// cancel on every completion).
    ///
    /// [`close`]: SingleFileProgressDialog::close
    fn on_close(&mut self, _window: HWND) -> LRESULT {
        self.canceling = true;
        handle_cancel_click(self.item_text, self.parent, self.job_id);
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(
            scale_to_dpi(SINGLE_FILE_CANCEL_Y, self.dpi)
                - scale_to_dpi(BUTTON_AREA_TOP_MARGIN, self.dpi),
        )
    }

    fn on_dpi_changed(
        &mut self,
        window: HWND,
        new_dpi: u32,
        suggested_rect: &windows::Win32::Foundation::RECT,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        self.dpi = new_dpi;

        // Recreate the font for the new DPI and apply it
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[
                    100,
                    101,
                    103,
                    RATE_TEXT_ID,
                    CANCEL_BUTTON_ID,
                    FINISH_LABEL_ID,
                    FINISH_COMBO_ID,
                ],
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // Move the window to the size and position Windows recommends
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
        }

        // Re-place the child controls to fit the new DPI
        let dpi = new_dpi;
        let ctrl_w = scale_to_dpi(DIALOG_WIDTH, dpi)
            - scale_to_dpi(DIALOG_MARGIN_X, dpi)
            - scale_to_dpi(MARGIN_RIGHT, dpi);
        let mx = scale_to_dpi(DIALOG_MARGIN_X, dpi);
        let x_cancel =
            DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];

        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), 100) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(OPERATION_LABEL_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(OPERATION_LABEL_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 101) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(ITEM_TEXT_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(ITEM_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 103) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(SINGLE_FILE_BYTES_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), RATE_TEXT_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(SINGLE_FILE_RATE_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(RATE_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), CANCEL_BUTTON_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    scale_to_dpi(SINGLE_FILE_CANCEL_Y, dpi),
                    scale_to_dpi(BUTTON_WIDTH, dpi),
                    scale_to_dpi(BUTTON_HEIGHT, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            place_finish_action_controls(window, SINGLE_FILE_FINISH_Y, dpi);
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        use windows::Win32::Graphics::Gdi::DeleteObject;
        unregister_finish_action_combo(window);
        // From here on, every handle of this dialog is invalid (#2036). This is the only point that
        // can tell the object side that the window died, and from then on `live()` hands out
        // nothing.
        self.destroyed = true;
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }
}

pub struct SingleFileProgressDialog {
    parent: HWND,
    job_id: JobId,
    /// The step of the cascade display ([`CASCADE_STEP`]).
    slot: usize,
    /// The state **shared** with the window (#2036).
    ///
    /// Held by a strong reference, not a raw pointer. It is non-modal, so the window releases its
    /// own share at `WM_DESTROY`, but this side's share remains, so **the allocation stays alive**
    /// — looking at it never reads freed memory. Whether the window died is held separately by
    /// [`SingleFileDialogState::destroyed`].
    ///
    /// The handle of the window also has this place (`state.window`) as its only source. If it were
    /// noted separately, there would be a second source that survives after the window is
    /// destroyed, and `ShowWindow` or `SendMessageW` could be thrown at a reused `HWND`.
    state: Option<Rc<RefCell<SingleFileDialogState>>>,
}

impl SingleFileProgressDialog {
    pub fn new(parent: HWND, job_id: JobId, slot: usize) -> Self {
        Self {
            parent,
            job_id,
            slot,
            state: None,
        }
    }

    pub fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerSingleFileProgressDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { BASE_DPI } else { d }
        };

        let state = Rc::new(RefCell::new(SingleFileDialogState {
            window: HWND::default(),
            bytes_progress_bar: HWND::default(),
            item_text: HWND::default(),
            operation_label: HWND::default(),
            rate_text: HWND::default(),
            _cancel_button: HWND::default(),
            parent: self.parent,
            job_id: self.job_id,
            h_font,
            owned_font: None,
            operation: operation.to_string(),
            dpi,
            destroyed: false,
            canceling: false,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale_to_dpi(DIALOG_WIDTH, dpi),
                height: scale_to_dpi(SINGLE_FILE_DIALOG_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<SingleFileDialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| reclaim_window_share(state.borrow().destroyed, state_ptr))
        .map(|window| cascade(window, self.slot, dpi))?;

        self.state = Some(state);
        Ok(())
    }

    /// Copies and returns the control handles only while the window is alive (#2036).
    ///
    /// **All 5 methods that touch the window go through here.** The judgment "the window is gone"
    /// is folded into this one point, so no route remains by which a handle after destruction
    /// reaches Win32. The borrow is closed here too (the doc of [`LiveHandles`]).
    fn live(&self) -> Option<LiveHandles> {
        let state = self.state.as_ref()?.borrow();
        if state.destroyed {
            return None;
        }
        Some(LiveHandles {
            window: state.window,
            // The single-file dialog has no file-count bar.
            count_bar: HWND::default(),
            bytes_bar: state.bytes_progress_bar,
            item_text: state.item_text,
            operation_label: state.operation_label,
            rate_text: state.rate_text,
            canceling: state.canceling,
        })
    }

    pub fn set_progress(&self, info: &ProgressInfo) {
        let Some(h) = self.live() else {
            return;
        };
        if h.item_text.0.is_null() {
            return;
        }
        update_bytes_bar(h.bytes_bar, info);
        h.show_item(info);
    }

    pub fn set_operation_label(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.operation_label.0.is_null() {
            return;
        }
        set_item_text(h.operation_label, text);
    }

    pub fn set_rate(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.rate_text.0.is_null() {
            return;
        }
        set_item_text(h.rate_text, text);
    }

    pub fn reveal(&self) {
        let Some(h) = self.live() else {
            return;
        };
        unsafe {
            let _ = ShowWindow(h.window, SW_SHOW);
        }
    }

    pub fn close(&mut self) {
        let Some(h) = self.live() else {
            return;
        };
        // The borrow is closed inside `live()`. `WM_DESTROY` reaches us synchronously from
        // `DestroyWindow` and borrows the state **mutably**, so holding it across would jam.
        //
        // `WM_CLOSE` is not sent (#2037). That is the entry point for the user's X / Alt+F4, and
        // `on_close` posts the cancel. This one, which closes on completion, directly does only the
        // destruction that the default `on_close` used to do.
        DialogHelper::restore_parent_and_close(h.window);
    }
}

impl ProgressDialog for SingleFileProgressDialog {
    fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, operation, h_font)
    }
    fn set_progress(&self, info: &ProgressInfo) {
        self.set_progress(info)
    }
    fn set_operation_label(&self, text: &str) {
        self.set_operation_label(text)
    }
    fn set_rate(&self, text: &str) {
        self.set_rate(text)
    }
    fn reveal(&self) {
        self.reveal()
    }
    fn close(&mut self) {
        self.close()
    }
}

// ── Multi-file dialog ────────────────────────────────────────────────────────

struct MultiFileDialogState {
    window: HWND,
    count_progress_bar: HWND,
    bytes_progress_bar: HWND,
    item_text: HWND,
    operation_label: HWND,
    rate_text: HWND,
    _cancel_button: HWND,
    parent: HWND,
    job_id: JobId,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    operation: String,
    dpi: u32,
    /// Whether the window has received `WM_DESTROY`. The meaning is the same as
    /// [`SingleFileDialogState::destroyed`].
    destroyed: bool,
    /// The same as [`SingleFileDialogState::canceling`].
    canceling: bool,
}

impl DialogHandler for MultiFileDialogState {
    fn is_modal(&self) -> bool {
        false
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;
        let dpi = self.dpi;

        self.operation_label = create_operation_label(window, &self.operation, dpi);
        self.item_text = create_item_text(window, dpi);
        self.count_progress_bar =
            create_progress_bar_control(window, 102, MULTI_FILE_COUNT_BAR_Y, dpi);
        self.bytes_progress_bar =
            create_progress_bar_control(window, 103, MULTI_FILE_BYTES_BAR_Y, dpi);
        self.rate_text = create_rate_text(window, MULTI_FILE_RATE_Y, dpi);
        self._cancel_button = create_cancel_button(window, MULTI_FILE_CANCEL_Y, dpi);
        create_finish_action_controls(window, MULTI_FILE_FINISH_Y, dpi);

        DialogHelper::apply_font_to_controls(
            window,
            &[
                100,
                101,
                102,
                103,
                RATE_TEXT_ID,
                CANCEL_BUTTON_ID,
                FINISH_LABEL_ID,
                FINISH_COMBO_ID,
            ],
            self.h_font,
        );
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, code: u32) -> LRESULT {
        if id == CANCEL_BUTTON_ID {
            self.canceling = true;
            handle_cancel_click(self.item_text, self.parent, self.job_id);
        }
        handle_finish_action_command(window, self.parent, id, code);
        LRESULT(0)
    }

    /// Gives X / Alt+F4 the same meaning as "Cancel" (for the same reason as
    /// [`SingleFileDialogState::on_close`], #2037). The window is not destroyed.
    fn on_close(&mut self, _window: HWND) -> LRESULT {
        self.canceling = true;
        handle_cancel_click(self.item_text, self.parent, self.job_id);
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(
            scale_to_dpi(MULTI_FILE_CANCEL_Y, self.dpi)
                - scale_to_dpi(BUTTON_AREA_TOP_MARGIN, self.dpi),
        )
    }

    fn on_dpi_changed(
        &mut self,
        window: HWND,
        new_dpi: u32,
        suggested_rect: &windows::Win32::Foundation::RECT,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetDlgItem, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
        };

        self.dpi = new_dpi;

        // Recreate the font for the new DPI and apply it
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[
                    100,
                    101,
                    102,
                    103,
                    RATE_TEXT_ID,
                    CANCEL_BUTTON_ID,
                    FINISH_LABEL_ID,
                    FINISH_COMBO_ID,
                ],
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // Move the window to the size and position Windows recommends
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
        }

        // Re-place the child controls to fit the new DPI
        let dpi = new_dpi;
        let ctrl_w = scale_to_dpi(DIALOG_WIDTH, dpi)
            - scale_to_dpi(DIALOG_MARGIN_X, dpi)
            - scale_to_dpi(MARGIN_RIGHT, dpi);
        let mx = scale_to_dpi(DIALOG_MARGIN_X, dpi);
        let x_cancel =
            DialogHelper::calc_right_aligned_buttons(scale_to_dpi(DIALOG_WIDTH, dpi), 1, dpi)[0];

        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), 100) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(OPERATION_LABEL_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(OPERATION_LABEL_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 101) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(ITEM_TEXT_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(ITEM_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 102) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_COUNT_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), 103) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_BYTES_BAR_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(PROGRESS_BAR_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), RATE_TEXT_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    mx,
                    scale_to_dpi(MULTI_FILE_RATE_Y, dpi),
                    ctrl_w,
                    scale_to_dpi(RATE_TEXT_H, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            if let Ok(ctrl) = GetDlgItem(Some(window), CANCEL_BUTTON_ID) {
                let _ = SetWindowPos(
                    ctrl,
                    None,
                    x_cancel,
                    scale_to_dpi(MULTI_FILE_CANCEL_Y, dpi),
                    scale_to_dpi(BUTTON_WIDTH, dpi),
                    scale_to_dpi(BUTTON_HEIGHT, dpi),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            place_finish_action_controls(window, MULTI_FILE_FINISH_Y, dpi);
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, window: HWND) -> LRESULT {
        use windows::Win32::Graphics::Gdi::DeleteObject;
        unregister_finish_action_combo(window);
        // From here on, every handle of this dialog is invalid (#2036). This is the only point that
        // can tell the object side that the window died, and from then on `live()` hands out
        // nothing.
        self.destroyed = true;
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }
}

pub struct MultiFileProgressDialog {
    parent: HWND,
    job_id: JobId,
    /// The step of the cascade display ([`CASCADE_STEP`]).
    slot: usize,
    /// The state shared with the window. The reason for how it is held is the same as
    /// [`SingleFileProgressDialog::state`] (#2036).
    state: Option<Rc<RefCell<MultiFileDialogState>>>,
}

impl MultiFileProgressDialog {
    pub fn new(parent: HWND, job_id: JobId, slot: usize) -> Self {
        Self {
            parent,
            job_id,
            slot,
            state: None,
        }
    }

    pub fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        let class_name = w!("NextFilerMultiFileProgressDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { BASE_DPI } else { d }
        };

        let state = Rc::new(RefCell::new(MultiFileDialogState {
            window: HWND::default(),
            count_progress_bar: HWND::default(),
            bytes_progress_bar: HWND::default(),
            item_text: HWND::default(),
            operation_label: HWND::default(),
            rate_text: HWND::default(),
            _cancel_button: HWND::default(),
            parent: self.parent,
            job_id: self.job_id,
            h_font,
            owned_font: None,
            operation: operation.to_string(),
            dpi,
            destroyed: false,
            canceling: false,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale_to_dpi(DIALOG_WIDTH, dpi),
                height: scale_to_dpi(MULTI_FILE_DIALOG_HEIGHT, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<MultiFileDialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| reclaim_window_share(state.borrow().destroyed, state_ptr))
        .map(|window| cascade(window, self.slot, dpi))?;

        self.state = Some(state);
        Ok(())
    }

    /// Copies and returns the control handles only while the window is alive.
    /// The role is the same as [`SingleFileProgressDialog::live`] (#2036).
    fn live(&self) -> Option<LiveHandles> {
        let state = self.state.as_ref()?.borrow();
        if state.destroyed {
            return None;
        }
        Some(LiveHandles {
            window: state.window,
            count_bar: state.count_progress_bar,
            bytes_bar: state.bytes_progress_bar,
            item_text: state.item_text,
            operation_label: state.operation_label,
            rate_text: state.rate_text,
            canceling: state.canceling,
        })
    }

    pub fn set_progress(&self, info: &ProgressInfo) {
        let Some(h) = self.live() else {
            return;
        };
        if h.item_text.0.is_null() {
            return;
        }
        update_count_bar(h.count_bar, info);
        update_bytes_bar(h.bytes_bar, info);
        h.show_item(info);
    }

    pub fn set_operation_label(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.operation_label.0.is_null() {
            return;
        }
        set_item_text(h.operation_label, text);
    }

    pub fn set_rate(&self, text: &str) {
        let Some(h) = self.live() else {
            return;
        };
        if h.rate_text.0.is_null() {
            return;
        }
        set_item_text(h.rate_text, text);
    }

    pub fn reveal(&self) {
        let Some(h) = self.live() else {
            return;
        };
        unsafe {
            let _ = ShowWindow(h.window, SW_SHOW);
        }
    }

    pub fn close(&mut self) {
        let Some(h) = self.live() else {
            return;
        };
        // The borrow is closed inside `live()`, and `WM_CLOSE` is not sent (for the same reason as
        // [`SingleFileProgressDialog::close`], #2037).
        DialogHelper::restore_parent_and_close(h.window);
    }
}

impl ProgressDialog for MultiFileProgressDialog {
    fn show(&mut self, title: &str, operation: &str, h_font: HFONT) -> anyhow::Result<()> {
        self.show(title, operation, h_font)
    }
    fn set_progress(&self, info: &ProgressInfo) {
        self.set_progress(info)
    }
    fn set_operation_label(&self, text: &str) {
        self.set_operation_label(text)
    }
    fn set_rate(&self, text: &str) {
        self.set_rate(text)
    }
    fn reveal(&self) {
        self.reveal()
    }
    fn close(&mut self) {
        self.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_system::ByteProgressScope;
    use crate::presentation::windows::main_window::app_message::{WM_APP_DISPATCH, from_lparam};
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GetWindowTextW, IsWindow, MSG, PM_REMOVE, PeekMessageW, WM_CLOSE,
    };

    /// The "When done" label and the combo box items fit, in every catalog, and the row stays
    /// inside the window with the label and the combo not overlapping (#2988). Both the single-
    /// and the multi-file dialog place the row through `finish_action_layout`, so one check
    /// covers them.
    #[test]
    fn file_progress_text_fits_every_catalog() {
        use crate::presentation::dialogs::layout_constants::{
            assert_combo_item_fits_in_every_catalog, assert_label_fits_in_every_catalog,
            assert_label_with_samples_fits_in_every_catalog,
        };

        // The text in the row of the speed while tagged files are asked about (#3484).
        assert_label_with_samples_fits_in_every_catalog(
            "progress-checking-tags",
            &[("done", "999"), ("total", "999")],
            DIALOG_WIDTH - DIALOG_MARGIN_X - MARGIN_RIGHT,
            RATE_TEXT_H,
        );

        assert_label_fits_in_every_catalog(
            "finish-action-label",
            FINISH_LABEL_W,
            FINISH_ROW_H - FINISH_LABEL_DY,
        );
        for key in [
            "finish-action-none",
            "finish-action-sleep",
            "finish-action-hibernate",
            "finish-action-shutdown",
        ] {
            assert_combo_item_fits_in_every_catalog(key, FINISH_COMBO_W);
        }
        for dpi in [96u32, 120, 144, 150, 192] {
            for row_y in [SINGLE_FILE_FINISH_Y, MULTI_FILE_FINISH_Y] {
                let [label, combo] = finish_action_layout(row_y, dpi);
                assert!(
                    label.1 + label.3 <= combo.1,
                    "{dpi} DPI: the label runs into the combo"
                );
                assert!(
                    combo.1 + combo.3 <= scale_to_dpi(DIALOG_WIDTH, dpi),
                    "{dpi} DPI: the combo sticks out of the window"
                );
            }
        }
    }

    fn progress(name: &str) -> ProgressInfo {
        ProgressInfo {
            total_items: 10,
            processed_items: 3,
            total_bytes: 1000,
            processed_bytes: 300,
            current_item_name: name.to_string(),
            byte_scope: ByteProgressScope::Job,
        }
    }

    fn window_text(control: HWND) -> String {
        let mut buffer = [0u16; 256];
        // SAFETY: `control` is a live control that this module created.
        let len = unsafe { GetWindowTextW(control, &mut buffer) };
        String::from_utf16_lossy(&buffer[..len as usize])
    }

    /// Collects every `AppMessage` that has piled up in this thread's queue.
    ///
    /// The parent of the verification is `HWND(null)`, so the `PostMessageW` of `post_app_message`
    /// is queued as a **thread message** (`modal_pump` catches only `ShowModalDialog` /
    /// `NotifyUser`, and `FileOpCancel` flows through as it is). `PeekMessageW` with `hwnd = None`
    /// picks it up. The collected `Box` is returned with `from_lparam` so that nothing leaks.
    ///
    /// **Call it once before the operation too, to empty the queue** — with `--test-threads=1`
    /// all tests run on the same thread and share the queue.
    fn take_posted_app_messages() -> Vec<AppMessage> {
        let mut taken = Vec::new();
        let mut msg = MSG::default();
        // SAFETY: From this thread's own queue, takes out only the `WM_APP_DISPATCH` that this
        // module posted. `lParam` is the ownership that `post_app_message` made with
        // `Box::into_raw`.
        while unsafe { PeekMessageW(&mut msg, None, WM_APP_DISPATCH, WM_APP_DISPATCH, PM_REMOVE) }
            .as_bool()
        {
            taken.push(unsafe { from_lparam(msg.lParam) });
        }
        taken
    }

    fn open_multi() -> MultiFileProgressDialog {
        open_multi_at(0)
    }

    fn open_multi_at(slot: usize) -> MultiFileProgressDialog {
        let mut dialog = MultiFileProgressDialog::new(HWND::default(), JobId::from_raw(1), slot);
        dialog
            .show("検証", "コピー", HFONT::default())
            .expect("cannot create the progress dialog for verification");
        dialog
    }

    fn open_single() -> SingleFileProgressDialog {
        let mut dialog = SingleFileProgressDialog::new(HWND::default(), JobId::from_raw(1), 0);
        dialog
            .show("検証", "コピー", HFONT::default())
            .expect("cannot create the progress dialog for verification");
        dialog
    }

    /// **Neither dialog is `Send` (review P1 of #2036).**
    ///
    /// Inside is `Rc<RefCell<…>>`, and both the reference count and the borrow state are
    /// non-atomic. If it became `Send`, **safe code that merely moves a `Box<dyn ProgressDialog>`
    /// to another thread and drops it could reach undefined behavior** — neither `Drop` nor a clone
    /// goes through an `unsafe` block, so the danger does not appear where it can be seen.
    ///
    /// The check works **at compile time**. When `A` is inferred and the target is `Send`, both of
    /// the two impls below apply and it becomes ambiguous, so compilation fails. If it is not
    /// `Send`, it is determined uniquely. **It fails not only when an `unsafe impl` is written
    /// back, but also when it is replaced by a type whose fields are all `Send`**, so it works more
    /// broadly than a check that searches for the spelling.
    const _: fn() = || {
        trait ThisTypeMustNotBeSend<A> {
            fn check() {}
        }
        impl<T: ?Sized> ThisTypeMustNotBeSend<()> for T {}
        impl<T: ?Sized + Send> ThisTypeMustNotBeSend<u8> for T {}

        let _ = <SingleFileProgressDialog as ThisTypeMustNotBeSend<_>>::check;
        let _ = <MultiFileProgressDialog as ThisTypeMustNotBeSend<_>>::check;
    };

    /// **The allocation of the state stays alive even when the window is destroyed (the core of
    /// #2036).**
    ///
    /// It is non-modal, so `WM_DESTROY` releases the window's share. If the dialog object did not
    /// hold its own share, the whole allocation would disappear there, and what `set_progress`
    /// touches afterwards would be **freed memory** — this is the very defect being fixed.
    ///
    /// The observation is done with a `Weak`. Even when the strong count reaches 0, a `Weak` keeps
    /// the allocation alive, so **the count can be read even after the release** (it cannot be
    /// confirmed by peeking at the raw pointer).
    #[test]
    fn the_dialog_keeps_the_state_alive_after_its_window_dies() {
        let dialog = open_multi();

        let ownership = Rc::downgrade(dialog.state.as_ref().expect("show() did not keep state"));
        assert_eq!(
            ownership.strong_count(),
            2,
            "there should be two shares, the window's and the dialog's"
        );

        let window = dialog.live().expect("the window is not alive").window;
        // SAFETY: Destroys, from this thread, a live window that this module created.
        unsafe {
            let _ = DestroyWindow(window);
        }

        assert_eq!(
            ownership.strong_count(),
            1,
            "the allocation is gone when the window is destroyed. \
             If the design goes back to one where the dialog side holds no share (a raw pointer \
             only), the following `set_progress` reads freed memory"
        );
    }

    /// **Once the window is destroyed, no handle is handed out any more (for the multi-file
    /// dialog).**
    ///
    /// Only the window itself knows its death, so `on_destroy` writes it into the state and
    /// `live()` looks at it. If either of the two is missing, a destroyed `HWND` reaches Win32
    /// (an `HWND` is reused, so there is no guarantee that it falls to a harmless no-op).
    #[test]
    fn a_multi_file_dialog_hands_out_no_handles_once_its_window_dies() {
        let mut dialog = open_multi();

        let live = dialog
            .live()
            .expect("handles should be handed out while the window is alive");
        // SAFETY: A live window that this module created.
        unsafe {
            let _ = DestroyWindow(live.window);
        }

        assert!(
            !unsafe { IsWindow(Some(live.item_text)) }.as_bool(),
            "the control is still alive. The premise of the following check breaks"
        );
        assert!(
            dialog.live().is_none(),
            "handles are still handed out after the window was destroyed. \
             Either `on_destroy` does not record the death of the window or `live()` does not look \
             at it"
        );

        // The 5 entry points that touch the window really go through `live()`. **Calling them and
        // not crashing is no evidence** (a Win32 call on a destroyed `HWND` usually fails
        // silently), so what protects it is the `live().is_none()` above and the shape in which the
        // 5 have only the one point `live()`.
        dialog.set_progress(&progress("破棄後"));
        dialog.set_operation_label("破棄後");
        dialog.set_rate("破棄後");
        dialog.reveal();
        dialog.close();
    }

    /// The same holds for the single-file dialog. The two dialogs have the same shape separately,
    /// so the accident of fixing only one is closed off with a check.
    #[test]
    fn a_single_file_dialog_hands_out_no_handles_once_its_window_dies() {
        let mut dialog = open_single();

        let live = dialog
            .live()
            .expect("handles should be handed out while the window is alive");
        // SAFETY: A live window that this module created.
        unsafe {
            let _ = DestroyWindow(live.window);
        }

        assert!(
            dialog.live().is_none(),
            "handles are still handed out after the window was destroyed"
        );

        dialog.set_progress(&progress("破棄後"));
        dialog.set_operation_label("破棄後");
        dialog.set_rate("破棄後");
        dialog.reveal();
        dialog.close();
    }

    /// **Control — on a live window, the handles handed out point to the real controls.**
    ///
    /// Without this, the two above would be green even for an implementation where "`live()`
    /// always returns `None`" (i.e. a dialog that never shows progress). That the written text can
    /// be read back confirms that the route through `live()` is the real one.
    #[test]
    fn a_live_dialog_actually_writes_through_the_handles_it_hands_out() {
        let mut dialog = open_multi();

        dialog.set_progress(&progress("測定用の項目名"));
        dialog.set_operation_label("測定用の操作");
        dialog.set_rate("測定用の速度");

        let live = dialog.live().expect("the window is not alive");
        assert_eq!(window_text(live.item_text), "測定用の項目名");
        assert_eq!(window_text(live.operation_label), "測定用の操作");
        assert_eq!(window_text(live.rate_text), "測定用の速度");

        dialog.close();
    }

    /// **The X of the title bar (`WM_CLOSE`) has the same meaning as the "Cancel" button (#2037).**
    ///
    /// The default `on_close` only destroys the window, and the transfer keeps running unseen (the
    /// Issue has a measurement of a 23GB copy that ran to completion). Three points are protected —
    /// the cancel is **posted**, the window **remains** (what closes it is the completion
    /// notification), and the item text becomes "Canceling...". Removing the override of
    /// `on_close` makes all three fail.
    #[test]
    fn closing_from_the_title_bar_requests_cancel_and_keeps_the_window_open() {
        crate::tests::i18n::init_i18n();
        let dialog = open_multi();
        let _ = take_posted_app_messages();

        let live = dialog.live().expect("the window is not alive");
        // SAFETY: To a live window that this module created, sends the same message as pressing X.
        unsafe {
            let _ = SendMessageW(live.window, WM_CLOSE, None, None);
        }

        let posted = take_posted_app_messages();
        assert!(
            matches!(
                posted.as_slice(),
                [AppMessage::FileOpCancel { job_id }] if *job_id == JobId::from_raw(1)
            ),
            "the cancel was not posted on X (posted: {}). \
             If `on_close` stays at the default, the window just disappears and the transfer runs \
             to the end",
            posted.len()
        );
        assert!(
            dialog.live().is_some(),
            "the window was destroyed on X. Closing is the job of the completion notification \
             (`close()`), and until the cancel takes effect it stays, still showing \"Canceling...\""
        );
        assert_eq!(
            window_text(live.item_text),
            crate::fl!("progress-dialog-cancelling"),
            "the item text did not become \"Canceling...\" on X"
        );

        // The window is specified to remain, so as cleanup of the verification it is destroyed
        // through the completion route.
        let mut dialog = dialog;
        dialog.close();
    }

    /// The same holds for the single-file dialog (`on_close` exists separately in the two impls).
    #[test]
    fn a_single_file_dialog_treats_the_title_bar_close_as_cancel_too() {
        crate::tests::i18n::init_i18n();
        let dialog = open_single();
        let _ = take_posted_app_messages();

        let live = dialog.live().expect("the window is not alive");
        // SAFETY: A live window that this module created.
        unsafe {
            let _ = SendMessageW(live.window, WM_CLOSE, None, None);
        }

        let posted = take_posted_app_messages();
        assert!(
            matches!(
                posted.as_slice(),
                [AppMessage::FileOpCancel { job_id }] if *job_id == JobId::from_raw(1)
            ),
            "the cancel was not posted on X of the single-file dialog (posted: {})",
            posted.len()
        );
        assert!(
            dialog.live().is_some(),
            "the window was destroyed on X of the single-file dialog"
        );
        assert_eq!(
            window_text(live.item_text),
            crate::fl!("progress-dialog-cancelling")
        );

        let mut dialog = dialog;
        dialog.close();
    }

    /// A report that was already queued when the user canceled leaves "Canceling..." standing, for the
    /// button and for the X, in both dialogs (PR #3491 review). Fails when: one of the four entries
    /// does not note the cancellation, or a dialog writes the item text in spite of it.
    #[test]
    fn a_report_after_the_cancel_keeps_the_canceling_text() {
        crate::tests::i18n::init_i18n();
        let _ = take_posted_app_messages();
        let button = (
            windows::Win32::UI::WindowsAndMessaging::WM_COMMAND,
            Some(WPARAM(CANCEL_BUTTON_ID as usize)),
        );
        for (message, wparam) in [button, (WM_CLOSE, None)] {
            let (mut multi, mut single) = (open_multi(), open_single());
            let (m, s) = (multi.live().unwrap(), single.live().unwrap());
            for live in [m, s] {
                // SAFETY: To a live window that this module created.
                unsafe {
                    let _ = SendMessageW(live.window, message, wparam, None);
                }
            }
            multi.set_progress(&progress("late"));
            single.set_progress(&progress("late"));
            for live in [m, s] {
                assert_eq!(
                    window_text(live.item_text),
                    crate::fl!("progress-dialog-cancelling"),
                    "message {message}"
                );
            }
            multi.close();
            single.close();
        }
        let _ = take_posted_app_messages();
    }

    /// **`close()`, which closes on completion, only destroys the window and does not post a cancel
    /// (the flip side of #2037).**
    ///
    /// If `close()` kept the shape of sending `WM_CLOSE`, the moment `on_close` is changed to a
    /// cancel above, **a cancel would be posted on every completion and the window would no longer
    /// close**. The user's close operation and the close processing on completion must be separate
    /// entry points.
    #[test]
    fn a_programmatic_close_destroys_the_window_without_requesting_cancel() {
        let mut dialog = open_multi();
        let _ = take_posted_app_messages();

        dialog.close();

        assert!(
            dialog.live().is_none(),
            "`close()` did not destroy the window. It is still going through `WM_CLOSE` and is \
             absorbed by `on_close`"
        );
        let posted = take_posted_app_messages();
        assert!(
            posted.is_empty(),
            "{} cancel(s) were posted although it merely closes on completion",
            posted.len()
        );
    }

    /// **The window at step `slot` is shifted down and to the right by `CASCADE_STEP` × step
    /// (#2021).**
    ///
    /// The body of `cascade()` runs only for `slot > 0`. A test that creates only `slot = 0` merely
    /// passes through the early return, so it stays green even if a sign, a mix-up of `left` /
    /// `top`, or a broken argument order of `SetWindowPos` creeps in — so two windows are really
    /// opened and the difference of coordinates is measured. There is no parent
    /// (`HWND::default()`), so the DPI is `BASE_DPI`, and the position of step 0 is the value that
    /// `center_in_parent` returns without a parent, but only the **difference** is compared, so it
    /// holds wherever the reference is.
    #[test]
    fn a_dialog_in_a_later_slot_is_shifted_down_and_right_by_the_cascade_step() {
        let mut base = open_multi_at(0);
        let mut shifted = open_multi_at(2);
        let rect_of = |dialog: &MultiFileProgressDialog| {
            let window = dialog.live().expect("the window is not alive").window;
            let mut rect = windows::Win32::Foundation::RECT::default();
            // SAFETY: `window` is a live window that this module created.
            unsafe { GetWindowRect(window, &mut rect) }.expect("GetWindowRect");
            rect
        };
        let base_rect = rect_of(&base);
        let shifted_rect = rect_of(&shifted);
        let expected = scale_to_dpi(CASCADE_STEP, BASE_DPI) * 2;

        assert_eq!(
            (
                shifted_rect.left - base_rect.left,
                shifted_rect.top - base_rect.top
            ),
            (expected, expected),
            "the window at step 2 is shifted down and right from step 0 by CASCADE_STEP × 2"
        );
        assert_eq!(
            (
                shifted_rect.right - shifted_rect.left,
                shifted_rect.bottom - shifted_rect.top
            ),
            (
                base_rect.right - base_rect.left,
                base_rect.bottom - base_rect.top
            ),
            "shifting does not change the size (SWP_NOSIZE)"
        );

        base.close();
        shifted.close();
    }

    /// **The "When done:" label and combo box are outside the button band (above the separator
    /// line) (#1460).**
    ///
    /// The band is painted with `button_area_bg`, and the background of a STATIC becomes the
    /// window's background. If they went back inside the band, only the rectangle of the label
    /// would float as a box of a different color (the same at every DPI). The comparison uses the
    /// height of the selection field of the combo box ([`FINISH_ROW_H`]) — the height including the
    /// dropdown is not drawn while it is closed.
    #[test]
    fn the_finish_action_row_stays_above_the_button_area() {
        for dpi in [96u32, 144, 192] {
            for (row_y, cancel_y, which) in [
                (SINGLE_FILE_FINISH_Y, SINGLE_FILE_CANCEL_Y, "single-file"),
                (MULTI_FILE_FINISH_Y, MULTI_FILE_CANCEL_Y, "multi-file"),
            ] {
                let band_top =
                    scale_to_dpi(cancel_y, dpi) - scale_to_dpi(BUTTON_AREA_TOP_MARGIN, dpi);
                let [label, combo] = finish_action_layout(row_y, dpi);
                assert!(
                    label.2 + label.4 <= band_top,
                    "{which} @{dpi}: the label is inside the band"
                );
                assert!(
                    combo.2 + scale_to_dpi(FINISH_ROW_H, dpi) <= band_top,
                    "{which} @{dpi}: the combo box is inside the band"
                );
            }
        }
    }

    /// **The "When done" reservation is one per process, and changing it in any progress dialog is
    /// reflected in all of them (#1460).**
    ///
    /// One progress dialog appears per job (#2021). If the reservation chosen in one is not
    /// reflected in the display of the other, a shutdown stays reserved behind a window that says
    /// "Do nothing". It also checks that the combo box of a closed window does not remain in the
    /// registration (if it did, reservation changes would keep being sent to a destroyed `HWND`).
    #[test]
    fn a_finish_action_chosen_in_one_dialog_shows_in_every_dialog() {
        use crate::domain::finish_action::FinishAction;
        use crate::presentation::windows::finish_action;
        use windows::Win32::UI::WindowsAndMessaging::{CBN_SELCHANGE, GetDlgItem, WM_COMMAND};

        finish_action::reset_for_test();
        let mut multi = open_multi();
        let mut single = open_single();
        let combo_of = |window: HWND| {
            // SAFETY: A child of a live window of our own.
            unsafe { GetDlgItem(Some(window), FINISH_COMBO_ID) }.expect("no \"When done:\" combo")
        };
        let multi_window = multi.live().expect("the window is not alive").window;
        let single_window = single.live().expect("the window is not alive").window;
        let multi_combo = combo_of(multi_window);
        let single_combo = combo_of(single_window);
        assert_eq!(
            finish_action::combo_selection(single_combo),
            Some(FinishAction::None),
            "the initial value is \"Do nothing\""
        );

        // The same shape as the user choosing in the combo box: change the selection and deliver
        // `CBN_SELCHANGE` to the parent.
        finish_action::select_in_combo(multi_combo, FinishAction::Shutdown);
        // SAFETY: Sends synchronously to a live window of our own.
        unsafe {
            SendMessageW(
                multi_window,
                WM_COMMAND,
                Some(WPARAM(
                    (FINISH_COMBO_ID as usize) | ((CBN_SELCHANGE as usize) << 16),
                )),
                Some(LPARAM(multi_combo.0 as isize)),
            );
        }
        assert_eq!(finish_action::reservation(), FinishAction::Shutdown);
        assert_eq!(
            finish_action::combo_selection(single_combo),
            Some(FinishAction::Shutdown),
            "the reservation is not reflected in the other dialog"
        );

        // A closed window is removed from the registration.
        assert_eq!(finish_action::registered_combo_count(), 2);
        multi.close();
        assert_eq!(
            finish_action::registered_combo_count(),
            1,
            "the combo box of the closed window remains in the registration"
        );
        single.close();
        assert_eq!(finish_action::registered_combo_count(), 0);
        finish_action::reset_for_test();
    }
}
