use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, CreateWindowExW, DefWindowProcW,
    DestroyWindow, HMENU, IDC_ARROW, LoadCursorW, RegisterClassW, SendMessageW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY, WNDCLASSW, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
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
        unsafe {
            let instance = GetModuleHandleW(None)
                .map_err(|e| anyhow::anyhow!("GetModuleHandleWに失敗しました: {}", e))?;
            let class_name = w!("NextFilerPropertyDialog");

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW)
                    .map_err(|e| anyhow::anyhow!("LoadCursorWに失敗しました: {}", e))?,
                hInstance: instance.into(),
                lpszClassName: class_name,
                lpfnWndProc: Some(Self::wnd_proc),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                    (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void,
                ),
                ..Default::default()
            };

            RegisterClassW(&wc);

            let (width, height) = (320, 250);
            let (x, y) = DialogHelper::center_in_parent(self.parent, width, height);

            let title_str = crate::fl!("dialog-property-title", filename = file_name);
            let title_wide: Vec<u16> = title_str.encode_utf16().chain(std::iter::once(0)).collect();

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

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                x,
                y,
                width,
                height,
                Some(self.parent),
                None,
                Some(instance.into()),
                Some(state_ptr as *mut _),
            )
            .map_err(|e| {
                let _ = Rc::from_raw(state_ptr);
                anyhow::anyhow!("CreateWindowExWに失敗しました: {}", e)
            })?;

            // Message loop
            DialogHelper::run_modal_loop(self.parent, handle);

            // Re-acquire Rc to get result
            let state = Rc::from_raw(state_ptr); // This balances the into_raw
            Ok(state.borrow().result_attributes)
        }
    }

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_CREATE {
            unsafe {
                let create_struct =
                    lparam.0 as *mut windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
                let state_ptr = (*create_struct).lpCreateParams as *const RefCell<DialogState>;
                windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                    window,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                    state_ptr as isize,
                );

                let instance_res = GetModuleHandleW(None)
                    .map_err(|e| anyhow::anyhow!("GetModuleHandleWに失敗しました: {}", e));

                let instance = match instance_res {
                    Ok(inst) => Some(inst.into()),
                    Err(e) => {
                        log::error!("{}", e);
                        return LRESULT(-1);
                    }
                };

                let mut state = (*state_ptr).borrow_mut();
                state.window = window;

                // Checkboxes
                let create_checkbox = |text: &str, y: i32, id: isize| -> anyhow::Result<HWND> {
                    let text_wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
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
                    .map_err(|e| anyhow::anyhow!("チェックボックスの作成に失敗しました: {}", e))
                };

                let chk_readonly =
                    create_checkbox(&crate::fl!("dialog-property-readonly"), 20, 101);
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
                    SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
                };

                set_check(state.chk_readonly, FILE_ATTRIBUTE_READONLY.0);
                set_check(state.chk_hidden, FILE_ATTRIBUTE_HIDDEN.0);
                set_check(state.chk_system, FILE_ATTRIBUTE_SYSTEM.0);
                set_check(state.chk_archive, FILE_ATTRIBUTE_ARCHIVE.0);

                // OK Button
                use crate::presentation::constants::id;
                let btn_ok_res = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(
                        windows::core::HSTRING::from(&crate::fl!("dialog-property-ok")).as_ptr(),
                    ),
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                    104,
                    150,
                    80,
                    30,
                    Some(window),
                    #[allow(unknown_lints, clippy::manual_dangling_ptr)]
                    Some(HMENU(id::ID_OK as isize as *mut _)),
                    instance,
                    None,
                );

                if btn_ok_res.is_err() {
                    return LRESULT(-1);
                }

                // Cancel Button
                let btn_cancel_res = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(
                        windows::core::HSTRING::from(&crate::fl!("dialog-property-cancel"))
                            .as_ptr(),
                    ),
                    WS_CHILD | WS_VISIBLE,
                    194,
                    150,
                    80,
                    30,
                    Some(window),
                    #[allow(unknown_lints, clippy::manual_dangling_ptr)]
                    Some(HMENU(id::ID_CANCEL as isize as *mut _)),
                    instance,
                    None,
                );

                if btn_cancel_res.is_err() {
                    return LRESULT(-1);
                }

                DialogHelper::apply_font_to_controls(
                    window,
                    &[id::ID_OK, id::ID_CANCEL, 101, 102, 103, 104],
                    state.h_font,
                );

                return LRESULT(0);
            }
        }

        unsafe {
            let state_ptr = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                window,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *const RefCell<DialogState>;

            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }

            match message {
                WM_COMMAND => {
                    let id = (wparam.0 & 0xFFFF) as i32;
                    use crate::presentation::constants::id;
                    if id == id::ID_OK {
                        // OK
                        let mut result_attr = (*state_ptr).borrow().initial_attributes;

                        let get_check = |hwnd: HWND, attr: u32, result: &mut u32| {
                            let check = SendMessageW(hwnd, BM_GETCHECK, None, None).0;
                            if check != 0 {
                                *result |= attr;
                            } else {
                                *result &= !attr;
                            }
                        };

                        let state = (*state_ptr).borrow();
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
                        (*state_ptr).borrow_mut().result_attributes = Some(result_attr);

                        let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(window);
                        if let Ok(p) = parent {
                            let _ = EnableWindow(p, true);
                            let _ = SetFocus(Some(p));
                        }
                        let _ = DestroyWindow(window);
                    } else if id == id::ID_CANCEL {
                        // Cancel
                        let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(window);
                        if let Ok(p) = parent {
                            let _ = EnableWindow(p, true);
                            let _ = SetFocus(Some(p));
                        }
                        (*state_ptr).borrow_mut().result_attributes = None;
                        let _ = DestroyWindow(window);
                    }
                    LRESULT(0)
                }
                WM_CLOSE => {
                    let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(window);
                    if let Ok(p) = parent {
                        let _ = EnableWindow(p, true);
                        let _ = SetFocus(Some(p));
                    }
                    let _ = DestroyWindow(window);
                    LRESULT(0)
                }
                WM_DESTROY => {
                    // Do NOT call PostQuitMessage(0) for dialogs
                    LRESULT(0)
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }
}
