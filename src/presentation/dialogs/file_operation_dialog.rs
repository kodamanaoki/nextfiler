use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, GWLP_USERDATA, GWLP_WNDPROC, GetDlgItem, GetPropW,
    GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, MoveWindow, SendMessageW, SetPropW,
    SetWindowLongPtrW, SetWindowPos, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND,
    WM_KEYDOWN, WM_SETFONT, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::application::history_manager::HistoryManager;
use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::dialogs::control_builder::ControlBuilder;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

// レイアウト定数（96 DPI 基準）
const DIALOG_WIDTH: i32 = 480;
const DIALOG_MARGIN_X: i32 = 12;
const EDIT_Y: i32 = 15;
const EDIT_H: i32 = 24;
const SEPARATOR_GAP: i32 = 12;
const BUTTON_TOP_MARGIN: i32 = 12;
const BUTTON_HEIGHT: i32 = 30;
const BUTTON_BOTTOM_MARGIN: i32 = 12;

// 導出定数
// EDIT_BOTTOM = EDIT_Y + EDIT_H = 39
// button_area_top = EDIT_BOTTOM + SEPARATOR_GAP = 51
// BUTTON_Y = button_area_top + BUTTON_TOP_MARGIN = 63
// DIALOG_HEIGHT = button_area_top + BUTTON_TOP_MARGIN + BUTTON_HEIGHT + BUTTON_BOTTOM_MARGIN = 105
const BUTTON_AREA_TOP_96: i32 = EDIT_Y + EDIT_H + SEPARATOR_GAP; // 51
const BUTTON_Y_96: i32 = BUTTON_AREA_TOP_96 + BUTTON_TOP_MARGIN; // 63
const DIALOG_HEIGHT: i32 =
    BUTTON_AREA_TOP_96 + BUTTON_TOP_MARGIN + BUTTON_HEIGHT + BUTTON_BOTTOM_MARGIN; // 105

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
    owned_font: Option<HFONT>,
    dpi: u32,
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
                            let first_display =
                                VirtualPath::from_string(&first).address_bar_path();
                            state.mode = DialogMode::History {
                                cursor: 0,
                                saved_text,
                            };
                            drop(state);
                            Self::set_edit_text(edit_handle, &first_display);
                        } else {
                            // 登録フォルダーモードへ遷移
                            let folders = state.registered_folder_manager.get();
                            if folders.is_empty() {
                                return LRESULT(0);
                            }
                            let saved_text = Self::get_edit_text(edit_handle);
                            let first = folders[0].path.clone();
                            let first_display =
                                VirtualPath::from_string(&first).address_bar_path();
                            state.mode = DialogMode::RegisteredFolder {
                                cursor: 0,
                                saved_text,
                            };
                            drop(state);
                            Self::set_edit_text(edit_handle, &first_display);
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
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::History {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::set_edit_text(edit_handle, &display);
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
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::History {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::set_edit_text(edit_handle, &display);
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
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::RegisteredFolder {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::set_edit_text(edit_handle, &display);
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
                                let display = VirtualPath::from_string(&path).address_bar_path();
                                state.mode = DialogMode::RegisteredFolder {
                                    cursor: new_cursor,
                                    saved_text,
                                };
                                drop(state);
                                Self::set_edit_text(edit_handle, &display);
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

    unsafe fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<HWND> {
        let s = |v: i32| v * dpi as i32 / 96;

        // Edit Box（幅は DIALOG_WIDTH - DIALOG_MARGIN_X * 2 を個別スケールで計算）
        let edit_w = s(DIALOG_WIDTH) - s(DIALOG_MARGIN_X) * 2;
        let edit_h = ControlBuilder::new(window, dpi)
            .class(windows::core::w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(
                WS_CHILD
                    | WS_VISIBLE
                    | WINDOW_STYLE(windows::Win32::UI::WindowsAndMessaging::ES_AUTOHSCROLL as u32),
            )
            .rect_raw(s(DIALOG_MARGIN_X), s(EDIT_Y), edit_w, s(EDIT_H))
            .build()?;

        unsafe {
            let _ = SendMessageW(
                edit_h,
                WM_SETFONT,
                Some(WPARAM(h_font.0 as usize)),
                Some(LPARAM(1)),
            );
        }

        use crate::presentation::constants::id;

        // OK/Cancel Buttons（右揃え）
        let x_positions = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH), 2, dpi);
        let button_y = s(BUTTON_Y_96);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_positions[0],
            button_y,
            x_positions[1],
            button_y,
            h_font,
            dpi,
        )?;

        DialogHelper::apply_font_to_controls(window, &[id::ID_OK, id::ID_CANCEL], h_font);
        Ok(edit_h)
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (h_font, initial_input, dpi) = (self.h_font, self.initial_input.clone(), self.dpi);

        let edit_h_res = unsafe { Self::create_controls(window, h_font, dpi) };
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

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let s = |v: i32| v * new_dpi as i32 / 96;

        unsafe {
            use crate::presentation::constants::id as const_id;

            // ダイアログ本体を推奨サイズ・位置へ移動
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
                    0x0004 | 0x0010, // SWP_NOZORDER | SWP_NOACTIVATE
                ),
            );

            // フォントを新 DPI サイズで再生成して全コントロールへ適用
            if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
                if let Some(old) = self.owned_font.take() {
                    let _ = DeleteObject(old.into());
                }
                self.owned_font = Some(new_font);
                self.h_font = new_font;
                DialogHelper::apply_font_to_controls(
                    window,
                    &[const_id::ID_OK, const_id::ID_CANCEL],
                    new_font,
                );
                // EditBox にもフォントを適用する
                let _ = SendMessageW(
                    self.edit_handle,
                    WM_SETFONT,
                    Some(WPARAM(new_font.0 as usize)),
                    Some(LPARAM(1)),
                );
            }

            // EditBox を再配置（GWLP_USERDATA には親 HWND が格納されているので触らない）
            let _ = MoveWindow(
                self.edit_handle,
                s(DIALOG_MARGIN_X),
                s(EDIT_Y),
                s(DIALOG_WIDTH) - s(DIALOG_MARGIN_X) * 2,
                s(EDIT_H),
                true,
            );

            // OK/Cancel ボタンを再配置
            let button_y = s(BUTTON_Y_96);
            let btn_w = new_dpi as i32; // dialog_helper::BUTTON_WIDTH (96) * new_dpi / 96
            let btn_h = s(BUTTON_HEIGHT);
            let x_positions = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH), 2, new_dpi);

            if let Ok(ok_btn) = GetDlgItem(Some(window), const_id::ID_OK) {
                let _ = MoveWindow(ok_btn, x_positions[0], button_y, btn_w, btn_h, true);
            }
            if let Ok(cancel_btn) = GetDlgItem(Some(window), const_id::ID_CANCEL) {
                let _ = MoveWindow(cancel_btn, x_positions[1], button_y, btn_w, btn_h, true);
            }

            let _ = InvalidateRect(Some(window), None, true);
        }
        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        use crate::presentation::constants::id as const_id;

        if id == const_id::ID_OK {
            // 履歴/登録フォルダー循環中は nav_path（display_path 形式）を返す
            let result = match &self.mode {
                DialogMode::History { cursor, .. } => self
                    .history
                    .get(*cursor)
                    .cloned()
                    .unwrap_or_else(|| Self::get_edit_text(self.edit_handle)),
                DialogMode::RegisteredFolder { cursor, .. } => self
                    .registered_folder_manager
                    .get()
                    .get(*cursor)
                    .map(|f| f.path.clone())
                    .unwrap_or_else(|| Self::get_edit_text(self.edit_handle)),
                DialogMode::Normal => Self::get_edit_text(self.edit_handle),
            };
            self.result_path = Some(result);
            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            // Cancel
            self.result_path = None;
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        let s = |v: i32| v * self.dpi as i32 / 96;
        Some(s(BUTTON_AREA_TOP_96)) // s(51)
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

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let scale = |v: i32| v * dpi as i32 / 96;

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
            owned_font: None,
            dpi,
            registered_folder_manager: self.registered_folder_manager.clone(),
        }));

        // Raw pointer to pass to CreateWindow
        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title,
                width: scale(DIALOG_WIDTH),
                height: scale(DIALOG_HEIGHT),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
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
