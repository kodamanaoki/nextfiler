use windows::Win32::Foundation::{HWND, LRESULT, RECT};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyImage, CreateWindowExW, GetDlgItem, HICON, HMENU, IDI_WARNING, IMAGE_ICON,
    LR_COPYDELETEORG, LR_SHARED, LoadImageW, MoveWindow, SM_CXICON, STM_SETICON, SendMessageW,
    SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP,
    WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::dialogs::dialog_helper::{
    BUTTON_HEIGHT, BUTTON_WIDTH, DialogHelper, scale_to_dpi,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::DIALOG_WIDTH;
use std::cell::RefCell;
use std::rc::Rc;

/// ユーザーが選択した上書き操作の結果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwriteChoice {
    Overwrite,
    OverwriteAll,
    Skip,
    SkipAll,
    Cancel,
}

const ID_LABEL: i32 = 101;
const ID_SKIP: i32 = 104;
const ID_APPLY_ALL: i32 = 106;

/// BM_GETCHECK: チェックボックスの状態を取得するメッセージ
const BM_GETCHECK: u32 = 0x00F0;
/// BST_CHECKED: チェックされた状態
const BST_CHECKED: isize = 1;

// レイアウト定数（96 DPI 基準）
const ICON_X: i32 = 12;
const ICON_Y: i32 = 12;
const ICON_LABEL_GAP: i32 = 16; // アイコン右端〜ラベル左端の間隔
const LABEL_HEIGHT: i32 = 36; // 2行対応
const LABEL_RIGHT_MARGIN: i32 = 12;
const CONTENT_BUTTON_MARGIN: i32 = 12; // コンテンツ下端〜ボタンエリア上端（単一）
const CHECKBOX_TOP_MARGIN: i32 = 12; // コンテンツ下端〜チェックボックス上端（複数）
const CHECKBOX_HEIGHT: i32 = 20;
const CHECKBOX_BUTTON_MARGIN: i32 = 12; // チェックボックス下端〜ボタンエリア上端（複数）
const BUTTON_TOP_MARGIN: i32 = 12; // ボタンエリア上端〜ボタン上端
const BUTTON_BOTTOM_MARGIN: i32 = 12;

fn calc_label_x(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(ICON_X) + icon_size + scale(ICON_LABEL_GAP)
}

fn calc_label_width(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    scale(DIALOG_WIDTH) - calc_label_x(icon_size, scale) - scale(LABEL_RIGHT_MARGIN)
}

fn calc_content_bottom(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    let icon_bottom = scale(ICON_Y) + icon_size;
    let label_bottom = scale(ICON_Y) + scale(LABEL_HEIGHT);
    icon_bottom.max(label_bottom)
}

fn calc_checkbox_y(icon_size: i32, scale: &impl Fn(i32) -> i32) -> i32 {
    calc_content_bottom(icon_size, scale) + scale(CHECKBOX_TOP_MARGIN)
}

fn calc_button_area_top(icon_size: i32, multi: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    if multi {
        calc_checkbox_y(icon_size, scale) + scale(CHECKBOX_HEIGHT) + scale(CHECKBOX_BUTTON_MARGIN)
    } else {
        calc_content_bottom(icon_size, scale) + scale(CONTENT_BUTTON_MARGIN)
    }
}

fn calc_dialog_height(icon_size: i32, multi: bool, scale: &impl Fn(i32) -> i32) -> i32 {
    calc_button_area_top(icon_size, multi, scale)
        + scale(BUTTON_TOP_MARGIN)
        + scale(BUTTON_HEIGHT)
        + scale(BUTTON_BOTTOM_MARGIN)
}

struct DialogState {
    result: OverwriteChoice,
    file_name: String,
    h_font: HFONT,
    owned_font: Option<HFONT>, // DPI変更時に生成したフォント（on_destroyで解放）
    show_checkbox: bool,
    icon_size: i32,
    icon_hwnd: HWND,
    dpi: u32,
}

impl DialogState {
    unsafe fn create_controls(
        window: HWND,
        file_name: &str,
        h_font: HFONT,
        show_checkbox: bool,
        dpi: u32,
    ) -> anyhow::Result<(i32, HWND)> {
        let scale = |v: i32| scale_to_dpi(v, dpi);

        let instance = unsafe {
            GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?
        };

        // 警告アイコン
        let (icon_ctrl, icon_size) = DialogHelper::create_icon_control(window, IDI_WARNING, dpi)?;

        // メッセージラベル（アイコン右横、SS_EDITCONTROL で \n を改行として扱う）
        let label_text = crate::fl!("confirmation-overwrite-message", name = file_name);
        let label_wide: Vec<u16> = label_text
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR(label_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x2000),
                calc_label_x(icon_size, &scale),
                scale(ICON_Y),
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

        // 「以降に適用」チェックボックス（複数ファイル操作時のみ、BS_AUTOCHECKBOX = 3）
        if show_checkbox {
            let cb_text = crate::fl!("confirmation-overwrite-apply-to-all");
            let cb_wide: Vec<u16> = cb_text.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(cb_wide.as_ptr()),
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(3),
                    calc_label_x(icon_size, &scale),
                    calc_checkbox_y(icon_size, &scale),
                    calc_label_width(icon_size, &scale),
                    scale(CHECKBOX_HEIGHT),
                    Some(window),
                    Some(HMENU(ID_APPLY_ALL as isize as *mut _)),
                    Some(instance.into()),
                    None,
                )
                .map_err(|e| {
                    anyhow::anyhow!(crate::fl!(
                        "error-failed-to-create",
                        name = "checkbox",
                        message = e.to_string()
                    ))
                })?
            };
        }

        let button_area_top = calc_button_area_top(icon_size, show_checkbox, &scale);
        let button_y = button_area_top + scale(BUTTON_TOP_MARGIN);

        if show_checkbox {
            // 3ボタン: OK / Skip / Cancel（右揃え）
            let x_positions = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 3, dpi);
            let btn_w = scale(BUTTON_WIDTH);
            let btn_h = scale(BUTTON_HEIGHT);

            let skip_text = crate::fl!("confirmation-overwrite-skip");
            let skip_wide: Vec<u16> = skip_text.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(skip_wide.as_ptr()),
                    WS_CHILD | WS_VISIBLE,
                    x_positions[1],
                    button_y,
                    btn_w,
                    btn_h,
                    Some(window),
                    Some(HMENU(ID_SKIP as isize as *mut _)),
                    Some(instance.into()),
                    None,
                )
                .map_err(|e| anyhow::anyhow!("Failed to create skip button: {}", e))?
            };

            DialogHelper::create_ok_cancel_buttons(
                window,
                x_positions[0],
                button_y,
                x_positions[2],
                button_y,
                h_font,
                dpi,
            )?;
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_LABEL, ID_APPLY_ALL, ID_SKIP],
                h_font,
            );
        } else {
            // 2ボタン: OK / Cancel（右揃え）
            let x_positions = DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, dpi);
            DialogHelper::create_ok_cancel_buttons(
                window,
                x_positions[0],
                button_y,
                x_positions[1],
                button_y,
                h_font,
                dpi,
            )?;
            DialogHelper::apply_font_to_controls(window, &[ID_LABEL], h_font);
        }

        Ok((icon_size, icon_ctrl))
    }

    fn is_apply_all_checked(window: HWND) -> bool {
        unsafe {
            GetDlgItem(Some(window), ID_APPLY_ALL)
                .ok()
                .is_some_and(|ctrl| {
                    SendMessageW(
                        ctrl,
                        BM_GETCHECK,
                        Some(windows::Win32::Foundation::WPARAM(0)),
                        Some(windows::Win32::Foundation::LPARAM(0)),
                    )
                    .0 == BST_CHECKED
                })
        }
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (file_name, h_font, show_checkbox, dpi) = (
            self.file_name.clone(),
            self.h_font,
            self.show_checkbox,
            self.dpi,
        );
        match unsafe { Self::create_controls(window, &file_name, h_font, show_checkbox, dpi) } {
            Ok((icon_size, icon_hwnd)) => {
                self.icon_size = icon_size;
                self.icon_hwnd = icon_hwnd;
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

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        let scale = |v: i32| scale_to_dpi(v, new_dpi);
        let new_icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, new_dpi) };
        self.icon_size = new_icon_size;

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
                let mut ids = vec![ID_LABEL, const_id::ID_OK, const_id::ID_CANCEL];
                if self.show_checkbox {
                    ids.push(ID_APPLY_ALL);
                    ids.push(ID_SKIP);
                }
                DialogHelper::apply_font_to_controls(window, &ids, new_font);
            }

            // アイコンを新 DPI サイズでロードして差し替え
            if let Ok(shared) = LoadImageW(None, IDI_WARNING, IMAGE_ICON, 0, 0, LR_SHARED)
                && let Ok(resized) = CopyImage(
                    shared,
                    IMAGE_ICON,
                    new_icon_size,
                    new_icon_size,
                    LR_COPYDELETEORG,
                )
            {
                SendMessageW(
                    self.icon_hwnd,
                    STM_SETICON,
                    Some(windows::Win32::Foundation::WPARAM(
                        HICON(resized.0).0 as usize,
                    )),
                    None,
                );
            }
            // アイコンコントロールを再配置
            let _ = MoveWindow(
                self.icon_hwnd,
                scale(ICON_X),
                scale(ICON_Y),
                new_icon_size,
                new_icon_size,
                true,
            );

            // ラベルを再配置
            if let Ok(label) = GetDlgItem(Some(window), ID_LABEL) {
                let _ = MoveWindow(
                    label,
                    calc_label_x(new_icon_size, &scale),
                    scale(ICON_Y),
                    calc_label_width(new_icon_size, &scale),
                    scale(LABEL_HEIGHT),
                    true,
                );
            }

            // チェックボックスを再配置
            if self.show_checkbox
                && let Ok(cb) = GetDlgItem(Some(window), ID_APPLY_ALL)
            {
                let _ = MoveWindow(
                    cb,
                    calc_label_x(new_icon_size, &scale),
                    calc_checkbox_y(new_icon_size, &scale),
                    calc_label_width(new_icon_size, &scale),
                    scale(CHECKBOX_HEIGHT),
                    true,
                );
            }

            // ボタンを再配置
            let button_area_top = calc_button_area_top(new_icon_size, self.show_checkbox, &scale);
            let button_y = button_area_top + scale(BUTTON_TOP_MARGIN);
            let btn_w = scale(BUTTON_WIDTH);
            let btn_h = scale(BUTTON_HEIGHT);

            if self.show_checkbox {
                let x_positions =
                    DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 3, new_dpi);
                if let Ok(ok_btn) = GetDlgItem(Some(window), const_id::ID_OK) {
                    let _ = MoveWindow(ok_btn, x_positions[0], button_y, btn_w, btn_h, true);
                }
                if let Ok(skip_btn) = GetDlgItem(Some(window), ID_SKIP) {
                    let _ = MoveWindow(skip_btn, x_positions[1], button_y, btn_w, btn_h, true);
                }
                if let Ok(cancel_btn) = GetDlgItem(Some(window), const_id::ID_CANCEL) {
                    let _ = MoveWindow(cancel_btn, x_positions[2], button_y, btn_w, btn_h, true);
                }
            } else {
                let x_positions =
                    DialogHelper::calc_right_aligned_buttons(scale(DIALOG_WIDTH), 2, new_dpi);
                if let Ok(ok_btn) = GetDlgItem(Some(window), const_id::ID_OK) {
                    let _ = MoveWindow(ok_btn, x_positions[0], button_y, btn_w, btn_h, true);
                }
                if let Ok(cancel_btn) = GetDlgItem(Some(window), const_id::ID_CANCEL) {
                    let _ = MoveWindow(cancel_btn, x_positions[1], button_y, btn_w, btn_h, true);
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

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        use crate::presentation::constants::id as const_id;
        // チェックボックスのクリックは状態変更のみで、ダイアログを閉じない
        if id == ID_APPLY_ALL {
            return LRESULT(0);
        }
        let apply_all = self.show_checkbox && Self::is_apply_all_checked(window);
        self.result = match id {
            const_id::ID_OK => {
                if apply_all {
                    OverwriteChoice::OverwriteAll
                } else {
                    OverwriteChoice::Overwrite
                }
            }
            ID_SKIP => {
                if apply_all {
                    OverwriteChoice::SkipAll
                } else {
                    OverwriteChoice::Skip
                }
            }
            _ => OverwriteChoice::Cancel,
        };
        DialogHelper::restore_parent_and_close(window);
        LRESULT(0)
    }

    fn button_area_top(&self) -> Option<i32> {
        let scale = |v: i32| scale_to_dpi(v, self.dpi);
        Some(calc_button_area_top(
            self.icon_size,
            self.show_checkbox,
            &scale,
        ))
    }
}

pub struct OverwriteConfirmDialog {
    parent: HWND,
}

impl OverwriteConfirmDialog {
    pub fn new(parent: HWND) -> Self {
        Self { parent }
    }

    /// 上書き確認ダイアログを表示する。
    ///
    /// - `file_name`: 競合したファイル名
    /// - `show_all_buttons`: 複数ファイル操作中は `true`（「以降に適用」チェックボックスを表示）
    pub fn show(&self, file_name: &str, h_font: HFONT, show_all_buttons: bool) -> OverwriteChoice {
        let class_name = w!("NextFilerOverwriteConfirmDialog");

        let dpi = unsafe {
            let d = GetDpiForWindow(self.parent);
            if d == 0 { 96 } else { d }
        };
        let scale = |v: i32| scale_to_dpi(v, dpi);
        let icon_size = unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) };
        let dialog_height = calc_dialog_height(icon_size, show_all_buttons, &scale);

        // h_font が null なら Segoe UI 9pt を生成して他のダイアログと統一する
        let initial_font = if h_font.0.is_null() {
            DialogHelper::create_dialog_font(dpi)
        } else {
            None
        };
        let effective_font: HFONT = if let Some(f) = &initial_font {
            *f
        } else {
            h_font
        };

        let show_checkbox = show_all_buttons;
        let state = Rc::new(RefCell::new(DialogState {
            result: OverwriteChoice::Cancel,
            file_name: file_name.to_string(),
            h_font: effective_font,
            owned_font: None, // DPI変更時に生成したフォントのみここで管理
            show_checkbox,
            icon_size: 0,               // on_create で更新される
            icon_hwnd: HWND::default(), // on_create で更新される
            dpi,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let title = crate::fl!("confirmation-overwrite-title");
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
                if let Some(f) = initial_font {
                    unsafe {
                        let _ = DeleteObject(f.into());
                    }
                }
                return OverwriteChoice::Cancel;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        // show() で生成した初期フォントを解放する
        if let Some(f) = initial_font {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result
    }
}
