use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, LB_ADDSTRING, SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

const ID_LABEL: i32 = 101;
const ID_LISTBOX: i32 = 102;

use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use std::cell::RefCell;
use std::rc::Rc;

pub struct DeleteConfirmDialog {
    parent: HWND,
}

struct DialogState {
    result: bool,
    items: Vec<String>,
    h_font: HFONT,
}

impl DialogState {
    unsafe fn create_controls(window: HWND, items: &[String], h_font: HFONT) -> anyhow::Result<()> {
        let instance = unsafe {
            GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?
        };

        // Label
        let label_text = crate::fl!("confirmation-delete-multiple", count = items.len());
        let label_wide: Vec<u16> = label_text
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR(label_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                20,
                15,
                360,
                24,
                Some(window),
                Some(HMENU(ID_LABEL as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "label",
                    message = e.to_string()
                ))
            })?
        };

        // Listbox (LBS_NOSEL=0x4000 to disable selection)
        let listbox = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0),
                w!("LISTBOX"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(0x4000),
                20,
                52,
                360,
                163,
                Some(window),
                Some(HMENU(ID_LISTBOX as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "listbox",
                    message = e.to_string()
                ))
            })?
        };

        // Populate listbox
        for item in items {
            let wide: Vec<u16> = item.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    listbox,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }

        // Apply font to controls
        DialogHelper::apply_font_to_controls(window, &[ID_LABEL, ID_LISTBOX], h_font);

        // OK / Cancel buttons
        DialogHelper::create_ok_cancel_buttons(window, 178, 222, 284, 222, h_font)?;

        Ok(())
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (items, h_font) = (self.items.clone(), self.h_font);
        if let Err(e) = unsafe { Self::create_controls(window, &items, h_font) } {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return LRESULT(-1);
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        if id == const_id::ID_OK {
            self.result = true;
        }
        DialogHelper::restore_parent_and_close(window);
        LRESULT(0)
    }
}

impl DeleteConfirmDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(&self, items: &[String], h_font: HFONT) -> bool {
        let class_name = w!("NextFilerDeleteConfirmDialog");

        let state = Rc::new(RefCell::new(DialogState {
            result: false,
            items: items.to_vec(),
            h_font,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let title = crate::fl!("confirmation-title");
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: 400,
                height: 280,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi: 0,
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
                return false;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result
    }
}
