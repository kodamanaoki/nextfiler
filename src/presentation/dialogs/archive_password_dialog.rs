//! The password input dialog for an encrypted archive (#1397).
//!
//! # Where it appears from
//!
//! It appears from only **the 4 routes that the user explicitly started** (for the difference
//! between the list and how keys are deposited, see the description of
//! [`ArchivePassword`](crate::application::archive_password::ArchivePassword)).
//!
//! - The extract command (`ExtractJob` → [`JobUiDelegate::ask_archive_password`]). It is opened
//!   from a worker thread, so, as with the overwrite confirmation dialog (#801), a modal dialog
//!   with the main window as its parent is created on the spot.
//! - Copy / move from an archive to the outside (`CopyJob` / `MoveJob` →
//!   `open_read_with_password`, #2187). It is opened from a worker thread through the same
//!   `JobUiDelegate` as extraction.
//! - Navigation that tried to open `archive://` and failed with "a key is needed" (the
//!   `DirectoryListingController` on the UI thread).
//! - The explicit command "Enter Archive Password" (`ArchivePasswordController`, #2177;
//!   [`ArchivePasswordPrompt::Explicit`]).
//!
//! It is **not** shown from `read_entry` of the provider. Previews, content search and entering a
//! nested archive pull on it, so a modal dialog would pop up out of a scan the user did not start
//! (see the description of
//! [`ArchivePassword`](crate::application::archive_password::ArchivePassword)).
//!
//! [`JobUiDelegate::ask_archive_password`]:
//!     crate::domain::job_ui::JobUiDelegate::ask_archive_password
//!
//! # The entered value is kept nowhere
//!
//! The input field is `ES_PASSWORD` (masked), and the value appears only in the dialog's state and
//! its return value. It is passed neither to the log nor to the history (`HistoryManager`) —
//! unlike the address input field, this is the kind of input that **must not remain in the
//! history**.

use windows::Win32::Foundation::{HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    ES_AUTOHSCROLL, ES_PASSWORD, GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SWP_NOACTIVATE,
    SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::presentation::constants::id::{ID_CANCEL, ID_OK};
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::BUTTON_AREA_TOP_MARGIN;
use std::cell::RefCell;
use std::rc::Rc;

const ID_MESSAGE: i32 = 101;
const ID_LABEL: i32 = 102;
const ID_EDIT: i32 = 103;

/// BS_DEFPUSHBUTTON: the default button, which fires on Enter.
const BS_DEFPUSHBUTTON: WINDOW_STYLE = WINDOW_STYLE(1);

// Layout constants (based on 96 DPI).
const DIALOG_WIDTH: i32 = 420;
const MARGIN_X: i32 = 16;
const MESSAGE_Y: i32 = 16;
/// The description contains the archive name, so room for 2 lines is reserved (a STATIC wraps by
/// default; #967).
const MESSAGE_H: i32 = 36;
const ROW_GAP: i32 = 12;
const LABEL_W: i32 = 88;
const LABEL_GAP: i32 = 8;
const EDIT_H: i32 = 24;
/// The label is placed in a frame of the same height as the EDIT, so that the vertical position of
/// the text is roughly aligned.
const EDIT_Y: i32 = MESSAGE_Y + MESSAGE_H + ROW_GAP;
const BUTTON_AREA_TOP: i32 = EDIT_Y + EDIT_H + ROW_GAP;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN;
const DIALOG_HEIGHT: i32 = BUTTON_Y + BUTTON_HEIGHT + 12;

struct DialogState {
    /// The description (the archive name already inserted). The wording differs between the first
    /// time and re-entry.
    message: String,
    /// The input confirmed with OK. It stays `None` on cancel or close.
    result: Option<String>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn edit_text(window: HWND) -> String {
        unsafe {
            let Ok(edit) = GetDlgItem(Some(window), ID_EDIT) else {
                return String::new();
            };
            let len = GetWindowTextLengthW(edit);
            if len <= 0 {
                return String::new();
            }
            let mut buffer = vec![0u16; (len + 1) as usize];
            let read = GetWindowTextW(edit, &mut buffer);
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
            .text(&self.message)
            .rect(MARGIN_X, MESSAGE_Y, content_w, MESSAGE_H)
            .id(ID_MESSAGE)
            .build();

        let _ = ControlBuilder::new(window, dpi)
            .text(&crate::fl!("archive-password-label"))
            .rect(MARGIN_X, EDIT_Y + 4, LABEL_W, EDIT_H)
            .id(ID_LABEL)
            .build();

        // Without ES_AUTOHSCROLL a single-line EDIT discards key input at the right edge of the
        // visible width (#985). Required because a password can be longer than the visible width.
        let edit_x = MARGIN_X + LABEL_W + LABEL_GAP;
        let _ = ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WINDOW_STYLE(ES_PASSWORD as u32)
                    | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            )
            .ex_style(WS_EX_CLIENTEDGE)
            .rect(edit_x, EDIT_Y, DIALOG_WIDTH - MARGIN_X - edit_x, EDIT_H)
            .id(ID_EDIT)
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
            // From the second one of the band on, place them in the same group so that arrow keys
            // move to the neighbor (#1697).
            let _ = if index == 0 {
                builder.build()
            } else {
                builder.group_member(GroupMember::Button).build()
            };
        }

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_MESSAGE, ID_LABEL, ID_EDIT, ID_OK, ID_CANCEL],
            self.h_font,
        );

        // Let the user start typing right after it opens (the only business of this dialog is one
        // input).
        if let Ok(edit) = unsafe { GetDlgItem(Some(window), ID_EDIT) } {
            unsafe {
                let _ = SetFocus(Some(edit));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_OK => {
                self.result = Some(Self::edit_text(window));
                DialogHelper::restore_parent_and_close(window);
            }
            ID_CANCEL => {
                // `result` stays `None` = abort. This is distinguished from an empty string (no
                // key).
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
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
                &[ID_MESSAGE, ID_LABEL, ID_EDIT, ID_OK, ID_CANCEL],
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
            let edit_x = MARGIN_X + LABEL_W + LABEL_GAP;
            let buttons = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, new_dpi);
            let places: [(i32, (i32, i32, i32, i32)); 5] = [
                (ID_MESSAGE, (MARGIN_X, MESSAGE_Y, content_w, MESSAGE_H)),
                (ID_LABEL, (MARGIN_X, EDIT_Y + 4, LABEL_W, EDIT_H)),
                (
                    ID_EDIT,
                    (edit_x, EDIT_Y, DIALOG_WIDTH - MARGIN_X - edit_x, EDIT_H),
                ),
                (ID_OK, (0, BUTTON_Y, BUTTON_WIDTH, BUTTON_HEIGHT)),
                (ID_CANCEL, (0, BUTTON_Y, BUTTON_WIDTH, BUTTON_HEIGHT)),
            ];
            for (index, (id, (x, y, w, h))) in places.into_iter().enumerate() {
                let Ok(ctrl) = GetDlgItem(Some(window), id) else {
                    continue;
                };
                // Only the buttons use real coordinates packed to the right (they are worked out
                // backward from the width, so they do not carry a 96 DPI basis).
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

/// The kinds of wording for asking the key of an archive (#1397 / #2177).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArchivePasswordPrompt {
    /// Trying to open the archive failed with "a key is needed" (`"{$name}" is password
    /// protected.`).
    Required,
    /// The key passed just before was rejected ("Incorrect password."). If it were shown again with
    /// the same wording, it could not be told whether the input had not arrived or was wrong.
    Retry,
    /// The user came to deposit it with an explicit command (#2177; `Enter the password for
    /// "{$name}".`). It is not known whether the archive is encrypted, so it does not say
    /// "is password protected".
    Explicit,
}

pub struct ArchivePasswordDialog {
    parent: HWND,
}

impl ArchivePasswordDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Asks for the password. `None` is abort (cancel or close).
    ///
    /// `prompt` selects the wording ([`ArchivePasswordPrompt`]). If it were shown again with the
    /// same wording, the user could not tell **whether the input had not arrived or was wrong**.
    pub fn show(
        &self,
        archive_name: &str,
        prompt: ArchivePasswordPrompt,
        h_font: HFONT,
    ) -> Option<String> {
        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };

        // If h_font is null, create the default dialog font (Body 14px) to match the others.
        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = initial_font.unwrap_or(h_font);

        let message = match prompt {
            ArchivePasswordPrompt::Retry => {
                crate::fl!("archive-password-retry-prompt", name = archive_name)
            }
            ArchivePasswordPrompt::Required => {
                crate::fl!("archive-password-prompt", name = archive_name)
            }
            ArchivePasswordPrompt::Explicit => {
                crate::fl!("archive-password-entry-prompt", name = archive_name)
            }
        };

        let state = Rc::new(RefCell::new(DialogState {
            message,
            result: None,
            h_font: effective_font,
            owned_font: None,
            dpi,
        }));
        let state_ptr = Rc::into_raw(state);

        let title = crate::fl!("archive-password-title");
        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name: w!("NextFilerArchivePasswordDialog"),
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
