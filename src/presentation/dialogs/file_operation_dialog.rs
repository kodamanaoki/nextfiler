use crate::application::history_manager::HistoryManager;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetFocus, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, ES_AUTOHSCROLL, GetMessageW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, IDC_ARROW, LoadCursorW, MSG, RegisterClassW, SendMessageW, SetWindowTextW,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY,
    WM_KEYDOWN, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

// Shared state for the dialog instance
struct DialogState {
    window: HWND,
    edit_handle: HWND,
    status_bar: HWND,
    edit_old_proc: Option<isize>,
    history_manager: Arc<HistoryManager>,
    result_path: Option<String>,
    history_index: isize, // -1 means current input, >= 0 means history index/registered
    initial_input: String,
    temp_input: String,   // To store what user typed before scrolling history
}

pub struct FileOperationDialog {
    parent: HWND,
    history_manager: Arc<HistoryManager>,
}

impl FileOperationDialog {
    pub fn new(parent: HWND, history_manager: Arc<HistoryManager>) -> Self {
        Self {
            parent,
            history_manager,
        }
    }

    pub fn show(&self, title: &str, default_path: &str) -> Option<String> {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class_name = w!("NextFilerDialog");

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
            let width = 500;
            let height = 180;
            let x = rect.left + (p_width - width) / 2;
            let y = rect.top + (p_height - height) / 2;

            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();

            // Create state
            let state = Rc::new(RefCell::new(DialogState {
                window: HWND(0),
                edit_handle: HWND(0),
                status_bar: HWND(0),
                edit_old_proc: None,
                history_manager: self.history_manager.clone(),
                result_path: None,
                history_index: -1,
                initial_input: default_path.to_string(),
                temp_input: default_path.to_string(),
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
                // Reconstruct Rc to drop it if creation failed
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
                
                // Check if window is destroyed
                if !windows::Win32::UI::WindowsAndMessaging::IsWindow(handle).as_bool() {
                    break;
                }
            }

            // Enable parent
            EnableWindow(self.parent, true);
            
            // Re-acquire Rc to get result
            let state = Rc::from_raw(state_ptr); // This balances the into_raw
            state.borrow().result_path.clone()
        }
    }
    
    unsafe extern "system" fn edit_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let state_ptr = unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                window,
                windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ) as *const RefCell<DialogState>
        };
        if state_ptr.is_null() {
            unsafe {
                return DefWindowProcW(window, message, wparam, lparam);
            }
        }

        // 1. Get old_proc properly (short borrow)
        let old_proc = unsafe { (*state_ptr).borrow().edit_old_proc.unwrap_or(0) };

        if message == WM_KEYDOWN {
            let vk = wparam.0 as u16;
            if vk == VK_UP.0 || vk == VK_DOWN.0 {
                
                // 2. Logic block: Determine what to do, without holding borrow during API calls if possible,
                // or release borrow before API calls.
                
                // Step A: Check if we need to save current input as temp.
                let (should_save_temp, edit_handle) = unsafe {
                    let state = (*state_ptr).borrow();
                    // If going down from initial state (-1), we need to save temp.
                    (vk == VK_DOWN.0 && state.history_index == -1, state.edit_handle)
                };

                if should_save_temp {
                    unsafe {
                        // API Call: GetWindowTextLength/W
                        let len = GetWindowTextLengthW(edit_handle);
                        let mut buffer = vec![0u16; (len + 1) as usize];
                        GetWindowTextW(edit_handle, &mut buffer);
                        let temp_text = String::from_utf16_lossy(&buffer[..len as usize]);
                        
                        // Update state
                        (*state_ptr).borrow_mut().temp_input = temp_text;
                    }
                }

                // Step B: Update index and decide what text to show.
                let text_to_set: Option<String> = {
                    let mut state = unsafe { (*state_ptr).borrow_mut() };
                    let registered = state.history_manager.get_registered();
                    let history = state.history_manager.get_history();

                    if vk == VK_DOWN.0 {
                        // Go into history
                        if state.history_index < (history.len() as isize) - 1 {
                            state.history_index += 1;
                            history.get(state.history_index as usize).cloned()
                        } else {
                            None
                        }
                    } else {
                        // UP
                        // Go into registered or back to current
                        if state.history_index > -1 {
                            state.history_index -= 1;
                            if state.history_index == -1 {
                                Some(state.temp_input.clone())
                            } else {
                                history.get(state.history_index as usize).cloned()
                            }
                        } else {
                            // Map negative index < -1 to registered
                            let reg_idx = (-state.history_index) - 2;
                            if (reg_idx as usize) < registered.len() {
                                state.history_index -= 1;
                                registered.get(reg_idx as usize).cloned()
                            } else {
                                None
                            }
                        }
                    }
                };

                // Step C: Apply text update (API Call)
                if let Some(text) = text_to_set {
                    let text_wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    unsafe {
                        let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));
                        SendMessageW(edit_handle, EM_SETSEL, WPARAM(0), LPARAM(-1));
                    }
                }
                
                return LRESULT(0);
            } else if vk == VK_RETURN.0 {
                unsafe {
                    // Handle Enter key -> Trigger OK button
                    let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(window);
                    if parent.0 != 0 {
                        SendMessageW(parent, WM_COMMAND, WPARAM(1), LPARAM(0));
                    }
                }
                return LRESULT(0);
            }
        }

        unsafe {
            if old_proc != 0 {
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
            } else {
                DefWindowProcW(window, message, wparam, lparam)
            }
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
            
                let (edit_handle, initial_input, _status_bar) = {
                    let mut state = (*state_ptr).borrow_mut();
                    state.window = window;

                    // Create Layout
                    // Edit Box
                    let edit_h = CreateWindowExW(
                        WINDOW_EX_STYLE(
                            windows::Win32::UI::WindowsAndMessaging::WS_EX_CLIENTEDGE.0,
                        ),
                        w!("EDIT"),
                        w!(""),
                        WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                        20,
                        20,
                        440,
                        25,
                        window,
                        None,
                        GetModuleHandleW(None).unwrap(),
                        None,
                    );
                    state.edit_handle = edit_h;

                    // Subclass Edit Control
                    windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                        edit_h,
                        windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                        state_ptr as isize,
                    );
                    let old_proc = windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                        edit_h,
                        windows::Win32::UI::WindowsAndMessaging::GWLP_WNDPROC,
                        (Self::edit_subclass_proc as usize) as isize,
                    );
                    state.edit_old_proc = Some(old_proc);

                    // Create Status Bar
                    let status_h = CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("msctls_statusbar32"),
                        w!(""),
                        WS_CHILD
                            | WS_VISIBLE
                            | WINDOW_STYLE(windows::Win32::UI::Controls::SBARS_SIZEGRIP),
                        0,
                        0,
                        0,
                        0,
                        window,
                        windows::Win32::UI::WindowsAndMessaging::HMENU(100),
                        GetModuleHandleW(None).unwrap(),
                        None,
                    );
                    state.status_bar = status_h;

                    (edit_h, state.initial_input.clone(), status_h)
                }; // Borrow dropped here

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
                    280,
                    80,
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
                    380,
                    80,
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

            // Do NOT borrow state here globally, as DefWindowProcW might re-enter.
            // let mut state = (*state_ptr).borrow_mut();

            match message {
                windows::Win32::UI::WindowsAndMessaging::WM_SIZE => {
                    let status_bar = (*state_ptr).borrow().status_bar;
                    let _ = SendMessageW(
                        status_bar,
                        windows::Win32::UI::WindowsAndMessaging::WM_SIZE,
                        wparam,
                        lparam,
                    );
                    LRESULT(0)
                }
                WM_COMMAND => {
                    let id = (wparam.0 as u32) & 0xFFFF;

                    // Helper to restore parent focus before destroy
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

                        (*state_ptr).borrow_mut().result_path = Some(result);
                        restore_parent();
                        let _ = DestroyWindow(window);
                    } else if id == 2 {
                        // Cancel
                        (*state_ptr).borrow_mut().result_path = None;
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
                WM_DESTROY => {
                    // Do NOT call PostQuitMessage(0) here, as it will close the entire application.
                    // The dialog loop checks IsWindow() and exits when window is destroyed.
                    LRESULT(0)
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }
}
