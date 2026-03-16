use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::Graphics::Gdi::{CreateFontIndirectW, DeleteObject, HFONT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GetDlgItem, HMENU, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageW, SystemParametersInfoW, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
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
const ID_SKIP: i32 = 104;
const ID_APPLY_ALL: i32 = 106;

/// BM_GETCHECK: チェックボックスの状態を取得するメッセージ
const BM_GETCHECK: u32 = 0x00F0;
/// BST_CHECKED: チェックされた状態
const BST_CHECKED: isize = 1;

struct DialogState {
    result: OverwriteChoice,
    file_name: String,
    h_font: HFONT,
    /// 複数ファイル操作中は true（「以降に適用」チェックボックスを表示）
    show_checkbox: bool,
}

impl DialogState {
    unsafe fn create_controls(
        window: HWND,
        file_name: &str,
        h_font: HFONT,
        show_checkbox: bool,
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
        // SS_EDITCONTROL (0x2000): \n を改行として扱う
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
                20,
                15,
                360,
                52,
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

        // 「以降に適用」チェックボックス（複数ファイル操作時のみ）
        // BS_AUTOCHECKBOX = 3
        if show_checkbox {
            let cb_text = crate::fl!("confirmation-overwrite-apply-to-all");
            let cb_wide: Vec<u16> = cb_text
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(cb_wide.as_ptr()),
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(3),
                    20,
                    75,
                    360,
                    20,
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

        // 複数ファイル時: [OK] [スキップ] [キャンセル]、右端=380
        // 単ファイル時:   [OK] [キャンセル]、右端=380（スキップ≡キャンセルのため省略）
        let btn_y = if show_checkbox { 110 } else { 85 };
        let btn_w = 96;
        let gap = 10;

        if show_checkbox {
            // 3ボタン: OK=72, Skip=178, Cancel=284
            let ok_x = 380 - (3 * btn_w + 2 * gap); // 72
            let skip_x = ok_x + btn_w + gap;         // 178
            let cancel_x = skip_x + btn_w + gap;     // 284

            let skip_text = crate::fl!("confirmation-overwrite-skip");
            let skip_wide: Vec<u16> = skip_text
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("BUTTON"),
                    PCWSTR(skip_wide.as_ptr()),
                    WS_CHILD | WS_VISIBLE,
                    skip_x,
                    btn_y,
                    btn_w,
                    30,
                    Some(window),
                    Some(HMENU(ID_SKIP as isize as *mut _)),
                    Some(instance.into()),
                    None,
                )
                .map_err(|e| anyhow::anyhow!("Failed to create skip button: {}", e))?
            };

            DialogHelper::create_ok_cancel_buttons(window, ok_x, btn_y, cancel_x, btn_y, h_font)?;
            DialogHelper::apply_font_to_controls(
                window,
                &[ID_LABEL, ID_APPLY_ALL, ID_SKIP],
                h_font,
            );
        } else {
            // 2ボタン: OK=178, Cancel=284
            let ok_x = 380 - (2 * btn_w + gap); // 178
            let cancel_x = ok_x + btn_w + gap;  // 284

            DialogHelper::create_ok_cancel_buttons(window, ok_x, btn_y, cancel_x, btn_y, h_font)?;
            DialogHelper::apply_font_to_controls(window, &[ID_LABEL], h_font);
        }

        Ok(())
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
        let (file_name, h_font, show_checkbox) =
            (self.file_name.clone(), self.h_font, self.show_checkbox);
        if let Err(e) = unsafe { Self::create_controls(window, &file_name, h_font, show_checkbox) }
        {
            log::error!(
                "{}",
                crate::fl!("error-dialog-show-failed", message = e.to_string())
            );
            return LRESULT(-1);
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
}

/// h_font が null の場合にシステムメニューフォントを作成する
fn create_system_menu_font() -> Option<HFONT> {
    unsafe {
        let mut ncm = NONCLIENTMETRICSW {
            cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            Some(&mut ncm as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .ok()?;
        Some(CreateFontIndirectW(&ncm.lfMenuFont))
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

        // h_font が null の場合はシステムフォントを作成する
        let fallback_font = if h_font.0.is_null() {
            create_system_menu_font()
        } else {
            None
        };
        let effective_font = fallback_font.unwrap_or(h_font);

        let show_checkbox = show_all_buttons;
        let state = Rc::new(RefCell::new(DialogState {
            result: OverwriteChoice::Cancel,
            file_name: file_name.to_string(),
            h_font: effective_font,
            show_checkbox,
        }));

        let state_ptr = Rc::into_raw(state.clone());

        let dialog_height = if show_checkbox { 160 } else { 140 };

        let title = crate::fl!("confirmation-overwrite-title");
        let handle = DialogHelper::register_and_create_window(
            crate::presentation::dialogs::dialog_helper::WindowCreateParams {
                parent: self.parent,
                class_name,
                title: &title,
                width: 400,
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

        // フォールバックフォントを解放する
        if let Some(f) = fallback_font {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }

        let state = unsafe { Rc::from_raw(state_ptr) };
        state.borrow().result
    }
}
