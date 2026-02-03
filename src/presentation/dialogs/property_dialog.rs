use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GetMessageW, GetWindowRect, HMENU, IDC_ARROW, LoadCursorW,
    MSG, RegisterClassW, SendMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_DESTROY, WM_KEYDOWN, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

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

    pub fn show(&self, file_name: &str, attributes: u32, h_font: HFONT) -> Option<u32> {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class_name = w!("NextFilerPropertyDialog");

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
                hInstance: instance.into(),
                lpszClassName: class_name,
                lpfnWndProc: Some(Self::wnd_proc),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                    (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void,
                ),
                ..Default::default()
            };

            RegisterClassW(&wc);

            // Calculate center of parent
            let mut rect = RECT::default();
            let _ = GetWindowRect(self.parent, &mut rect);
            let p_width = rect.right - rect.left;
            let p_height = rect.bottom - rect.top;
            let width = 320;
            let height = 250;
            let x = rect.left + (p_width - width) / 2;
            let y = rect.top + (p_height - height) / 2;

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
            .inspect_err(|_e| {
                let _ = Rc::from_raw(state_ptr);
            })
            .ok()?;

            // Disable parent
            let _ = EnableWindow(self.parent, false);

            // Message loop
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                if message.message == WM_KEYDOWN && message.wParam.0 == VK_ESCAPE.0 as usize {
                    let _ = EnableWindow(self.parent, true);
                    let _ = SetFocus(Some(self.parent));
                    let _ = DestroyWindow(handle);
                }
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);

                if !windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(handle)).as_bool() {
                    break;
                }
            }

            // Enable parent
            let _ = EnableWindow(self.parent, true);

            // Re-acquire Rc to get result
            let state = Rc::from_raw(state_ptr); // This balances the into_raw
            state.borrow().result_attributes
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

                let mut state = (*state_ptr).borrow_mut();
                state.window = window;

                let instance = Some(GetModuleHandleW(None).unwrap().into());

                // Checkboxes
                let create_checkbox = |text: &str, y: i32, id: isize| -> HWND {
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
                    .unwrap()
                };

                state.chk_readonly =
                    create_checkbox(&crate::fl!("dialog-property-readonly"), 20, 101);
                state.chk_hidden = create_checkbox(&crate::fl!("dialog-property-hidden"), 50, 102);
                state.chk_system = create_checkbox(&crate::fl!("dialog-property-system"), 80, 103);
                state.chk_archive =
                    create_checkbox(&crate::fl!("dialog-property-archive"), 110, 104);

                let w_font = WPARAM(state.h_font.0 as usize);
                let l_param = LPARAM(1);
                for &hwnd in &[
                    state.chk_readonly,
                    state.chk_hidden,
                    state.chk_system,
                    state.chk_archive,
                ] {
                    let _ = SendMessageW(hwnd, WM_SETFONT, Some(w_font), Some(l_param));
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
                let btn_ok = CreateWindowExW(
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
                    Some(HMENU(1_isize as *mut _)),
                    instance,
                    None,
                )
                .unwrap();
                let _ = SendMessageW(btn_ok, WM_SETFONT, Some(w_font), Some(l_param));

                // Cancel Button
                let btn_cancel = CreateWindowExW(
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
                    Some(HMENU(2_isize as *mut _)),
                    instance,
                    None,
                )
                .unwrap();
                let _ = SendMessageW(btn_cancel, WM_SETFONT, Some(w_font), Some(l_param));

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
                    let id = (wparam.0 as u32) & 0xFFFF;
                    if id == 1 {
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
                    } else if id == 2 {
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
