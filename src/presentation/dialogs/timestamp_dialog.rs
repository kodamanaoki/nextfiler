use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::EM_LIMITTEXT;
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    ES_AUTOHSCROLL, GetMessageW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IDC_ARROW,
    LoadCursorW, MSG, RegisterClassW, SendMessageW, SetWindowTextW, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY, WM_KEYDOWN,
    WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

// Shared state for the dialog instance
struct DialogState {
    window: HWND,
    edit_handle: HWND,
    result_input: Option<String>,
    initial_input: String,
}

pub struct TimestampDialog {
    parent: HWND,
}

impl TimestampDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(&self, title: &str, initial_timestamp: &str) -> Option<String> {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class_name = w!("NextFilerTimestampDialog");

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
            let height = 150;
            let x = rect.left + (p_width - width) / 2;
            let y = rect.top + (p_height - height) / 2;

            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();

            // Create state
            let state = Rc::new(RefCell::new(DialogState {
                window: HWND(0),
                edit_handle: HWND(0),
                result_input: None,
                initial_input: initial_timestamp.to_string(),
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
            let state = Rc::from_raw(state_ptr);
            state.borrow().result_input.clone()
        }
    }

    unsafe extern "system" fn edit_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // Special handling for Enter key in Edit control
        if message == WM_KEYDOWN && wparam.0 == VK_RETURN.0 as usize {
            unsafe {
                let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(window);
                if parent.0 != 0 {
                    SendMessageW(parent, WM_COMMAND, WPARAM(1), LPARAM(0));
                }
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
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

                let (edit_handle, initial_input) = {
                    let mut state = (*state_ptr).borrow_mut();
                    state.window = window;

                    // Edit Box
                    let edit_h = CreateWindowExW(
                        WINDOW_EX_STYLE(
                            windows::Win32::UI::WindowsAndMessaging::WS_EX_CLIENTEDGE.0,
                        ),
                        w!("EDIT"),
                        w!(""),
                        WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                        20,
                        30,
                        240,
                        25,
                        window,
                        None,
                        GetModuleHandleW(None).unwrap(),
                        None,
                    );
                    state.edit_handle = edit_h;

                    // Subclass to handle Enter key
                    windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                        edit_h,
                        windows::Win32::UI::WindowsAndMessaging::GWLP_WNDPROC,
                        (Self::edit_subclass_proc as usize) as isize,
                    );

                    // Limit text length to 19 characters (YYYY-MM-DD HH:MM:SS)
                    let _ = SendMessageW(edit_h, EM_LIMITTEXT, WPARAM(19), LPARAM(0));

                    (edit_h, state.initial_input.clone())
                };

                // Set initial text
                let text_wide: Vec<u16> = initial_input
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));

                // Select all
                let _ = SendMessageW(edit_handle, EM_SETSEL, WPARAM(0), LPARAM(-1));

                // OK Button
                let _ = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    w!("OK"),
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                    50,
                    70,
                    80,
                    30,
                    window,
                    windows::Win32::UI::WindowsAndMessaging::HMENU(1),
                    GetModuleHandleW(None).unwrap(),
                    None,
                );

                // Cancel Button
                let _ = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    w!("Cancel"),
                    WS_CHILD | WS_VISIBLE,
                    150,
                    70,
                    80,
                    30,
                    window,
                    windows::Win32::UI::WindowsAndMessaging::HMENU(2),
                    GetModuleHandleW(None).unwrap(),
                    None,
                );

                // Set Focus to Edit
                let _ = SetFocus(edit_handle);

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
                        let edit_handle = (*state_ptr).borrow().edit_handle;

                        let len = GetWindowTextLengthW(edit_handle);
                        let mut buffer = vec![0u16; (len + 1) as usize];
                        GetWindowTextW(edit_handle, &mut buffer);
                        let result = String::from_utf16_lossy(&buffer[..len as usize]);

                        (*state_ptr).borrow_mut().result_input = Some(result);
                        restore_parent();
                        let _ = DestroyWindow(window);
                    } else if id == 2 {
                        // Cancel
                        (*state_ptr).borrow_mut().result_input = None;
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
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }
}
