use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CreateWindowExW, DefWindowProcW, HMENU,
    SendMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::dialogs::dialog_helper::DialogHelper;

// Shared state for the dialog instance
struct DialogState {
    window: HWND,
    chk_readonly: HWND,
    chk_hidden: HWND,
    chk_system: HWND,
    chk_archive: HWND,
    initial_attributes: u32,
    result_attributes: Option<u32>,
    #[allow(dead_code)]
    file_name: String,
    h_font: HFONT,
}

pub struct PropertyDialog {
    parent: HWND,
}

impl PropertyDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(
        &self,
        file_name: &str,
        attributes: u32,
        h_font: HFONT,
    ) -> anyhow::Result<Option<u32>> {
        let class_name = w!("NextFilerPropertyDialog");
        let title_str = crate::fl!("dialog-property-title", filename = file_name);

        // Create state
        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            chk_readonly: HWND(std::ptr::null_mut()),
            chk_hidden: HWND(std::ptr::null_mut()),
            chk_system: HWND(std::ptr::null_mut()),
            chk_archive: HWND(std::ptr::null_mut()),
            initial_attributes: attributes,
            result_attributes: None,
            file_name: file_name.to_string(),
            h_font,
        }));

        // Raw pointer to pass to CreateWindow
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title_str,
                width: 304,
                height: 200,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: Self::wnd_proc,
                state_ptr: state_ptr as *mut _,
            },
        )
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        // Message loop
        DialogHelper::run_modal_loop(self.parent, handle);

        // Re-acquire Rc to get result
        let state = unsafe { Rc::from_raw(state_ptr) };
        Ok(state.borrow().result_attributes)
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_CREATE {
            let state_ptr =
                DialogHelper::store_state_ptr(window, lparam) as *const RefCell<DialogState>;
            if state_ptr.is_null() {
                return LRESULT(-1);
            }

            let instance = match unsafe { GetModuleHandleW(None) } {
                Ok(inst) => Some(inst.into()),
                Err(e) => {
                    log::error!(
                        "{}",
                        crate::fl!("error-get-module-handle-failed", message = e.to_string())
                    );
                    return LRESULT(-1);
                }
            };

            let mut state = unsafe { (*state_ptr).borrow_mut() };
            state.window = window;
            let h_font = state.h_font;

            // Checkboxes
            let create_checkbox = |text: &str, y: i32, id: isize| -> anyhow::Result<HWND> {
                let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("BUTTON"),
                        PCWSTR(text_wide.as_ptr()),
                        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                        30,
                        y,
                        244,
                        25,
                        Some(window),
                        Some(HMENU(id as *mut _)),
                        instance,
                        None,
                    )
                    .map_err(|e| {
                        anyhow::anyhow!(crate::fl!(
                            "error-failed-to-create",
                            name = crate::fl!("label-checkbox"),
                            message = e.to_string()
                        ))
                    })
                }
            };

            let chk_readonly = create_checkbox(&crate::fl!("dialog-property-readonly"), 20, 101);
            let chk_hidden = create_checkbox(&crate::fl!("dialog-property-hidden"), 50, 102);
            let chk_system = create_checkbox(&crate::fl!("dialog-property-system"), 80, 103);
            let chk_archive = create_checkbox(&crate::fl!("dialog-property-archive"), 110, 104);

            match (chk_readonly, chk_hidden, chk_system, chk_archive) {
                (Ok(r), Ok(h), Ok(s), Ok(a)) => {
                    state.chk_readonly = r;
                    state.chk_hidden = h;
                    state.chk_system = s;
                    state.chk_archive = a;
                }
                _ => return LRESULT(-1),
            }

            // Set initial state
            let set_check = |hwnd: HWND, attr: u32| {
                let check = if (state.initial_attributes & attr) != 0 {
                    1
                } else {
                    0
                };
                unsafe {
                    SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
                }
            };

            set_check(state.chk_readonly, FILE_ATTRIBUTE_READONLY.0);
            set_check(state.chk_hidden, FILE_ATTRIBUTE_HIDDEN.0);
            set_check(state.chk_system, FILE_ATTRIBUTE_SYSTEM.0);
            set_check(state.chk_archive, FILE_ATTRIBUTE_ARCHIVE.0);

            // OK/Cancel Buttons
            if let Err(e) =
                DialogHelper::create_ok_cancel_buttons(window, 104, 150, 194, 150, h_font)
            {
                log::error!("{}", e);
                return LRESULT(-1);
            }

            // Set font for checkboxes
            DialogHelper::apply_font_to_controls(window, &[101, 102, 103, 104], h_font);

            return LRESULT(0);
        }

        let state_ptr = DialogHelper::get_state_ptr::<DialogState>(window);
        if state_ptr.is_null() {
            unsafe {
                return DefWindowProcW(window, message, wparam, lparam);
            }
        }

        match message {
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as i32;
                use crate::presentation::constants::id as const_id;
                if id == const_id::ID_OK {
                    // OK
                    let mut result_attr = unsafe { (*state_ptr).borrow().initial_attributes };

                    let get_check = |hwnd: HWND, attr: u32, result: &mut u32| {
                        let check = unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None).0 };
                        if check != 0 {
                            *result |= attr;
                        } else {
                            *result &= !attr;
                        }
                    };

                    let state = unsafe { (*state_ptr).borrow() };
                    get_check(
                        state.chk_readonly,
                        FILE_ATTRIBUTE_READONLY.0,
                        &mut result_attr,
                    );
                    get_check(state.chk_hidden, FILE_ATTRIBUTE_HIDDEN.0, &mut result_attr);
                    get_check(state.chk_system, FILE_ATTRIBUTE_SYSTEM.0, &mut result_attr);
                    get_check(
                        state.chk_archive,
                        FILE_ATTRIBUTE_ARCHIVE.0,
                        &mut result_attr,
                    );

                    // Drop borrow to allow mutation
                    drop(state);
                    unsafe {
                        (*state_ptr).borrow_mut().result_attributes = Some(result_attr);
                    }
                    DialogHelper::restore_parent_and_close(window);
                } else if id == const_id::ID_CANCEL {
                    // Cancel
                    unsafe {
                        (*state_ptr).borrow_mut().result_attributes = None;
                    }
                    DialogHelper::restore_parent_and_close(window);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                DialogHelper::restore_parent_and_close(window);
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }
}
