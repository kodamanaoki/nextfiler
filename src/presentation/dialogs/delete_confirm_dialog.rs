use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, IDI_WARNING, LB_ADDSTRING, SM_CXICON, SendMessageW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU,
    WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

const ID_LABEL: i32 = 101;
const ID_LISTBOX: i32 = 102;

// ダイアログ幅（96 DPI 基準のクライアント領域）
const DIALOG_WIDTH: i32 = 400;

// リストボックス高さ（96 DPI 基準）
const LISTBOX_HEIGHT: i32 = 163;

// ボタンエリア内の上余白（96 DPI 基準）
const BUTTON_TOP_MARGIN: i32 = 12;

// アイコン配置定数（96 DPI 基準、create_icon_control の固定位置に合わせる）
const ICON_X: i32 = 12;
const ICON_Y: i32 = 12;
const ICON_LABEL_GAP: i32 = 16; // アイコン右端〜ラベル左端の間隔
const LABEL_HEIGHT: i32 = 24;
const LABEL_RIGHT_MARGIN: i32 = 12;

// 余白定数（96 DPI 基準、アイコン下の余白はアイコン上 ICON_Y と同値で統一）
const ICON_LISTBOX_MARGIN: i32 = ICON_Y; // アイコン下端〜リストボックス上端
const ICON_BUTTON_MARGIN: i32 = ICON_Y; // アイコン下端〜ボタンエリア上端（1件時）
const LISTBOX_BUTTON_MARGIN: i32 = 7; // リストボックス下端〜ボタンエリア上端（96 DPI 基準）

// ボタン高さ（dialog_helper::BUTTON_HEIGHT と同値）
const BUTTON_HEIGHT: i32 = 30;

// ボタン下の余白（96 DPI 基準）
const BUTTON_BOTTOM_MARGIN: i32 = 10;

fn calc_label_x(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(ICON_X) + icon_size + scale(ICON_LABEL_GAP)
}

fn calc_label_y(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    // アイコンとラベルを垂直センター揃え
    scale(ICON_Y) + icon_size / 2 - scale(LABEL_HEIGHT) / 2
}

fn calc_label_width(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(DIALOG_WIDTH) - calc_label_x(icon_size, scale) - scale(LABEL_RIGHT_MARGIN)
}

fn calc_listbox_y(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(ICON_Y) + icon_size + scale(ICON_LISTBOX_MARGIN)
}

fn calc_button_area_top(icon_size: i32, multi: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    if multi {
        calc_listbox_y(icon_size, scale) + scale(LISTBOX_HEIGHT) + scale(LISTBOX_BUTTON_MARGIN)
    } else {
        scale(ICON_Y) + icon_size + scale(ICON_BUTTON_MARGIN)
    }
}

fn calc_dialog_height(icon_size: i32, multi: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    calc_button_area_top(icon_size, multi, scale)
        + scale(BUTTON_TOP_MARGIN)
        + scale(BUTTON_HEIGHT)
        + scale(BUTTON_BOTTOM_MARGIN)
}

use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use std::cell::RefCell;
use std::rc::Rc;

pub struct DeleteConfirmDialog {
    parent: HWND,
}

struct DialogState {
    result: bool,
    items: Vec<String>,
    h_font: HFONT,
    icon_size: i32,
    dpi: u32,
}

impl DialogState {
    unsafe fn create_controls(
        window: HWND,
        items: &[String],
        h_font: HFONT,
        dpi: u32,
    ) -> anyhow::Result<i32> {
        let scale = |v: i32| v * dpi as i32 / 96;

        let instance = unsafe {
            GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?
        };

        // 警告アイコン（アイコンサイズは GetSystemMetricsForDpi(SM_CXICON, dpi) に基づく）
        let (_icon_ctrl, icon_size) = DialogHelper::create_icon_control(window, IDI_WARNING, dpi)?;

        // ラベル（アイコンと垂直センター揃え）
        let label_text = if items.len() == 1 {
            crate::fl!("confirmation-delete-single", name = items[0].as_str())
        } else {
            crate::fl!("confirmation-delete-multiple", count = items.len())
        };
        let label_wide: Vec<u16> = label_text
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR(label_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE,
                calc_label_x(icon_size, &scale),
                calc_label_y(icon_size, &scale),
                calc_label_width(icon_size, &scale),
                scale(LABEL_HEIGHT),
                Some(window),
                Some(HMENU(ID_LABEL as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "label",
                    message = e.to_string()
                ))
            })?
        };

        // リストボックス（複数件のみ表示: 1件の場合は WS_VISIBLE を付けない / LBS_NOSEL=0x4000）
        let listbox_style = if items.len() > 1 {
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE(0x4000)
        } else {
            WS_CHILD | WS_VSCROLL | WINDOW_STYLE(0x4000)
        };
        let listbox = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0),
                w!("LISTBOX"),
                w!(""),
                listbox_style,
                scale(20),
                calc_listbox_y(icon_size, &scale),
                scale(360),
                scale(LISTBOX_HEIGHT),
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

        // リストボックスへ項目を追加
        for item in items {
            let wide: Vec<u16> = item.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = SendMessageW(
                    listbox,
                    LB_ADDSTRING,
                    Some(WPARAM(0)),
                    Some(LPARAM(wide.as_ptr() as isize)),
                );
            }
        }

        // Apply font to controls
        DialogHelper::apply_font_to_controls(window, &[ID_LABEL, ID_LISTBOX], h_font);

        // OK / Cancel ボタン（右揃え）
        let button_area_top = calc_button_area_top(icon_size, items.len() > 1, &scale);
        let x_positions = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, dpi);
        let button_y = button_area_top + scale(BUTTON_TOP_MARGIN);
        DialogHelper::create_ok_cancel_buttons(
            window,
            x_positions[0],
            button_y,
            x_positions[1],
            button_y,
            h_font,
            dpi,
        )?;

        Ok(icon_size)
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (items, h_font, dpi) = (self.items.clone(), self.h_font, self.dpi);
        match unsafe { Self::create_controls(window, &items, h_font, dpi) } {
            Ok(icon_size) => {
                self.icon_size = icon_size;
                LRESULT(0)
            }
            Err(e) => {
                log::error!(
                    "{}",
                    crate::fl!("error-dialog-show-failed", message = e.to_string())
                );
                LRESULT(-1)
            }
        }
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        if id == const_id::ID_OK {
            self.result = true;
        }
        DialogHelper::restore_parent_and_close(window);
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        let scale = |v: i32| v * self.dpi as i32 / 96;
        Some(calc_button_area_top(
            self.icon_size,
            self.items.len() > 1,
            &scale,
        ))
    }
}

impl DeleteConfirmDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    pub fn show(&self, items: &[String], h_font: HFONT) -> bool {
        let class_name = w!("NextFilerDeleteConfirmDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let scale = |v: i32| v * dpi as i32 / 96;
        let icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) };
        let sm_cxsmicon = unsafe {
            GetSystemMetricsForDpi(windows::Win32::UI::WindowsAndMessaging::SM_CXSMICON, dpi)
        };
        let dialog_height = calc_dialog_height(icon_size, items.len() > 1, &scale);
        log::debug!(
            "[DeleteConfirmDialog::show] parent={:?} dpi={} icon_size(SM_CXICON)={} sm_cxsmicon={} multi={} dialog_width_scaled={} dialog_height={}",
            self.parent,
            dpi,
            icon_size,
            sm_cxsmicon,
            items.len() > 1,
            scale(DIALOG_WIDTH),
            dialog_height,
        );

        let state = Rc::new(RefCell::new(DialogState {
            result: false,
            items: items.to_vec(),
            h_font,
            icon_size: 0, // on_create で更新される
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let title = crate::fl!("confirmation-title");
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: scale(DIALOG_WIDTH),
                height: dialog_height,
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
                return false;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result
    }
}
