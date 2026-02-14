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
    BS_DEFPUSHBUTTON, CREATESTRUCTW, CallWindowProcW, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GWLP_USERDATA, GWLP_WNDPROC, GetParent, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowTextW, HMENU, SendMessageW, SetWindowLongPtrW, SetWindowTextW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY, WM_KEYDOWN, WM_SETFONT, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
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
    result_path: Option<String>,
    history: Vec<String>,
    history_index: isize,
    temp_input: String,
    initial_input: String,
    h_font: HFONT,
}

impl FileOperationDialog {
    pub fn new(parent: HWND, history_manager: Arc<HistoryManager>) -> Self {
        Self {
            parent,
            history_manager,
        }
    }

    pub fn show(
        &self,
        title: &str,
        initial_path: &str,
        history: Vec<String>,
        h_font: HFONT,
    ) -> anyhow::Result<Option<String>> {
        let class_name = w!("NextFilerFileOperationDialog");

        // Create state
        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            edit_handle: HWND(std::ptr::null_mut()),
            edit_old_proc: None,
            result_path: None,
            history,
            history_index: -1,
            temp_input: initial_path.to_string(),
            initial_input: initial_path.to_string(),
            h_font,
        }));

        // Raw pointer to pass to CreateWindow
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: 500,
                height: 120,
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
        Ok(state.borrow().result_path.clone())
    }

    unsafe fn get_state_ptr(window: HWND) -> *const RefCell<DialogState> {
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<DialogState> }
    }

    unsafe extern "system" fn edit_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let parent_hwnd = unsafe { HWND(GetWindowLongPtrW(window, GWLP_USERDATA) as *mut _) };
        let state_ptr = unsafe { Self::get_state_ptr(parent_hwnd) };
        if state_ptr.is_null() {
            unsafe {
                return DefWindowProcW(window, message, wparam, lparam);
            }
        }

        let old_proc = unsafe { (*state_ptr).borrow().edit_old_proc.unwrap_or(0) };

        if message == WM_KEYDOWN {
            let vk = wparam.0 as u16;

            if vk == VK_RETURN.0 {
                unsafe {
                    let _ = SendMessageW(
                        parent_hwnd,
                        WM_COMMAND,
                        Some(WPARAM(crate::presentation::constants::id::ID_OK as usize)),
                        Some(LPARAM(0)),
                    );
                }
                return LRESULT(0);
            }

            if vk == VK_UP.0 || vk == VK_DOWN.0 {
                let (should_save_temp, edit_handle) = unsafe {
                    let state = (*state_ptr).borrow();
                    (
                        vk == VK_DOWN.0 && state.history_index == -1,
                        state.edit_handle,
                    )
                };

                if should_save_temp {
                    unsafe {
                        let len = GetWindowTextLengthW(edit_handle);
                        let mut buffer = vec![0u16; (len + 1) as usize];
                        let _ = GetWindowTextW(edit_handle, &mut buffer);
                        let temp_text = String::from_utf16_lossy(&buffer[..len as usize]);
                        (*state_ptr).borrow_mut().temp_input = temp_text;
                    }
                }

                let text_to_set = {
                    let mut state = unsafe { (*state_ptr).borrow_mut() };
                    let history_len = state.history.len() as isize;
                    if vk == VK_DOWN.0 {
                        if state.history_index < history_len - 1 {
                            state.history_index += 1;
                            state.history.get(state.history_index as usize).cloned()
                        } else {
                            None
                        }
                    } else if state.history_index > -1 {
                        state.history_index -= 1;
                        if state.history_index == -1 {
                            Some(state.temp_input.clone())
                        } else {
                            state.history.get(state.history_index as usize).cloned()
                        }
                    } else if !state.history.is_empty() {
                        state.history_index = history_len - 1;
                        state.history.get(state.history_index as usize).cloned()
                    } else {
                        None
                    }
                };

                if let Some(text) = text_to_set {
                    let text_wide: Vec<u16> =
                        text.encode_utf16().chain(std::iter::once(0)).collect();
                    unsafe {
                        let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));
                        let _ = SendMessageW(
                            edit_handle,
                            EM_SETSEL,
                            Some(WPARAM(text.encode_utf16().count())),
                            Some(LPARAM(text.encode_utf16().count() as isize)),
                        );
                    }
                }
                return LRESULT(0);
            }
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

    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match message {
            WM_CREATE => unsafe { Self::on_create(window, lparam) },
            WM_COMMAND => unsafe { Self::on_command(window, wparam) },
            WM_CLOSE => unsafe { Self::on_close(window) },
            WM_DESTROY => LRESULT(0),
            _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
        }
    }

    unsafe fn on_create(window: HWND, lparam: LPARAM) -> LRESULT {
        let create_struct = lparam.0 as *mut CREATESTRUCTW;
        let state_ptr = unsafe { (*create_struct).lpCreateParams as *const RefCell<DialogState> };
        unsafe {
            SetWindowLongPtrW(window, GWLP_USERDATA, state_ptr as isize);
        }

        let (edit_handle, initial_input) = unsafe {
            let mut state = (*state_ptr).borrow_mut();
            state.window = window;

            let edit_h_res = Self::create_controls(window, state.h_font);
            let edit_h = match edit_h_res {
                Ok(h) => h,
                Err(e) => {
                    log::error!("create_controls failed: {}", e);
                    return LRESULT(-1);
                }
            };
            state.edit_handle = edit_h;

            // Subclass Edit control
            let old_proc = SetWindowLongPtrW(
                edit_h,
                GWLP_WNDPROC,
                Self::edit_subclass_proc as *const () as usize as isize,
            );
            state.edit_old_proc = Some(old_proc);
            SetWindowLongPtrW(edit_h, GWLP_USERDATA, window.0 as isize);

            // OK/Cancel Buttons
            if let Err(e) =
                DialogHelper::create_ok_cancel_buttons(window, 380, 65, 470, 65, state.h_font)
            {
                log::error!("create_ok_cancel_buttons failed: {}", e);
                return LRESULT(-1);
            }

            (edit_h, state.initial_input.clone())
        };

        let text_wide: Vec<u16> = initial_input
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));
            let _ = SendMessageW(edit_handle, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            let _ = SetFocus(Some(edit_handle));
        }

        LRESULT(0)
    }

    unsafe fn create_controls(window: HWND, h_font: HFONT) -> anyhow::Result<HWND> {
        let instance = unsafe {
            GetModuleHandleW(None)
                .map_err(|e| anyhow::anyhow!("GetModuleHandleWに失敗しました: {}", e))?
        };

        // Edit Box
        let edit_h = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0),
                w!("EDIT"),
                w!(""),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_BORDER
                    | WINDOW_STYLE(windows::Win32::UI::WindowsAndMessaging::ES_AUTOHSCROLL as u32),
                30,
                20,
                520,
                30,
                Some(window),
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| anyhow::anyhow!("Editコントロールの作成に失敗しました: {}", e))?
        };

        unsafe {
            let _ = SendMessageW(
                edit_h,
                WM_SETFONT,
                Some(WPARAM(h_font.0 as usize)),
                Some(LPARAM(1)),
            );
        }

        // OK Button
        unsafe {
            use crate::presentation::constants::id;
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(windows::core::HSTRING::from(&crate::fl!("dialog-property-ok")).as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                380,
                65,
                80,
                30,
                Some(window),
                #[allow(clippy::manual_dangling_ptr)]
                Some(HMENU(id::ID_OK as isize as *mut _)),
                Some(instance.into()),
                None,
            );
        }

        // Cancel Button
        unsafe {
            use crate::presentation::constants::id;
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(
                    windows::core::HSTRING::from(&crate::fl!("dialog-property-cancel")).as_ptr(),
                ),
                WS_CHILD | WS_VISIBLE,
                470,
                65,
                80,
                30,
                Some(window),
                #[allow(clippy::manual_dangling_ptr)]
                Some(HMENU(id::ID_CANCEL as isize as *mut _)),
                Some(instance.into()),
                None,
            );
        }

        use crate::presentation::constants::id;
        DialogHelper::apply_font_to_controls(window, &[id::ID_OK, id::ID_CANCEL], h_font);
        Ok(edit_h)
    }

    unsafe fn on_command(window: HWND, wparam: WPARAM) -> LRESULT {
        let id = (wparam.0 & 0xFFFF) as i32;
        let state_ptr = unsafe { Self::get_state_ptr(window) };
        if state_ptr.is_null() {
            return LRESULT(0);
        }

        use crate::presentation::constants::id;

        if id == id::ID_OK {
            // OK
            let edit_handle = unsafe { (*state_ptr).borrow().edit_handle };
            unsafe {
                let len = GetWindowTextLengthW(edit_handle);
                let mut buffer = vec![0u16; (len + 1) as usize];
                let _ = GetWindowTextW(edit_handle, &mut buffer);
                let result = String::from_utf16_lossy(&buffer[..len as usize]);

                (*state_ptr).borrow_mut().result_path = Some(result);
                Self::restore_parent_and_close(window);
            }
        } else if id == id::ID_CANCEL {
            // Cancel
            unsafe {
                (*state_ptr).borrow_mut().result_path = None;
            }
            unsafe {
                Self::restore_parent_and_close(window);
            }
        }
        LRESULT(0)
    }

    unsafe fn on_close(window: HWND) -> LRESULT {
        unsafe {
            Self::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    unsafe fn restore_parent_and_close(window: HWND) {
        let parent = unsafe { GetParent(window) };
        if let Ok(p) = parent {
            unsafe {
                let _ = EnableWindow(p, true);
                // let _ = SetFocus(Some(p));
            }
        }
        unsafe {
            let _ = DestroyWindow(window);
        }
    }
}
