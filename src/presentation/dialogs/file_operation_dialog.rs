use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, DefWindowProcW, GWLP_USERDATA, GWLP_WNDPROC, GetPropW,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, SendMessageW, SetPropW,
    SetWindowLongPtrW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_KEYDOWN,
    WM_SETFONT, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU,
    WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::application::history_manager::HistoryManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

pub struct FileOperationDialog {
    parent: HWND,
    registered_folder_manager: Arc<RegisteredFolderManager>,
}

enum DialogMode {
    Normal,
    History { cursor: usize, saved_text: String },
    RegisteredFolder { cursor: usize, saved_text: String },
}

struct DialogState {
    window: HWND,
    edit_handle: HWND,
    edit_old_proc: Option<isize>,
    result_path: Option<String>,
    history: Vec<String>,
    mode: DialogMode,
    initial_input: String,
    h_font: HFONT,
    registered_folder_manager: Arc<RegisteredFolderManager>,
}

impl DialogState {
    unsafe fn get_state_ptr(window: HWND) -> *const RefCell<DialogState> {
        unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) as *const RefCell<DialogState> }
    }

    fn get_edit_text(edit_handle: HWND) -> String {
        unsafe {
            let len = GetWindowTextLengthW(edit_handle);
            let mut buffer = vec![0u16; (len + 1) as usize];
            let _ = GetWindowTextW(edit_handle, &mut buffer);
            String::from_utf16_lossy(&buffer[..len as usize])
        }
    }

    fn set_edit_text(edit_handle: HWND, text: &str) {
        let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(edit_handle, PCWSTR(text_wide.as_ptr()));
            let len = text.encode_utf16().count();
            let _ = SendMessageW(
                edit_handle,
                EM_SETSEL,
                Some(WPARAM(len)),
                Some(LPARAM(len as isize)),
            );
        }
    }

    unsafe extern "system" fn edit_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let parent_hwnd =
            unsafe { HWND(GetWindowLongPtrW(window, GWLP_USERDATA) as *mut std::ffi::c_void) };
        let state_ptr = unsafe { Self::get_state_ptr(parent_hwnd) };
        if state_ptr.is_null() {
            unsafe {
                return DefWindowProcW(window, message, wparam, lparam);
            }
        }

        let old_proc = unsafe { GetPropW(window, w!("old_proc")).0 as isize };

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

            if vk == VK_ESCAPE.0
                && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
            {
                let edit_handle = state.edit_handle;
                let saved = match &state.mode {
                    DialogMode::Normal => None,
                    DialogMode::History { saved_text, .. } => Some(saved_text.clone()),
                    DialogMode::RegisteredFolder { saved_text, .. } => Some(saved_text.clone()),
                };
                if let Some(text) = saved {
                    state.mode = DialogMode::Normal;
                    drop(state);
                    Self::set_edit_text(edit_handle, &text);
                    return LRESULT(0);
                }
            }

            if (vk == VK_UP.0 || vk == VK_DOWN.0)
                && let Ok(mut state) = unsafe { (*state_ptr).try_borrow_mut() }
            {
                let edit_handle = state.edit_handle;

                match &state.mode {
                    DialogMode::Normal => {
                        if vk == VK_UP.0 {
                            // 履歴モードへ遷移
                            if state.history.is_empty() {
                                return LRESULT(0);
                            }
                            let saved_text = Self::get_edit_text(edit_handle);
                            let first = state.history[0].clone();
                            state.mode = DialogMode::History {
                                cursor: 0,
                                saved_text,
                            };
                            drop(state);
                            Self::set_edit_text(edit_handle, &first);
                        } else {
                            // 登録フォルダーモードへ遷移
                            let folders = state.registered_folder_manager.get();
                            if folders.is_empty() {
                                return LRESULT(0);
                            }
                            let saved_text = Self::get_edit_text(edit_handle);
                            let first = folders[0].path.clone();
                            state.mode = DialogMode::RegisteredFolder {
                                cursor: 0,
                                saved_text,
                            };
                            drop(state);
                            Self::set_edit_text(edit_handle, &first);
                        }
                    }

                    DialogMode::History { cursor, saved_text } => {
                        let cursor = *cursor;
                        let saved_text = saved_text.clone();
                        let history_len = state.history.len();

                        if vk == VK_UP.0 {
                            // 古い履歴へ（末尾で停止）
                            if cursor + 1 < history_len {
                                let new_cursor = cursor + 1;
                                let path = state.history[new_cursor].clone();
                                state.mode = DialogMode::History {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::set_edit_text(edit_handle, &path);
                            }
                        } else {
                            // 新しい履歴へ、または Normal に戻る
                            if cursor == 0 {
                                state.mode = DialogMode::Normal;
                                drop(state);
                                Self::set_edit_text(edit_handle, &saved_text);
                            } else {
                                let new_cursor = cursor - 1;
                                let path = state.history[new_cursor].clone();
                                state.mode = DialogMode::History {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::set_edit_text(edit_handle, &path);
                            }
                        }
                    }

                    DialogMode::RegisteredFolder { cursor, saved_text } => {
                        let cursor = *cursor;
                        let saved_text = saved_text.clone();
                        let folders = state.registered_folder_manager.get();

                        if vk == VK_DOWN.0 {
                            // 次の登録フォルダーへ（末尾で停止）
                            if cursor + 1 < folders.len() {
                                let new_cursor = cursor + 1;
                                let path = folders[new_cursor].path.clone();
                                state.mode = DialogMode::RegisteredFolder {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::set_edit_text(edit_handle, &path);
                            }
                        } else {
                            // 前の登録フォルダーへ、または Normal に戻る
                            if cursor == 0 {
                                state.mode = DialogMode::Normal;
                                drop(state);
                                Self::set_edit_text(edit_handle, &saved_text);
                            } else {
                                let new_cursor = cursor - 1;
                                let path = folders[new_cursor].path.clone();
                                state.mode = DialogMode::RegisteredFolder {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::set_edit_text(edit_handle, &path);
                            }
                        }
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

    unsafe fn create_controls(window: HWND, h_font: HFONT) -> anyhow::Result<HWND> {
        let instance = unsafe {
            GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?
        };

        // Edit Box
        let edit_h = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0),
                w!("EDIT"),
                w!(""),
                WS_CHILD
                    | WS_VISIBLE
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
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = crate::fl!("label-edit-control"),
                    message = e.to_string()
                ))
            })?
        };

        unsafe {
            let _ = SendMessageW(
                edit_h,
                WM_SETFONT,
                Some(WPARAM(h_font.0 as usize)),
                Some(LPARAM(1)),
            );
        }

        use crate::presentation::constants::id;
        DialogHelper::apply_font_to_controls(window, &[id::ID_OK, id::ID_CANCEL], h_font);
        Ok(edit_h)
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (h_font, initial_input) = (self.h_font, self.initial_input.clone());

        let edit_h_res = unsafe { Self::create_controls(window, h_font) };
        let edit_h = match edit_h_res {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                return LRESULT(-1);
            }
        };

        self.window = window;
        self.edit_handle = edit_h;

        // Subclass Edit control
        let old_proc = unsafe {
            SetWindowLongPtrW(
                edit_h,
                GWLP_WNDPROC,
                Self::edit_subclass_proc as *const () as usize as isize,
            )
        };
        self.edit_old_proc = Some(old_proc);
        unsafe {
            let _ = SetPropW(
                edit_h,
                w!("old_proc"),
                Some(windows::Win32::Foundation::HANDLE(old_proc as *mut _)),
            );
            SetWindowLongPtrW(edit_h, GWLP_USERDATA, window.0 as isize);
        }

        // OK/Cancel Buttons
        if let Err(e) = DialogHelper::create_ok_cancel_buttons(window, 348, 65, 454, 65, h_font, 96)
        {
            log::error!("create_ok_cancel_buttons failed: {}", e);
            return LRESULT(-1);
        }

        let edit_handle = edit_h;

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

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        use crate::presentation::constants::id as const_id;

        if id == const_id::ID_OK {
            // OK
            let edit_handle = self.edit_handle;
            unsafe {
                let len = GetWindowTextLengthW(edit_handle);
                let mut buffer = vec![0u16; (len + 1) as usize];
                let _ = GetWindowTextW(edit_handle, &mut buffer);
                let result = String::from_utf16_lossy(&buffer[..len as usize]);

                self.result_path = Some(result);
                DialogHelper::restore_parent_and_close(window);
            }
        } else if id == const_id::ID_CANCEL {
            // Cancel
            self.result_path = None;
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }
}

impl FileOperationDialog {
    pub fn new(
        parent: HWND,
        _history_manager: Arc<HistoryManager>,
        registered_folder_manager: Arc<RegisteredFolderManager>,
    ) -> Self {
        Self {
            parent,
            registered_folder_manager,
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
            mode: DialogMode::Normal,
            initial_input: initial_path.to_string(),
            h_font,
            registered_folder_manager: self.registered_folder_manager.clone(),
        }));

        // Raw pointer to pass to CreateWindow
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: 580,
                height: 115,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi: 0,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        // Message loop
        DialogHelper::run_modal_loop(self.parent, handle);

        // Re-acquire Rc to get result
        let state = unsafe { Rc::from_raw(state_ptr) };
        let res = state.borrow().result_path.clone();
        Ok(res)
    }
}
