use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GetMessageW, GetWindowRect, IDC_ARROW, LoadCursorW, MSG,
    RegisterClassW, SendMessageW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE,
    WM_COMMAND, WM_CREATE, WM_DESTROY, WM_KEYDOWN, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE,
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
}

pub struct PropertyDialog {
    parent: HWND,
}

impl PropertyDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(&self, file_name: &str, attributes: u32) -> Option<u32> {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class_name = w!("NextFilerPropertyDialog");

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
                hInstance: instance.into(),
                lpszClassName: class_name,
                lpfnWndProc: Some(Self::wnd_proc),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                    windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 as isize + 1,
                ),
                ..Default::default()
            };

            RegisterClassW(&wc);

            // Calculate center of parent
            let mut rect = RECT::default();
            let _ = GetWindowRect(self.parent, &mut rect);
            let p_width = rect.right - rect.left;
            let p_height = rect.bottom - rect.top;
            let width = 300;
            let height = 250;
            let x = rect.left + (p_width - width) / 2;
            let y = rect.top + (p_height - height) / 2;

            let title_str = crate::fl!("dialog-property-title", filename = file_name);
            let title_wide: Vec<u16> = title_str.encode_utf16().chain(std::iter::once(0)).collect();

            // Create state
            let state = Rc::new(RefCell::new(DialogState {
                window: HWND(0),
                chk_readonly: HWND(0),
                chk_hidden: HWND(0),
                chk_system: HWND(0),
                chk_archive: HWND(0),
                initial_attributes: attributes,
                result_attributes: None,
                file_name: file_name.to_string(),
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
                self.parent,
                None,
                instance,
                Some(state_ptr as *mut _),
            );

            if handle.0 == 0 {
                let _ = Rc::from_raw(state_ptr);
                return None;
            }

            // Disable parent
            EnableWindow(self.parent, false);

            // Message loop
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).into() {
                if message.message == WM_KEYDOWN && message.wParam.0 == VK_ESCAPE.0 as usize {
                    EnableWindow(self.parent, true);
                    SetFocus(self.parent);
                    let _ = DestroyWindow(handle);
                }
                TranslateMessage(&message);
                DispatchMessageW(&message);

                if !windows::Win32::UI::WindowsAndMessaging::IsWindow(handle).as_bool() {
                    break;
                }
            }

            // Enable parent
            EnableWindow(self.parent, true);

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

                let instance = GetModuleHandleW(None).unwrap();

                // Checkboxes
                let create_checkbox = |text: &str, y: i32, id: isize| -> HWND {
                    let text_wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("BUTTON"),
                        PCWSTR(text_wide.as_ptr()),
                        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                        20,
                        y,
                        200,
                        25,
                        window,
                        windows::Win32::UI::WindowsAndMessaging::HMENU(id),
                        instance,
                        None,
                    )
                };

                state.chk_readonly =
                    create_checkbox(&crate::fl!("dialog-property-readonly"), 20, 101);
                state.chk_hidden = create_checkbox(&crate::fl!("dialog-property-hidden"), 50, 102);
                state.chk_system = create_checkbox(&crate::fl!("dialog-property-system"), 80, 103);
                state.chk_archive =
                    create_checkbox(&crate::fl!("dialog-property-archive"), 110, 104);

                // Set initial state
                let set_check = |hwnd: HWND, attr: u32| {
                    let check = if (state.initial_attributes & attr) != 0 {
                        1
                    } else {
                        0
                    };
                    SendMessageW(hwnd, BM_SETCHECK, WPARAM(check), LPARAM(0));
                };

                set_check(state.chk_readonly, FILE_ATTRIBUTE_READONLY.0);
                set_check(state.chk_hidden, FILE_ATTRIBUTE_HIDDEN.0);
                set_check(state.chk_system, FILE_ATTRIBUTE_SYSTEM.0);
                set_check(state.chk_archive, FILE_ATTRIBUTE_ARCHIVE.0);

                // OK Button
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(
                        windows::core::HSTRING::from(&crate::fl!("dialog-property-ok")).as_ptr(),
                    ),
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                    80,
                    160,
                    80,
                    30,
                    window,
                    windows::Win32::UI::WindowsAndMessaging::HMENU(1),
                    instance,
                    None,
                );

                // Cancel Button
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(
                        windows::core::HSTRING::from(&crate::fl!("dialog-property-cancel"))
                            .as_ptr(),
                    ),
                    WS_CHILD | WS_VISIBLE,
                    180,
                    160,
                    80,
                    30,
                    window,
                    windows::Win32::UI::WindowsAndMessaging::HMENU(2),
                    instance,
                    None,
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
                    let id = (wparam.0 as u32) & 0xFFFF;

                    let restore_parent = || {
                        let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(window);
                        if parent.0 != 0 {
                            EnableWindow(parent, true);
                            SetFocus(parent);
                        }
                    };

                    if id == 1 {
                        // OK
                        let mut attributes: u32 = 0;
                        let state = (*state_ptr).borrow();

                        let is_checked = |hwnd: HWND| -> bool {
                            SendMessageW(hwnd, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 != 0
                        };

                        if is_checked(state.chk_readonly) {
                            attributes |= FILE_ATTRIBUTE_READONLY.0;
                        }
                        if is_checked(state.chk_hidden) {
                            attributes |= FILE_ATTRIBUTE_HIDDEN.0;
                        }
                        if is_checked(state.chk_system) {
                            attributes |= FILE_ATTRIBUTE_SYSTEM.0;
                        }
                        if is_checked(state.chk_archive) {
                            attributes |= FILE_ATTRIBUTE_ARCHIVE.0;
                        }

                        // Preserve other attributes?
                        // For simplicity we just toggle these 4.
                        // But usually GetFileAttributes returns others too (Directory, Normal, etc).
                        // We should probably keep other bits from initial_attributes,
                        // BUT we must filter out the 4 we are managing to avoid duplication logic.
                        let mask = FILE_ATTRIBUTE_READONLY.0
                            | FILE_ATTRIBUTE_HIDDEN.0
                            | FILE_ATTRIBUTE_SYSTEM.0
                            | FILE_ATTRIBUTE_ARCHIVE.0;
                        let preserved = state.initial_attributes & !mask;
                        attributes |= preserved;

                        // Drop the read borrow so we can borrow_mut below
                        drop(state);

                        (*state_ptr).borrow_mut().result_attributes = Some(attributes);
                        restore_parent();
                        let _ = DestroyWindow(window);
                    } else if id == 2 {
                        // Cancel
                        (*state_ptr).borrow_mut().result_attributes = None;
                        restore_parent();
                        let _ = DestroyWindow(window);
                    }
                    LRESULT(0)
                }
                WM_CLOSE => {
                    let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(window);
                    if parent.0 != 0 {
                        EnableWindow(parent, true);
                        SetFocus(parent);
                    }
                    let _ = DestroyWindow(window);
                    LRESULT(0)
                }
                WM_DESTROY => LRESULT(0),
                // Handle VK_RETURN to trigger OK
                WM_KEYDOWN => {
                    if wparam.0 == VK_RETURN.0 as usize {
                        SendMessageW(window, WM_COMMAND, WPARAM(1), LPARAM(0));
                        LRESULT(0)
                    } else {
                        DefWindowProcW(window, message, wparam, lparam)
                    }
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }
}
