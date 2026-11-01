use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, CallWindowProcW, GWLP_WNDPROC, GetDlgItem, GetParent, GetPropW, LB_ADDSTRING,
    LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, SendMessageW, SetPropW, SetWindowLongPtrW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::w;

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::presentation::dialogs::control_builder::{
    ControlBuilder, GroupMember, LIST_BOX_SELECTABLE,
};
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

const ID_LISTBOX: i32 = 101;
const ID_BTN_GO: i32 = 102;
const ID_BTN_CLOSE: i32 = 104;
/// [Browse Tree…] (#1359). Created only when opened as a transfer destination.
const ID_BTN_CASCADE: i32 = 105;

// Layout constants (based on 96 DPI)
const DIALOG_CLIENT_W: i32 = 440;
const MARGIN: i32 = 12;
const LISTBOX_X: i32 = MARGIN;
const LISTBOX_Y: i32 = MARGIN;
const LISTBOX_W: i32 = DIALOG_CLIENT_W - MARGIN * 2; // 416
const LISTBOX_H: i32 = 202;
const BTN_W: i32 = 96; // Button width (the same as other dialogs)
const BTN_H: i32 = 30; // Button height (the same as other dialogs)
const LISTBOX_SEPARATOR_GAP: i32 = 12; // Margin between the bottom of the list box and the separator
const BUTTON_AREA_TOP: i32 = LISTBOX_Y + LISTBOX_H + LISTBOX_SEPARATOR_GAP; // 224
const BUTTON_AREA_TOP_MARGIN: i32 = MARGIN; // Margin between the separator and the buttons
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN; // 236
const BTN_GO_X: i32 = LISTBOX_X; // 12
const BTN_CASCADE_X: i32 = BTN_GO_X + BTN_W + 8; // 116
const BTN_CASCADE_W: i32 = 136;
// Align the right edge of the Close button with the right edge of the list box
const BTN_CLOSE_X: i32 = LISTBOX_X + LISTBOX_W - BTN_W; // 332
const DIALOG_CLIENT_H: i32 = BUTTON_Y + BTN_H + MARGIN; // 278

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

pub struct RegisteredFolderDialog {
    parent: HWND,
}

/// What was picked in the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegisteredFolderPick {
    /// A bookmark in the list (`RegisteredFolder::path`).
    Path(String),
    /// [Browse Tree…] (#1359). The caller opens the cascading destination menu. It is returned
    /// only when the dialog was opened as a transfer destination (`action_label` is `Some`).
    Cascade,
}

struct DialogState {
    result: Option<RegisteredFolderPick>,
    changed: bool,
    manager: Arc<RegisteredFolderManager>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    action_label: String,
    /// Whether to show [Browse Tree…] (#1359; only when opened as a transfer destination).
    offer_cascade: bool,
}

impl DialogState {
    unsafe fn create_controls(
        window: HWND,
        manager: &RegisteredFolderManager,
        h_font: HFONT,
        dpi: u32,
        action_label: &str,
        offer_cascade: bool,
    ) -> anyhow::Result<()> {
        // ListBox
        let listbox = ControlBuilder::new(window, dpi)
            .class(w!("LISTBOX"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(WS_CHILD | WS_VISIBLE | WS_VSCROLL | LIST_BOX_SELECTABLE)
            .rect(LISTBOX_X, LISTBOX_Y, LISTBOX_W, LISTBOX_H)
            .id(ID_LISTBOX)
            .build()?;

        // Populate listbox
        Self::populate_listbox(listbox, manager);

        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(action_label)
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect(BTN_GO_X, BUTTON_Y, BTN_W, BTN_H)
            .id(ID_BTN_GO)
            .build()?;
        if offer_cascade {
            ControlBuilder::new(window, dpi)
                .class(w!("BUTTON"))
                .text(&crate::fl!("dialog-registered-folders-btn-cascade"))
                .group_member(GroupMember::Button)
                .style(WS_CHILD | WS_VISIBLE)
                .rect(BTN_CASCADE_X, BUTTON_Y, BTN_CASCADE_W, BTN_H)
                .id(ID_BTN_CASCADE)
                .build()?;
        }
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("dialog-registered-folders-btn-close"))
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect(BTN_CLOSE_X, BUTTON_Y, BTN_W, BTN_H)
            .id(ID_BTN_CLOSE)
            .build()?;

        DialogHelper::apply_font_to_controls(
            window,
            &[ID_LISTBOX, ID_BTN_GO, ID_BTN_CASCADE, ID_BTN_CLOSE],
            h_font,
        );

        Ok(())
    }

    fn populate_listbox(listbox: HWND, manager: &RegisteredFolderManager) {
        unsafe {
            let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
        }
        for (i, folder) in manager.get().iter().enumerate() {
            let name = folder.label.clone().unwrap_or_else(|| {
                crate::domain::virtual_path::VirtualPath::from_string(&folder.path)
                    .address_bar_path()
            });
            let display = if i < 9 {
                format!("{}  {}", i + 1, name)
            } else {
                format!("   {}", name)
            };
            let wide: Vec<u16> = display.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    listbox,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }
    }

    fn get_listbox(window: HWND) -> Option<HWND> {
        unsafe { GetDlgItem(Some(window), ID_LISTBOX).ok() }
    }

    fn get_selected_index(window: HWND) -> Option<usize> {
        let listbox = Self::get_listbox(window)?;
        let idx = unsafe { SendMessageW(listbox, LB_GETCURSEL, None, None).0 };
        if idx < 0 { None } else { Some(idx as usize) }
    }

    /// Subclasses the list box and forwards the 1–9 keys to the parent dialog
    unsafe extern "system" fn listbox_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let old_proc = unsafe { GetPropW(window, w!("listbox_old_proc")).0 as isize };

        if message == WM_KEYDOWN
            && (0x31..=0x39).contains(&wparam.0)
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            unsafe {
                let _ = SendMessageW(parent, WM_KEYDOWN, Some(wparam), Some(lparam));
            }
            return LRESULT(0);
        }

        if message == WM_KEYDOWN
            && wparam.0 == VK_ESCAPE.0 as usize
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            unsafe {
                let _ = SendMessageW(parent, WM_KEYDOWN, Some(wparam), Some(lparam));
            }
            return LRESULT(0);
        }

        if (message == WM_LBUTTONDBLCLK
            || (message == WM_KEYDOWN && wparam.0 == VK_RETURN.0 as usize))
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            unsafe {
                let _ = SendMessageW(
                    parent,
                    WM_COMMAND,
                    Some(WPARAM(ID_BTN_GO as usize)),
                    Some(LPARAM(0)),
                );
            }
            return LRESULT(0);
        }

        unsafe {
            CallWindowProcW(
                Some(std::mem::transmute::<
                    isize,
                    unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                >(old_proc)),
                window,
                message,
                wparam,
                lparam,
            )
        }
    }
}

impl DialogHandler for DialogState {
    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_KEYDOWN {
            let vkey = wparam.0;
            if vkey == VK_ESCAPE.0 as usize {
                DialogHelper::restore_parent_and_close(window);
                return Some(LRESULT(0));
            }
            if (0x31..=0x39).contains(&vkey) {
                let idx = vkey - 0x31;
                let folders = self.manager.get();
                if let Some(folder) = folders.get(idx) {
                    self.result = Some(RegisteredFolderPick::Path(folder.path.clone()));
                    DialogHelper::restore_parent_and_close(window);
                    return Some(LRESULT(0));
                }
            }
            if vkey == VK_RETURN.0 as usize
                && let Some(idx) = Self::get_selected_index(window)
            {
                let folders = self.manager.get();
                if let Some(folder) = folders.get(idx) {
                    self.result = Some(RegisteredFolderPick::Path(folder.path.clone()));
                    DialogHelper::restore_parent_and_close(window);
                    return Some(LRESULT(0));
                }
            }
        }
        None
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = unsafe {
            Self::create_controls(
                window,
                self.manager.as_ref(),
                self.h_font,
                self.dpi,
                &self.action_label.clone(),
                self.offer_cascade,
            )
        } {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return LRESULT(-1);
        }
        if let Some(listbox) = Self::get_listbox(window) {
            // Subclass the list box and forward the 1–9 keys to the parent dialog
            let old_proc = unsafe {
                SetWindowLongPtrW(
                    listbox,
                    GWLP_WNDPROC,
                    Self::listbox_subclass_proc as *const () as usize as isize,
                )
            };
            unsafe {
                let _ = SetPropW(
                    listbox,
                    w!("listbox_old_proc"),
                    Some(HANDLE(old_proc as *mut _)),
                );
            }
            if !self.manager.get().is_empty() {
                unsafe {
                    let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(0)), None);
                    let _ = SetFocus(Some(listbox));
                }
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            // 1 = IDOK (when IsDialogMessageW converts VK_RETURN and sends it)
            ID_BTN_GO | 1 => {
                if let Some(idx) = Self::get_selected_index(window) {
                    let folders = self.manager.get();
                    if let Some(folder) = folders.get(idx) {
                        self.result = Some(RegisteredFolderPick::Path(folder.path.clone()));
                    }
                }
                DialogHelper::restore_parent_and_close(window);
            }
            ID_BTN_CASCADE => {
                self.result = Some(RegisteredFolderPick::Cascade);
                DialogHelper::restore_parent_and_close(window);
            }
            // 2 = IDCANCEL (when IsDialogMessageW converts VK_ESCAPE and sends it)
            ID_BTN_CLOSE | 2 => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};

        self.dpi = new_dpi;
        let dpi = new_dpi;

        // Recreate the font for the new DPI and apply it
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_LISTBOX, ID_BTN_GO, ID_BTN_CASCADE, ID_BTN_CLOSE],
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

        // Reposition the child controls for the new DPI
        let repos = [
            (
                ID_LISTBOX,
                s(LISTBOX_X, dpi),
                s(LISTBOX_Y, dpi),
                s(LISTBOX_W, dpi),
                s(LISTBOX_H, dpi),
            ),
            (
                ID_BTN_GO,
                s(BTN_GO_X, dpi),
                s(BUTTON_Y, dpi),
                s(BTN_W, dpi),
                s(BTN_H, dpi),
            ),
            (
                ID_BTN_CASCADE,
                s(BTN_CASCADE_X, dpi),
                s(BUTTON_Y, dpi),
                s(BTN_CASCADE_W, dpi),
                s(BTN_H, dpi),
            ),
            (
                ID_BTN_CLOSE,
                s(BTN_CLOSE_X, dpi),
                s(BUTTON_Y, dpi),
                s(BTN_W, dpi),
                s(BTN_H, dpi),
            ),
        ];
        unsafe {
            for (id, x, y, w, h) in repos {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = SetWindowPos(ctrl, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        use windows::Win32::Graphics::Gdi::DeleteObject;
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }
}

impl RegisteredFolderDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// Shows the dialog.
    /// action_label: the label of the action button (if None, the default "Go")
    /// Only when `action_label` is `Some` (opened as a transfer destination) is [Browse Tree…]
    /// (#1359) shown.
    /// Returns: (what was picked or None, whether anything was changed)
    pub fn show(
        &self,
        manager: Arc<RegisteredFolderManager>,
        h_font: HFONT,
        action_label: Option<String>,
    ) -> (Option<RegisteredFolderPick>, bool) {
        let class_name = w!("NextFilerRegisteredFolderDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };

        let offer_cascade = action_label.is_some();
        let label = action_label.unwrap_or_else(|| crate::fl!("dialog-registered-folders-btn-go"));
        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            changed: false,
            manager,
            h_font,
            owned_font: None,
            dpi,
            action_label: label,
            offer_cascade,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let title = crate::fl!("dialog-registered-folders-title");
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: s(DIALOG_CLIENT_W, dpi),
                height: s(DIALOG_CLIENT_H, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                return (None, false);
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        let state = state.borrow();
        (state.result.clone(), state.changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetNextDlgTabItem, WS_CLIPCHILDREN,
    };
    use windows::core::PCWSTR;

    /// A stand-in for the dialog under test. What `IsDialogMessageW` looks at is the styles of the
    /// children, not the class, so a plain window that is not a registered class is enough.
    fn host() -> HWND {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                480,
                320,
                None,
                None,
                None,
                None,
            )
        }
        .expect("cannot create the test window")
    }

    /// For navigation (`action_label` is `None`), [Browse Tree…] is not created (#1359). If it
    /// were, the transfer route could be pressed from a list that only picks a move destination.
    #[test]
    fn the_cascade_button_exists_only_when_opened_as_a_transfer_destination() {
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\".to_string());
        for offer in [false, true] {
            let host = host();
            unsafe {
                DialogState::create_controls(host, &manager, HFONT::default(), 96, "移動", offer)
                    .expect("cannot create the controls");
            }
            assert_eq!(
                unsafe { GetDlgItem(Some(host), ID_BTN_CASCADE) }.is_ok(),
                offer,
                "offer_cascade = {offer}"
            );
            unsafe {
                let _ = DestroyWindow(host);
            }
        }
    }

    /// The list box is something to pick from with `LBS_NOTIFY` (unlike the `LBS_NOSEL` of
    /// `delete_confirm_dialog`, it is not read-only). The three, including the action and Close
    /// buttons, must be in the Tab cycle (#1682).
    #[test]
    fn the_list_and_both_buttons_are_reachable_by_tab() {
        let host = host();
        let manager = RegisteredFolderManager::new();
        manager.add("C:\\".to_string());
        unsafe {
            DialogState::create_controls(host, &manager, HFONT::default(), 96, "移動", true)
                .expect("cannot create the controls");
        }

        let control = |id: i32| unsafe { GetDlgItem(Some(host), id) }.expect("no such control");
        // The cycle follows the creation order (Z order). [Browse Tree…] (#1359) is in it too.
        let ring = [
            control(ID_LISTBOX),
            control(ID_BTN_GO),
            control(ID_BTN_CASCADE),
            control(ID_BTN_CLOSE),
        ];

        for (i, from) in ring.iter().enumerate() {
            let next =
                unsafe { GetNextDlgTabItem(host, Some(*from), false) }.expect("no next tab stop");
            assert_eq!(
                next,
                ring[(i + 1) % ring.len()],
                "cannot move on from stop {i} of the Tab cycle (WS_TABSTOP missing)"
            );
        }

        unsafe {
            let _ = DestroyWindow(host);
        }
    }
}
