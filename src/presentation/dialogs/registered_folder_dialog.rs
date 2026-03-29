use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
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

// レイアウト定数（96 DPI 基準）
const DIALOG_CLIENT_W: i32 = 440;
const MARGIN: i32 = 12;
const LISTBOX_X: i32 = MARGIN;
const LISTBOX_Y: i32 = MARGIN;
const LISTBOX_W: i32 = DIALOG_CLIENT_W - MARGIN * 2; // 416
const LISTBOX_H: i32 = 202;
const BTN_W: i32 = 96; // 移動・削除・閉じるボタン幅（他ダイアログと統一）
const BTN_H: i32 = 30; // ボタン高さ（他ダイアログと統一）
const ARROW_W: i32 = 40; // 上下ボタンの幅は変更しない
const BTN_GAP: i32 = 8;
const LISTBOX_SEPARATOR_GAP: i32 = 12; // リストボックス下端と区切り線の間のマージン
const BUTTON_AREA_TOP: i32 = LISTBOX_Y + LISTBOX_H + LISTBOX_SEPARATOR_GAP; // 224
const BUTTON_AREA_TOP_MARGIN: i32 = MARGIN; // 区切り線とボタンの間のマージン
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN; // 236
const BTN_GO_X: i32 = LISTBOX_X; // 12
const BTN_DELETE_X: i32 = BTN_GO_X + BTN_W + BTN_GAP; // 116
const BTN_UP_X: i32 = BTN_DELETE_X + BTN_W + BTN_GAP; // 220
const BTN_DOWN_X: i32 = BTN_UP_X + ARROW_W + BTN_GAP; // 268
// 閉じるボタン右端をリストボックス右端に揃える
const BTN_CLOSE_X: i32 = LISTBOX_X + LISTBOX_W - BTN_W; // 332
const DIALOG_CLIENT_H: i32 = BUTTON_Y + BTN_H + MARGIN; // 278

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

pub struct RegisteredFolderDialog {
    parent: HWND,
}

struct DialogState {
    result: Option<String>,
    changed: bool,
    manager: Arc<RegisteredFolderManager>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    unsafe fn create_controls(
        window: HWND,
        manager: &RegisteredFolderManager,
        h_font: HFONT,
        dpi: u32,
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
                s(LISTBOX_X, dpi),
                s(LISTBOX_Y, dpi),
                s(LISTBOX_W, dpi),
                s(LISTBOX_H, dpi),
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

        macro_rules! create_btn {
            ($label:expr, $x:expr, $y:expr, $w:expr, $h:expr, $id:expr) => {{
                let wide: Vec<u16> = $label.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("BUTTON"),
                        PCWSTR(wide.as_ptr()),
                        WS_CHILD | WS_VISIBLE,
                        s($x, dpi),
                        s($y, dpi),
                        s($w, dpi),
                        s($h, dpi),
                        Some(window),
                        Some(HMENU($id as isize as *mut _)),
                        Some(instance.into()),
                        None,
                    )
                    .map_err(|e| {
                        anyhow::anyhow!(crate::fl!(
                            "error-failed-to-create",
                            name = "button",
                            message = e.to_string()
                        ))
                    })?
                }
            }};
        }

        create_btn!(
            crate::fl!("dialog-registered-folders-btn-go"),
            BTN_GO_X,
            BUTTON_Y,
            BTN_W,
            BTN_H,
            ID_BTN_GO
        );
        create_btn!(
            crate::fl!("dialog-registered-folders-btn-delete"),
            BTN_DELETE_X,
            BUTTON_Y,
            BTN_W,
            BTN_H,
            ID_BTN_DELETE
        );
        create_btn!(
            crate::fl!("dialog-registered-folders-btn-up"),
            BTN_UP_X,
            BUTTON_Y,
            ARROW_W,
            BTN_H,
            ID_BTN_MOVE_UP
        );
        create_btn!(
            crate::fl!("dialog-registered-folders-btn-down"),
            BTN_DOWN_X,
            BUTTON_Y,
            ARROW_W,
            BTN_H,
            ID_BTN_MOVE_DOWN
        );
        create_btn!(
            crate::fl!("dialog-registered-folders-btn-close"),
            BTN_CLOSE_X,
            BUTTON_Y,
            BTN_W,
            BTN_H,
            ID_BTN_CLOSE
        );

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
    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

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
        if let Err(e) =
            unsafe { Self::create_controls(window, self.manager.as_ref(), self.h_font, self.dpi) }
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

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{DeleteObject, InvalidateRect};
        use windows::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};

        self.dpi = new_dpi;
        let dpi = new_dpi;

        // フォントを新しい DPI 用に再生成して適用する
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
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
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // ウィンドウを Windows 推奨サイズ・位置に移動する
        unsafe {
            let _ = SetWindowPos(
                window,
                None,
                suggested_rect.left,
                suggested_rect.top,
                suggested_rect.right - suggested_rect.left,
                suggested_rect.bottom - suggested_rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }

        // 子コントロールを新しい DPI に合わせて再配置する
        let repos = [
            (
                ID_LISTBOX,
                s(LISTBOX_X, dpi),
                s(LISTBOX_Y, dpi),
                s(LISTBOX_W, dpi),
                s(LISTBOX_H, dpi),
            ),
            (
                ID_BTN_GO,
                s(BTN_GO_X, dpi),
                s(BUTTON_Y, dpi),
                s(BTN_W, dpi),
                s(BTN_H, dpi),
            ),
            (
                ID_BTN_DELETE,
                s(BTN_DELETE_X, dpi),
                s(BUTTON_Y, dpi),
                s(BTN_W, dpi),
                s(BTN_H, dpi),
            ),
            (
                ID_BTN_MOVE_UP,
                s(BTN_UP_X, dpi),
                s(BUTTON_Y, dpi),
                s(ARROW_W, dpi),
                s(BTN_H, dpi),
            ),
            (
                ID_BTN_MOVE_DOWN,
                s(BTN_DOWN_X, dpi),
                s(BUTTON_Y, dpi),
                s(ARROW_W, dpi),
                s(BTN_H, dpi),
            ),
            (
                ID_BTN_CLOSE,
                s(BTN_CLOSE_X, dpi),
                s(BUTTON_Y, dpi),
                s(BTN_W, dpi),
                s(BTN_H, dpi),
            ),
        ];
        unsafe {
            for (id, x, y, w, h) in repos {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = SetWindowPos(ctrl, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            let _ = InvalidateRect(Some(window), None, true);
        }

        LRESULT(0)
    }

    fn on_destroy(&mut self, _window: HWND) -> LRESULT {
        use windows::Win32::Graphics::Gdi::DeleteObject;
        if let Some(font) = self.owned_font.take() {
            unsafe {
                let _ = DeleteObject(font.into());
            }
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

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            changed: false,
            manager,
            h_font,
            owned_font: None,
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let title = crate::fl!("dialog-registered-folders-title");
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: s(DIALOG_CLIENT_W, dpi),
                height: s(DIALOG_CLIENT_H, dpi),
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
                dpi,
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
