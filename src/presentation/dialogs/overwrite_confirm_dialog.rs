use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, HMENU, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::dialogs::dialog_helper::DialogHelper;
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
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
const ID_OVERWRITE: i32 = 102;
const ID_OVERWRITE_ALL: i32 = 103;
const ID_SKIP: i32 = 104;
const ID_SKIP_ALL: i32 = 105;
const ID_CANCEL: i32 = crate::presentation::constants::id::ID_CANCEL;

struct DialogState {
    result: OverwriteChoice,
    file_name: String,
    h_font: HFONT,
    /// 複数ファイルに対して「すべて」系ボタンを表示するか
    show_all_buttons: bool,
}

impl DialogState {
    unsafe fn create_controls(
        window: HWND,
        file_name: &str,
        h_font: HFONT,
        show_all_buttons: bool,
    ) -> anyhow::Result<()> {
        let instance = unsafe {
            GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?
        };

        // メッセージラベル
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
                WS_CHILD | WS_VISIBLE,
                20,
                15,
                360,
                40,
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

        // ボタン配置
        // 単ファイル時: [上書き] [スキップ] [キャンセル]
        // 複数ファイル時: [上書き] [すべて上書き] [スキップ] [すべてスキップ] [キャンセル]
        let btn_y = 75;
        let btn_h = 30;
        let btn_w = 100;

        // rect = (x, y, w, h)
        unsafe fn make_button(
            instance: windows::Win32::Foundation::HMODULE,
            window: HWND,
            label: &str,
            id: i32,
            rect: (i32, i32, i32, i32),
        ) -> anyhow::Result<()> {
            use windows::Win32::UI::WindowsAndMessaging::BS_DEFPUSHBUTTON;
            let (x, y, w, h) = rect;
            let label_wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    windows::core::w!("BUTTON"),
                    PCWSTR(label_wide.as_ptr()),
                    WS_CHILD
                        | WS_VISIBLE
                        | if id == ID_OVERWRITE {
                            WINDOW_STYLE(BS_DEFPUSHBUTTON as u32)
                        } else {
                            WINDOW_STYLE(0)
                        },
                    x,
                    y,
                    w,
                    h,
                    Some(window),
                    Some(HMENU(id as isize as *mut _)),
                    Some(instance.into()),
                    None,
                )
                .map_err(|e| anyhow::anyhow!("Failed to create button: {}", e))?;
            }
            Ok(())
        }

        if show_all_buttons {
            // 5ボタン: 10px 間隔で横並び  (5 * 100 + 4 * 10 = 540 → 幅560に収める)
            let gap = 10;
            let total = 5 * btn_w + 4 * gap;
            let start_x = (560 - total) / 2;
            unsafe {
                make_button(
                    instance,
                    window,
                    &crate::fl!("common-ok"),
                    ID_OVERWRITE,
                    (start_x, btn_y, btn_w, btn_h),
                )?;
                make_button(
                    instance,
                    window,
                    &crate::fl!("confirmation-overwrite-all"),
                    ID_OVERWRITE_ALL,
                    (start_x + btn_w + gap, btn_y, btn_w, btn_h),
                )?;
                make_button(
                    instance,
                    window,
                    &crate::fl!("confirmation-overwrite-skip"),
                    ID_SKIP,
                    (start_x + (btn_w + gap) * 2, btn_y, btn_w, btn_h),
                )?;
                make_button(
                    instance,
                    window,
                    &crate::fl!("confirmation-overwrite-skip-all"),
                    ID_SKIP_ALL,
                    (start_x + (btn_w + gap) * 3, btn_y, btn_w, btn_h),
                )?;
                make_button(
                    instance,
                    window,
                    &crate::fl!("common-cancel"),
                    ID_CANCEL,
                    (start_x + (btn_w + gap) * 4, btn_y, btn_w, btn_h),
                )?;
            }
            DialogHelper::apply_font_to_controls(
                window,
                &[
                    ID_LABEL,
                    ID_OVERWRITE,
                    ID_OVERWRITE_ALL,
                    ID_SKIP,
                    ID_SKIP_ALL,
                    ID_CANCEL,
                ],
                h_font,
            );
        } else {
            // 3ボタン: 中央揃え
            let gap = 10;
            let total = 3 * btn_w + 2 * gap;
            let start_x = (400 - total) / 2;
            unsafe {
                make_button(
                    instance,
                    window,
                    &crate::fl!("common-ok"),
                    ID_OVERWRITE,
                    (start_x, btn_y, btn_w, btn_h),
                )?;
                make_button(
                    instance,
                    window,
                    &crate::fl!("confirmation-overwrite-skip"),
                    ID_SKIP,
                    (start_x + btn_w + gap, btn_y, btn_w, btn_h),
                )?;
                make_button(
                    instance,
                    window,
                    &crate::fl!("common-cancel"),
                    ID_CANCEL,
                    (start_x + (btn_w + gap) * 2, btn_y, btn_w, btn_h),
                )?;
            }
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_LABEL, ID_OVERWRITE, ID_SKIP, ID_CANCEL],
                h_font,
            );
        }

        Ok(())
    }
}

impl DialogHandler for DialogState {
    fn on_create(&mut self, window: HWND) -> LRESULT {
        let (file_name, h_font, show_all) =
            (self.file_name.clone(), self.h_font, self.show_all_buttons);
        if let Err(e) = unsafe { Self::create_controls(window, &file_name, h_font, show_all) } {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return LRESULT(-1);
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        self.result = match id {
            ID_OVERWRITE => OverwriteChoice::Overwrite,
            ID_OVERWRITE_ALL => OverwriteChoice::OverwriteAll,
            ID_SKIP => OverwriteChoice::Skip,
            ID_SKIP_ALL => OverwriteChoice::SkipAll,
            _ => OverwriteChoice::Cancel,
        };
        DialogHelper::restore_parent_and_close(window);
        LRESULT(0)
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
    /// - `show_all_buttons`: 複数ファイル操作中は `true`（「すべて上書き」「すべてスキップ」を表示）
    pub fn show(&self, file_name: &str, h_font: HFONT, show_all_buttons: bool) -> OverwriteChoice {
        let class_name = w!("NextFilerOverwriteConfirmDialog");

        let state = Rc::new(RefCell::new(DialogState {
            result: OverwriteChoice::Cancel,
            file_name: file_name.to_string(),
            h_font,
            show_all_buttons,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let (dialog_width, dialog_height) = if show_all_buttons {
            (600, 140)
        } else {
            (420, 140)
        };

        let title = crate::fl!("confirmation-overwrite-title");
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: dialog_width,
                height: dialog_height,
                style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
                ex_style: WINDOW_EX_STYLE::default(),
                wnd_proc: dialog_wnd_proc::<DialogState>,
                state_ptr: state_ptr as *mut _,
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
                return OverwriteChoice::Cancel;
            }
        };

        DialogHelper::run_modal_loop(self.parent, handle);

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result
    }
}
