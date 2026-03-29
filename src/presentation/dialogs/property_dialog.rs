use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, CreateWindowExW, GetDlgItem, HMENU, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::constants::id as const_id;
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

// レイアウト定数（96 DPI 基準）
const DIALOG_CLIENT_WIDTH: i32 = 304;
const MARGIN_LEFT: i32 = 20;
const CHECKBOX_WIDTH: i32 = DIALOG_CLIENT_WIDTH - MARGIN_LEFT - 12;
const CHECKBOX_HEIGHT: i32 = 25;
const CHECKBOX_Y0: i32 = 20;
const CHECKBOX_SPACING: i32 = 32; // CHECKBOX_HEIGHT(25) + gap(7)
const CHECKBOX_Y1: i32 = CHECKBOX_Y0 + CHECKBOX_SPACING; // 52
const CHECKBOX_Y2: i32 = CHECKBOX_Y1 + CHECKBOX_SPACING; // 84
const CHECKBOX_Y3: i32 = CHECKBOX_Y2 + CHECKBOX_SPACING; // 116
const BUTTON_AREA_TOP: i32 = CHECKBOX_Y3 + CHECKBOX_HEIGHT + 12; // 153
const BUTTON_AREA_TOP_MARGIN: i32 = 12;
const BUTTON_Y: i32 = BUTTON_AREA_TOP + BUTTON_AREA_TOP_MARGIN; // 165
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12; // 207

const ID_CHK_READONLY: i32 = 101;
const ID_CHK_HIDDEN: i32 = 102;
const ID_CHK_SYSTEM: i32 = 103;
const ID_CHK_ARCHIVE: i32 = 104;

fn s(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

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
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<[HWND; 4]> {
        let instance = unsafe {
            GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?
        };

        let checkbox_defs = [
            (
                crate::fl!("dialog-property-readonly"),
                CHECKBOX_Y0,
                ID_CHK_READONLY,
            ),
            (
                crate::fl!("dialog-property-hidden"),
                CHECKBOX_Y1,
                ID_CHK_HIDDEN,
            ),
            (
                crate::fl!("dialog-property-system"),
                CHECKBOX_Y2,
                ID_CHK_SYSTEM,
            ),
            (
                crate::fl!("dialog-property-archive"),
                CHECKBOX_Y3,
                ID_CHK_ARCHIVE,
            ),
        ];

        let mut checkboxes = [HWND(std::ptr::null_mut()); 4];
        for (i, (text, y, id)) in checkbox_defs.iter().enumerate() {
            let text_wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            checkboxes[i] = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(text_wide.as_ptr()),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                    s(MARGIN_LEFT, dpi),
                    s(*y, dpi),
                    s(CHECKBOX_WIDTH, dpi),
                    s(CHECKBOX_HEIGHT, dpi),
                    Some(window),
                    Some(HMENU(*id as isize as *mut _)),
                    Some(instance.into()),
                    None,
                )
                .map_err(|e| {
                    anyhow::anyhow!(crate::fl!(
                        "error-failed-to-create",
                        name = crate::fl!("label-checkbox"),
                        message = e.to_string()
                    ))
                })?
            };
        }

        // OK/Cancel ボタン（右揃え）
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_ok,
            s(BUTTON_Y, dpi),
            x_cancel,
            s(BUTTON_Y, dpi),
            h_font,
            dpi,
        )?;

        // チェックボックスにフォントを適用
        DialogHelper::apply_font_to_controls(
            window,
            &[
                ID_CHK_READONLY,
                ID_CHK_HIDDEN,
                ID_CHK_SYSTEM,
                ID_CHK_ARCHIVE,
            ],
            h_font,
        );

        Ok(checkboxes)
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        self.window = window;

        let checkboxes = match Self::create_controls(window, self.h_font, self.dpi) {
            Ok(c) => c,
            Err(e) => {
                log::error!("{}", e);
                return LRESULT(-1);
            }
        };

        self.chk_readonly = checkboxes[0];
        self.chk_hidden = checkboxes[1];
        self.chk_system = checkboxes[2];
        self.chk_archive = checkboxes[3];

        // 初期チェック状態を設定
        let set_check = |hwnd: HWND, attr: u32| {
            let check = if (self.initial_attributes & attr) != 0 {
                1
            } else {
                0
            };
            unsafe {
                SendMessageW(hwnd, BM_SETCHECK, Some(WPARAM(check)), Some(LPARAM(0)));
            }
        };

        set_check(self.chk_readonly, FILE_ATTRIBUTE_READONLY.0);
        set_check(self.chk_hidden, FILE_ATTRIBUTE_HIDDEN.0);
        set_check(self.chk_system, FILE_ATTRIBUTE_SYSTEM.0);
        set_check(self.chk_archive, FILE_ATTRIBUTE_ARCHIVE.0);

        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        if id == const_id::ID_OK {
            let mut result_attr = self.initial_attributes;

            let get_check = |hwnd: HWND, attr: u32, result: &mut u32| {
                let check = unsafe { SendMessageW(hwnd, BM_GETCHECK, None, None).0 };
                if check != 0 {
                    *result |= attr;
                } else {
                    *result &= !attr;
                }
            };

            get_check(
                self.chk_readonly,
                FILE_ATTRIBUTE_READONLY.0,
                &mut result_attr,
            );
            get_check(self.chk_hidden, FILE_ATTRIBUTE_HIDDEN.0, &mut result_attr);
            get_check(self.chk_system, FILE_ATTRIBUTE_SYSTEM.0, &mut result_attr);
            get_check(self.chk_archive, FILE_ATTRIBUTE_ARCHIVE.0, &mut result_attr);

            self.result_attributes = Some(result_attr);
            DialogHelper::restore_parent_and_close(window);
        } else if id == const_id::ID_CANCEL {
            self.result_attributes = None;
            DialogHelper::restore_parent_and_close(window);
        }
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let dpi = new_dpi;

        // 新 DPI 用フォントを生成して適用
        if let Some(new_font) = DialogHelper::create_dialog_font(dpi) {
            DialogHelper::apply_font_to_controls(
                window,
                &[
                    ID_CHK_READONLY,
                    ID_CHK_HIDDEN,
                    ID_CHK_SYSTEM,
                    ID_CHK_ARCHIVE,
                    const_id::ID_OK,
                    const_id::ID_CANCEL,
                ],
                new_font,
            );
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }

        // ウィンドウを Windows 推奨サイズ・位置に移動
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

        // チェックボックスを再配置
        let checkbox_layout = [
            (ID_CHK_READONLY, CHECKBOX_Y0),
            (ID_CHK_HIDDEN, CHECKBOX_Y1),
            (ID_CHK_SYSTEM, CHECKBOX_Y2),
            (ID_CHK_ARCHIVE, CHECKBOX_Y3),
        ];
        unsafe {
            for (ctrl_id, y) in checkbox_layout {
                if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(MARGIN_LEFT, dpi),
                        s(y, dpi),
                        s(CHECKBOX_WIDTH, dpi),
                        s(CHECKBOX_HEIGHT, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }

        // ボタンを再配置（右揃え）
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_CLIENT_WIDTH, dpi), 2, dpi);
        let (x_ok, x_cancel) = (btn_xs[0], btn_xs[1]);
        unsafe {
            for (btn_id, x) in [(const_id::ID_OK, x_ok), (const_id::ID_CANCEL, x_cancel)] {
                if let Ok(ctrl) = GetDlgItem(Some(window), btn_id) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        x,
                        s(BUTTON_Y, dpi),
                        s(96, dpi),
                        s(30, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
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
}

pub struct PropertyDialog {
    parent: HWND,
}

impl PropertyDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(
        &self,
        file_name: &str,
        attributes: u32,
        h_font: HFONT,
    ) -> anyhow::Result<Option<u32>> {
        let class_name = w!("NextFilerPropertyDialog");
        let title_str = crate::fl!("dialog-property-title", filename = file_name);

        let dpi = unsafe { GetDpiForWindow(self.parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            window: HWND(std::ptr::null_mut()),
            chk_readonly: HWND(std::ptr::null_mut()),
            chk_hidden: HWND(std::ptr::null_mut()),
            chk_system: HWND(std::ptr::null_mut()),
            chk_archive: HWND(std::ptr::null_mut()),
            initial_attributes: attributes,
            result_attributes: None,
            file_name: file_name.to_string(),
            h_font,
            owned_font: None,
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent: self.parent,
            class_name,
            title: &title_str,
            width: s(DIALOG_CLIENT_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        })
        .inspect_err(|_| unsafe {
            let _ = Rc::from_raw(state_ptr);
        })?;

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        Ok(state.borrow().result_attributes)
    }
}
