use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetFocus, VK_DOWN, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, CallWindowProcW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GetWindowTextLengthW, GetWindowTextW, HMENU, IDC_ARROW, LoadCursorW, RegisterClassW,
    SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE,
    WM_DESTROY, WM_KEYDOWN, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::application::history_manager::HistoryManager;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use std::sync::Arc;

pub struct FileOperationDialog {
    parent: HWND,
    history_manager: Arc<HistoryManager>,
}

struct DialogState {
    window: HWND,
    edit_handle: HWND,

    edit_old_proc: Option<isize>,
    history_manager: Arc<HistoryManager>,
    result_path: Option<String>,
    history_index: isize,
    initial_input: String,
    temp_input: String,
    h_font: HFONT,
}

// No custom Drop implementation needed, h_font is managed by the caller

impl FileOperationDialog {
    pub fn new(parent: HWND, history_manager: Arc<HistoryManager>) -> Self {
        Self {
            parent,
            history_manager,
        }
    }

    pub fn show(&self, title: &str, default_path: &str, h_font: HFONT) -> Option<String> {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class_name = w!("FileOperationDialogClass");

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

            let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER;
            let ex_style = WINDOW_EX_STYLE::default();
            // Client area width: EditBox(x=30, width=520) -> Right margin 30 = 580
            // Client area height: EditBox(20+30) + Margin(15) + Button(30) + Margin(15) = 110
            let (width, height) = DialogHelper::calculate_window_size(580, 110, style, ex_style);
            let (x, y) = DialogHelper::center_in_parent(self.parent, width, height);

            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();

            // Create state
            let state = Rc::new(RefCell::new(DialogState {
                window: HWND(std::ptr::null_mut()),
                edit_handle: HWND(std::ptr::null_mut()),

                edit_old_proc: None,
                history_manager: self.history_manager.clone(),
                result_path: None,
                history_index: -1,
                initial_input: default_path.to_string(),
                temp_input: default_path.to_string(),
                h_font,
            }));
            // Raw pointer to pass to CreateWindow
            let state_ptr = Rc::into_raw(state.clone());

            let handle = CreateWindowExW(
                ex_style,
                class_name,
                PCWSTR(title_wide.as_ptr()),
                style,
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

            // Message loop
            DialogHelper::run_modal_loop(self.parent, handle);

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

                let (should_save_temp, edit_handle) = unsafe {
                    let state = (*state_ptr).borrow();
                    // If going down from initial state (-1), we need to save temp.
                    (
                        vk == VK_DOWN.0 && state.history_index == -1,
                        state.edit_handle,
                    )
                };

                if should_save_temp {
                    unsafe {
                        // API Call: GetWindowTextLength/W
                        let len = GetWindowTextLengthW(edit_handle);
                        let mut buffer = vec![0u16; (len + 1) as usize];
                        let _ = GetWindowTextW(edit_handle, &mut buffer);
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
                        let _ =
                            SendMessageW(edit_handle, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                    }
                }

                return LRESULT(0);
            } else if vk == VK_RETURN.0 {
                unsafe {
                    // Handle Enter key -> Trigger OK button
                    let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(window);
                    if let Ok(p) = parent {
                        let _ = SendMessageW(p, WM_COMMAND, Some(WPARAM(1)), Some(LPARAM(0)));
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

                let (edit_handle, initial_input) = {
                    let mut state = (*state_ptr).borrow_mut();
                    state.window = window;

                    let instance = Some(GetModuleHandleW(None).unwrap().into());

                    // Create Layout
                    // Edit Box
                    let edit_h = CreateWindowExW(
                        WINDOW_EX_STYLE(
                            windows::Win32::UI::WindowsAndMessaging::WS_EX_CLIENTEDGE.0,
                        ),
                        w!("EDIT"),
                        w!(""),
                        WS_CHILD
                            | WS_VISIBLE
                            | WS_BORDER
                            | WINDOW_STYLE(
                                windows::Win32::UI::WindowsAndMessaging::ES_AUTOHSCROLL as u32,
                            ),
                        30,
                        20,
                        520,
                        30,
                        Some(window),
                        None,
                        instance,
                        None,
                    )
                    .unwrap();
                    state.edit_handle = edit_h;

                    // Create Font - REMOVED: Using passed font
                    let h_font = state.h_font;

                    // Apply font to edit
                    SendMessageW(
                        edit_h,
                        WM_SETFONT,
                        Some(WPARAM(h_font.0 as usize)),
                        Some(LPARAM(1)),
                    );

                    // Subclass Edit Control
                    windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                        edit_h,
                        windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                        state_ptr as isize,
                    );
                    let old_proc = windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                        edit_h,
                        windows::Win32::UI::WindowsAndMessaging::GWLP_WNDPROC,
                        (Self::edit_subclass_proc as *const () as usize) as isize,
                    );
                    state.edit_old_proc = Some(old_proc);

                    (edit_h, state.initial_input.clone())
                }; // Borrow dropped here

                // Set initial text
                let text_wide: Vec<u16> = initial_input
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));

                // Select all
                let _ = SendMessageW(edit_handle, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));

                let instance = Some(GetModuleHandleW(None).unwrap().into());

                // OK Button
                let _ = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    w!("OK"),
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                    380,
                    65,
                    80,
                    30,
                    Some(window),
                    #[allow(unknown_lints, clippy::manual_dangling_ptr)]
                    Some(HMENU(1_isize as *mut _)),
                    instance,
                    None,
                );

                // Cancel Button
                let _ = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    w!("Cancel"),
                    WS_CHILD | WS_VISIBLE,
                    470,
                    65,
                    80,
                    30,
                    Some(window),
                    #[allow(unknown_lints, clippy::manual_dangling_ptr)]
                    Some(HMENU(2_isize as *mut _)),
                    instance,
                    None,
                );

                let h_font = (*state_ptr).borrow().h_font;
                DialogHelper::apply_font_to_controls(window, &[1, 2], h_font);

                // Set Focus to Edit
                let _ = SetFocus(Some(edit_handle));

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
                windows::Win32::UI::WindowsAndMessaging::WM_SIZE => LRESULT(0),
                WM_COMMAND => {
                    let id = (wparam.0 as u32) & 0xFFFF;

                    // Helper to restore parent focus before destroy
                    let restore_parent = || {
                        let parent = windows::Win32::UI::WindowsAndMessaging::GetParent(window);
                        if let Ok(p) = parent {
                            let _ = EnableWindow(p, true);
                            let _ = SetFocus(Some(p));
                        }
                    };

                    if id == 1 {
                        // OK
                        let edit_handle = (*state_ptr).borrow().edit_handle;

                        let len = GetWindowTextLengthW(edit_handle);
                        let mut buffer = vec![0u16; (len + 1) as usize];
                        let _ = GetWindowTextW(edit_handle, &mut buffer);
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
                    if let Ok(p) = parent {
                        let _ = EnableWindow(p, true);
                        let _ = SetFocus(Some(p));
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
