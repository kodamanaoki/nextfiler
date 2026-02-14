use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH, HFONT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, SetFocus, VK_DOWN, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, CREATESTRUCTW, CallWindowProcW, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GWLP_USERDATA, GWLP_WNDPROC, GetParent, GetWindowLongPtrW, GetWindowTextLengthW,
    GetWindowTextW, HMENU, IDC_ARROW, LoadCursorW, RegisterClassW, SendMessageW, SetWindowLongPtrW,
    SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY,
    WM_KEYDOWN, WM_SETFONT, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP,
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
        default_path: &str,
        h_font: HFONT,
    ) -> anyhow::Result<Option<String>> {
        unsafe {
            let instance = GetModuleHandleW(None)
                .map_err(|e| anyhow::anyhow!("GetModuleHandleWに失敗しました: {}", e))?;
            let class_name = w!("FileOperationDialogClass");

            let wc = WNDCLASSW {
                hCursor: LoadCursorW(None, IDC_ARROW)
                    .map_err(|e| anyhow::anyhow!("LoadCursorWに失敗しました: {}", e))?,
                hInstance: instance.into(),
                lpszClassName: class_name,
                lpfnWndProc: Some(Self::wnd_proc),
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void),
                ..Default::default()
            };

            RegisterClassW(&wc);

            let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER;
            let ex_style = WINDOW_EX_STYLE::default();
            let (width, height) = DialogHelper::calculate_window_size(580, 110, style, ex_style);
            let (x, y) = DialogHelper::center_in_parent(self.parent, width, height);

            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();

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
            .map_err(|e| {
                let _ = Rc::from_raw(state_ptr);
                anyhow::anyhow!("CreateWindowExWに失敗しました: {}", e)
            })?;

            DialogHelper::run_modal_loop(self.parent, handle);

            let state = Rc::from_raw(state_ptr);
            Ok(state.borrow().result_path.clone())
        }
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
        let state_ptr = unsafe { Self::get_state_ptr(window) };
        if state_ptr.is_null() {
            unsafe {
                return DefWindowProcW(window, message, wparam, lparam);
            }
        }

        let old_proc = unsafe { (*state_ptr).borrow().edit_old_proc.unwrap_or(0) };

        if message == WM_KEYDOWN {
            let vk = wparam.0 as u16;
            if vk == VK_UP.0 || vk == VK_DOWN.0 {
                unsafe {
                    Self::handle_history_navigation(state_ptr, vk);
                }
                return LRESULT(0);
            } else if vk == VK_RETURN.0 {
                let parent = unsafe { GetParent(window) };
                if let Ok(p) = parent {
                    unsafe {
                        use crate::presentation::constants::id;
                        let _ = SendMessageW(
                            p,
                            WM_COMMAND,
                            Some(WPARAM(id::ID_OK as usize)),
                            Some(LPARAM(0)),
                        );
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

    unsafe fn handle_history_navigation(state_ptr: *const RefCell<DialogState>, vk: u16) {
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

        let text_to_set: Option<String> = unsafe {
            let mut state = (*state_ptr).borrow_mut();
            let registered = state.history_manager.get_registered();
            let history = state.history_manager.get_history();

            if vk == VK_DOWN.0 {
                if state.history_index < (history.len() as isize) - 1 {
                    state.history_index += 1;
                    history.get(state.history_index as usize).cloned()
                } else {
                    None
                }
            } else {
                if state.history_index > -1 {
                    state.history_index -= 1;
                    if state.history_index == -1 {
                        Some(state.temp_input.clone())
                    } else {
                        history.get(state.history_index as usize).cloned()
                    }
                } else {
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

        if let Some(text) = text_to_set {
            let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));
                let _ = SendMessageW(edit_handle, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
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

        let (edit_handle, initial_input) = match unsafe {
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

            // Subclass Edit Control
            SetWindowLongPtrW(edit_h, GWLP_USERDATA, state_ptr as isize);
            let old_proc = SetWindowLongPtrW(
                edit_h,
                GWLP_WNDPROC,
                (Self::edit_subclass_proc as *const () as usize) as isize,
            );
            state.edit_old_proc = Some(old_proc);

            Ok::<(HWND, String), anyhow::Error>((edit_h, state.initial_input.clone()))
        } {
            Ok(val) => val,
            Err(_) => return LRESULT(-1),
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
