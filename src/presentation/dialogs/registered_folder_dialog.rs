use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_CONTROL, VK_DOWN, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, CreateWindowExW, GWLP_WNDPROC, GetDlgItem, GetParent, GetPropW, HMENU,
    LB_ADDSTRING, LB_GETCURSEL, LB_RESETCONTENT, LB_SETCURSEL, SendMessageW, SetPropW,
    SetWindowLongPtrW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
    WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

const ID_LISTBOX: i32 = 101;
const ID_BTN_GO: i32 = 102;
const ID_BTN_DELETE: i32 = 103;
const ID_BTN_CLOSE: i32 = 104;
const ID_BTN_MOVE_UP: i32 = 105;
const ID_BTN_MOVE_DOWN: i32 = 106;

pub struct RegisteredFolderDialog {
    parent: HWND,
}

struct DialogState {
    result: Option<String>,
    changed: bool,
    manager: Arc<RegisteredFolderManager>,
    h_font: HFONT,
}

impl DialogState {
    unsafe fn create_controls(
        window: HWND,
        manager: &RegisteredFolderManager,
        h_font: HFONT,
    ) -> anyhow::Result<()> {
        let instance = unsafe {
            GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?
        };

        // ListBox
        let listbox = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0),
                w!("LISTBOX"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(0x0100), // LBS_NOTIFY
                12,
                12,
                416,
                200,
                Some(window),
                Some(HMENU(ID_LISTBOX as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "listbox",
                    message = e.to_string()
                ))
            })?
        };

        // Populate listbox
        Self::populate_listbox(listbox, manager);

        // ボタン: 移動
        let go_label = crate::fl!("dialog-registered-folders-btn-go");
        let go_wide: Vec<u16> = go_label.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(go_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                12,
                224,
                84,
                28,
                Some(window),
                Some(HMENU(ID_BTN_GO as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "go button",
                    message = e.to_string()
                ))
            })?
        };

        // ボタン: 削除
        let delete_label = crate::fl!("dialog-registered-folders-btn-delete");
        let delete_wide: Vec<u16> = delete_label
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(delete_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                104,
                224,
                84,
                28,
                Some(window),
                Some(HMENU(ID_BTN_DELETE as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "delete button",
                    message = e.to_string()
                ))
            })?
        };

        // ボタン: 上へ
        let up_label = crate::fl!("dialog-registered-folders-btn-up");
        let up_wide: Vec<u16> = up_label.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(up_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                200,
                224,
                40,
                28,
                Some(window),
                Some(HMENU(ID_BTN_MOVE_UP as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "move up button",
                    message = e.to_string()
                ))
            })?
        };

        // ボタン: 下へ
        let down_label = crate::fl!("dialog-registered-folders-btn-down");
        let down_wide: Vec<u16> = down_label
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(down_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                248,
                224,
                40,
                28,
                Some(window),
                Some(HMENU(ID_BTN_MOVE_DOWN as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "move down button",
                    message = e.to_string()
                ))
            })?
        };

        // ボタン: 閉じる
        let close_label = crate::fl!("dialog-registered-folders-btn-close");
        let close_wide: Vec<u16> = close_label
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(close_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                344,
                224,
                84,
                28,
                Some(window),
                Some(HMENU(ID_BTN_CLOSE as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "close button",
                    message = e.to_string()
                ))
            })?
        };

        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_LISTBOX,
                ID_BTN_GO,
                ID_BTN_DELETE,
                ID_BTN_MOVE_UP,
                ID_BTN_MOVE_DOWN,
                ID_BTN_CLOSE,
            ],
            h_font,
        );

        Ok(())
    }

    fn populate_listbox(listbox: HWND, manager: &RegisteredFolderManager) {
        unsafe {
            let _ = SendMessageW(listbox, LB_RESETCONTENT, None, None);
        }
        for (i, folder) in manager.get().iter().enumerate() {
            let name = folder.label.clone().unwrap_or_else(|| folder.path.clone());
            let display = if i < 9 {
                format!("{}  {}", i + 1, name)
            } else {
                format!("   {}", name)
            };
            let wide: Vec<u16> = display.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    listbox,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }
    }

    fn get_listbox(window: HWND) -> Option<HWND> {
        unsafe { GetDlgItem(Some(window), ID_LISTBOX).ok() }
    }

    fn get_selected_index(window: HWND) -> Option<usize> {
        let listbox = Self::get_listbox(window)?;
        let idx = unsafe { SendMessageW(listbox, LB_GETCURSEL, None, None).0 };
        if idx < 0 { None } else { Some(idx as usize) }
    }

    /// リストボックスをサブクラス化して 1〜9 キーを親ダイアログへ転送する
    unsafe extern "system" fn listbox_subclass_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let old_proc = unsafe { GetPropW(window, w!("listbox_old_proc")).0 as isize };

        if message == WM_KEYDOWN
            && (0x31..=0x39).contains(&wparam.0)
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            unsafe {
                let _ = SendMessageW(parent, WM_KEYDOWN, Some(wparam), Some(lparam));
            }
            return LRESULT(0);
        }

        if message == WM_KEYDOWN
            && wparam.0 == VK_UP.0 as usize
            && unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            unsafe {
                let _ = SendMessageW(
                    parent,
                    WM_COMMAND,
                    Some(WPARAM(ID_BTN_MOVE_UP as usize)),
                    Some(LPARAM(0)),
                );
            }
            return LRESULT(0);
        }

        if message == WM_KEYDOWN
            && wparam.0 == VK_DOWN.0 as usize
            && unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            unsafe {
                let _ = SendMessageW(
                    parent,
                    WM_COMMAND,
                    Some(WPARAM(ID_BTN_MOVE_DOWN as usize)),
                    Some(LPARAM(0)),
                );
            }
            return LRESULT(0);
        }

        if (message == WM_LBUTTONDBLCLK
            || (message == WM_KEYDOWN && wparam.0 == VK_RETURN.0 as usize))
            && let Ok(parent) = unsafe { GetParent(window) }
        {
            unsafe {
                let _ = SendMessageW(
                    parent,
                    WM_COMMAND,
                    Some(WPARAM(ID_BTN_GO as usize)),
                    Some(LPARAM(0)),
                );
            }
            return LRESULT(0);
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
}

impl DialogHandler for DialogState {
    fn on_message(
        &mut self,
        window: HWND,
        message: u32,
        wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        if message == WM_KEYDOWN {
            let vkey = wparam.0;
            if (0x31..=0x39).contains(&vkey) {
                let idx = vkey - 0x31;
                let folders = self.manager.get();
                if let Some(folder) = folders.get(idx) {
                    self.result = Some(folder.path.clone());
                    DialogHelper::restore_parent_and_close(window);
                    return Some(LRESULT(0));
                }
            }
            if vkey == VK_RETURN.0 as usize
                && let Some(idx) = Self::get_selected_index(window)
            {
                let folders = self.manager.get();
                if let Some(folder) = folders.get(idx) {
                    self.result = Some(folder.path.clone());
                    DialogHelper::restore_parent_and_close(window);
                    return Some(LRESULT(0));
                }
            }
        }
        None
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = unsafe { Self::create_controls(window, self.manager.as_ref(), self.h_font) }
        {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return LRESULT(-1);
        }
        if let Some(listbox) = Self::get_listbox(window) {
            // リストボックスをサブクラス化して 1〜9 キーを親ダイアログへ転送する
            let old_proc = unsafe {
                SetWindowLongPtrW(
                    listbox,
                    GWLP_WNDPROC,
                    Self::listbox_subclass_proc as *const () as usize as isize,
                )
            };
            unsafe {
                let _ = SetPropW(
                    listbox,
                    w!("listbox_old_proc"),
                    Some(HANDLE(old_proc as *mut _)),
                );
            }
            if !self.manager.get().is_empty() {
                unsafe {
                    let _ = SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(0)), None);
                    let _ = SetFocus(Some(listbox));
                }
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        match id {
            ID_BTN_GO => {
                if let Some(idx) = Self::get_selected_index(window) {
                    let folders = self.manager.get();
                    if let Some(folder) = folders.get(idx) {
                        self.result = Some(folder.path.clone());
                    }
                }
                DialogHelper::restore_parent_and_close(window);
            }
            ID_BTN_DELETE => {
                if let Some(idx) = Self::get_selected_index(window) {
                    let folders = self.manager.get();
                    if let Some(folder) = folders.get(idx) {
                        self.manager.remove(&folder.path.clone());
                        self.changed = true;

                        if let Some(listbox) = Self::get_listbox(window) {
                            Self::populate_listbox(listbox, &self.manager);
                            let new_count = self.manager.get().len();
                            if new_count > 0 {
                                let new_sel = if idx < new_count { idx } else { new_count - 1 };
                                unsafe {
                                    let _ = SendMessageW(
                                        listbox,
                                        LB_SETCURSEL,
                                        Some(WPARAM(new_sel)),
                                        None,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            ID_BTN_MOVE_UP => {
                if let Some(idx) = Self::get_selected_index(window)
                    && idx > 0
                {
                    self.manager.move_up(idx);
                    self.changed = true;
                    if let Some(listbox) = Self::get_listbox(window) {
                        Self::populate_listbox(listbox, &self.manager);
                        unsafe {
                            let _ =
                                SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(idx - 1)), None);
                        }
                    }
                }
            }
            ID_BTN_MOVE_DOWN => {
                if let Some(idx) = Self::get_selected_index(window)
                    && idx + 1 < self.manager.get().len()
                {
                    self.manager.move_down(idx);
                    self.changed = true;
                    if let Some(listbox) = Self::get_listbox(window) {
                        Self::populate_listbox(listbox, &self.manager);
                        unsafe {
                            let _ =
                                SendMessageW(listbox, LB_SETCURSEL, Some(WPARAM(idx + 1)), None);
                        }
                    }
                }
            }
            ID_BTN_CLOSE => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }
}

impl RegisteredFolderDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// ダイアログを表示する。
    /// 戻り値: (移動先パス or None, 変更があったか)
    pub fn show(
        &self,
        manager: Arc<RegisteredFolderManager>,
        h_font: HFONT,
    ) -> (Option<String>, bool) {
        let class_name = w!("NextFilerRegisteredFolderDialog");

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            changed: false,
            manager,
            h_font,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let title = crate::fl!("dialog-registered-folders-title");
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: 440,
                height: 268,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi: 0,
            },
        )
        .inspect_err(|_e| unsafe {
            let _ = Rc::from_raw(state_ptr);
        });

        let handle = match handle {
            Ok(h) => h,
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                return (None, false);
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        let state = state.borrow();
        (state.result.clone(), state.changed)
    }
}
