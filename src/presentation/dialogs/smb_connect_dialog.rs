use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BS_AUTOCHECKBOX, CreateWindowExW, ES_PASSWORD, GetDlgItem, GetWindowTextLengthW,
    GetWindowTextW, HMENU, SendMessageW, SetWindowTextW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_BORDER,
    WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

/// BST_CHECKED: チェックされた状態
const BST_CHECKED: isize = 1;
use windows::core::{PCWSTR, w};

use crate::infrastructure::smb_filesystem::SmbCredential;
use crate::presentation::constants::id;
use crate::presentation::dialogs::dialog_helper::{DialogHelper, WindowCreateParams};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};

// コントロールID
const ID_SERVER_LABEL: i32 = 101;
const ID_SERVER_EDIT: i32 = 102;
const ID_SHARE_LABEL: i32 = 103;
const ID_SHARE_EDIT: i32 = 104;
const ID_USE_CREDS: i32 = 105;
const ID_USER_LABEL: i32 = 106;
const ID_USER_EDIT: i32 = 107;
const ID_PASS_LABEL: i32 = 108;
const ID_PASS_EDIT: i32 = 109;
const ID_DOMAIN_LABEL: i32 = 110;
const ID_DOMAIN_EDIT: i32 = 111;
const ID_SAVE_CREDS: i32 = 112;
const ID_CONNECT: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

/// ダイアログの結果。
pub struct SmbConnectResult {
    pub server: String,
    pub share: String,
    pub credential: Option<SmbCredential>,
    pub save_credentials: bool,
}

struct DialogState {
    result: Option<SmbConnectResult>,
    h_font: HFONT,
    dpi: u32,
    initial_server: String,
    initial_share: String,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // DPIスケーリング: 全座標・サイズを 96 DPI 基準値から変換する
        let scale = |v: i32| -> i32 { v * dpi as i32 / 96 };
        let instance = unsafe {
            GetModuleHandleW(None).map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-get-module-handle-failed",
                    message = e.to_string()
                ))
            })?
        };

        macro_rules! create_static {
            ($text:expr, $x:expr, $y:expr, $w:expr, $h:expr, $id:expr) => {{
                let text_wide: Vec<u16> = $text.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("STATIC"),
                        PCWSTR(text_wide.as_ptr()),
                        WS_CHILD | WS_VISIBLE,
                        scale($x),
                        scale($y),
                        scale($w),
                        scale($h),
                        Some(window),
                        Some(HMENU($id as isize as *mut _)),
                        Some(instance.into()),
                        None,
                    )
                    .map_err(|e| {
                        anyhow::anyhow!(crate::fl!(
                            "error-failed-to-create",
                            name = "static",
                            message = e.to_string()
                        ))
                    })?
                }
            }};
        }

        macro_rules! create_edit {
            ($x:expr, $y:expr, $w:expr, $h:expr, $id:expr, $extra_style:expr) => {{
                unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0),
                        w!("EDIT"),
                        w!(""),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | $extra_style,
                        scale($x),
                        scale($y),
                        scale($w),
                        scale($h),
                        Some(window),
                        Some(HMENU($id as isize as *mut _)),
                        Some(instance.into()),
                        None,
                    )
                    .map_err(|e| {
                        anyhow::anyhow!(crate::fl!(
                            "error-failed-to-create",
                            name = "edit",
                            message = e.to_string()
                        ))
                    })?
                }
            }};
        }

        macro_rules! create_checkbox {
            ($text:expr, $x:expr, $y:expr, $w:expr, $h:expr, $id:expr) => {{
                let text_wide: Vec<u16> = $text.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        w!("BUTTON"),
                        PCWSTR(text_wide.as_ptr()),
                        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                        scale($x),
                        scale($y),
                        scale($w),
                        scale($h),
                        Some(window),
                        Some(HMENU($id as isize as *mut _)),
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
                }
            }};
        }

        // サーバー行 (96 DPI 基準: y=20)
        create_static!(
            crate::fl!("smb-connect-dialog-server"),
            20,
            22,
            100,
            20,
            ID_SERVER_LABEL
        );
        create_edit!(130, 20, 240, 22, ID_SERVER_EDIT, WINDOW_STYLE(0));

        // 共有名行 (96 DPI 基準: y=55)
        create_static!(
            crate::fl!("smb-connect-dialog-share"),
            20,
            57,
            100,
            20,
            ID_SHARE_LABEL
        );
        create_edit!(130, 55, 240, 22, ID_SHARE_EDIT, WINDOW_STYLE(0));

        // 「認証情報を指定する」チェックボックス (96 DPI 基準: y=90)
        create_checkbox!(
            crate::fl!("smb-connect-dialog-use-credentials"),
            20,
            90,
            350,
            22,
            ID_USE_CREDS
        );

        // 認証情報フィールド (96 DPI 基準: y=122, 152, 182) — 初期状態は無効
        create_static!(
            crate::fl!("smb-connect-dialog-username"),
            40,
            124,
            80,
            20,
            ID_USER_LABEL
        );
        create_edit!(130, 122, 240, 22, ID_USER_EDIT, WINDOW_STYLE(0));

        create_static!(
            crate::fl!("smb-connect-dialog-password"),
            40,
            156,
            80,
            20,
            ID_PASS_LABEL
        );
        create_edit!(
            130,
            154,
            240,
            22,
            ID_PASS_EDIT,
            WINDOW_STYLE(ES_PASSWORD as u32)
        );

        create_static!(
            crate::fl!("smb-connect-dialog-domain"),
            40,
            188,
            80,
            20,
            ID_DOMAIN_LABEL
        );
        create_edit!(130, 186, 240, 22, ID_DOMAIN_EDIT, WINDOW_STYLE(0));

        // 「認証情報を保存する」チェックボックス (96 DPI 基準: y=220)
        create_checkbox!(
            crate::fl!("smb-connect-dialog-save-credentials"),
            20,
            220,
            350,
            22,
            ID_SAVE_CREDS
        );

        // 接続ボタン / キャンセルボタン (96 DPI 基準: y=255)
        let connect_label = crate::fl!("smb-connect-dialog-connect");
        let connect_wide: Vec<u16> = connect_label
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::BS_DEFPUSHBUTTON;
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(connect_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
                scale(175),
                scale(255),
                scale(96),
                scale(30),
                Some(window),
                Some(HMENU(ID_CONNECT as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "connect button",
                    message = e.to_string()
                ))
            })?;

            let cancel_label = crate::fl!("common-cancel");
            let cancel_wide: Vec<u16> = cancel_label
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("BUTTON"),
                PCWSTR(cancel_wide.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                scale(280),
                scale(255),
                scale(96),
                scale(30),
                Some(window),
                Some(HMENU(ID_CANCEL_BTN as isize as *mut _)),
                Some(instance.into()),
                None,
            )
            .map_err(|e| {
                anyhow::anyhow!(crate::fl!(
                    "error-failed-to-create",
                    name = "cancel button",
                    message = e.to_string()
                ))
            })?;
        }

        // フォント適用
        let all_ids = [
            ID_SERVER_LABEL,
            ID_SERVER_EDIT,
            ID_SHARE_LABEL,
            ID_SHARE_EDIT,
            ID_USE_CREDS,
            ID_USER_LABEL,
            ID_USER_EDIT,
            ID_PASS_LABEL,
            ID_PASS_EDIT,
            ID_DOMAIN_LABEL,
            ID_DOMAIN_EDIT,
            ID_SAVE_CREDS,
            ID_CONNECT,
            ID_CANCEL_BTN,
        ];
        DialogHelper::apply_font_to_controls(window, &all_ids, h_font);

        // 認証フィールドを初期無効化
        Self::set_cred_fields_enabled(window, false);

        Ok(())
    }

    fn set_cred_fields_enabled(window: HWND, enabled: bool) {
        let cred_ids = [
            ID_USER_LABEL,
            ID_USER_EDIT,
            ID_PASS_LABEL,
            ID_PASS_EDIT,
            ID_DOMAIN_LABEL,
            ID_DOMAIN_EDIT,
            ID_SAVE_CREDS,
        ];
        for id in cred_ids {
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(window), id) {
                    let _ = EnableWindow(ctrl, enabled);
                }
            }
        }
    }

    fn get_edit_text(window: HWND, ctrl_id: i32) -> String {
        unsafe {
            let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
                return String::new();
            };
            let len = GetWindowTextLengthW(ctrl);
            if len == 0 {
                return String::new();
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            GetWindowTextW(ctrl, &mut buf);
            String::from_utf16_lossy(&buf[..len as usize])
        }
    }

    fn is_checked(window: HWND, ctrl_id: i32) -> bool {
        unsafe {
            let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) else {
                return false;
            };
            SendMessageW(ctrl, BM_GETCHECK, None, None).0 == BST_CHECKED
        }
    }

    fn validate_and_collect(&self, window: HWND) -> Option<SmbConnectResult> {
        let server = Self::get_edit_text(window, ID_SERVER_EDIT);
        if server.trim().is_empty() {
            DialogHelper::show_error_message(
                window,
                &crate::fl!("smb-connect-dialog-title"),
                &crate::fl!("smb-connect-dialog-error-empty-server"),
            );
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(window), ID_SERVER_EDIT) {
                    let _ = SetFocus(Some(ctrl));
                }
            }
            return None;
        }

        let share = Self::get_edit_text(window, ID_SHARE_EDIT);
        if share.trim().is_empty() {
            DialogHelper::show_error_message(
                window,
                &crate::fl!("smb-connect-dialog-title"),
                &crate::fl!("smb-connect-dialog-error-empty-share"),
            );
            unsafe {
                if let Ok(ctrl) = GetDlgItem(Some(window), ID_SHARE_EDIT) {
                    let _ = SetFocus(Some(ctrl));
                }
            }
            return None;
        }

        let use_creds = Self::is_checked(window, ID_USE_CREDS);
        let credential = if use_creds {
            let username = Self::get_edit_text(window, ID_USER_EDIT);
            if username.trim().is_empty() {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &crate::fl!("smb-connect-dialog-error-empty-username"),
                );
                unsafe {
                    if let Ok(ctrl) = GetDlgItem(Some(window), ID_USER_EDIT) {
                        let _ = SetFocus(Some(ctrl));
                    }
                }
                return None;
            }

            let password = Self::get_edit_text(window, ID_PASS_EDIT);
            if password.is_empty() {
                DialogHelper::show_error_message(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &crate::fl!("smb-connect-dialog-error-empty-password"),
                );
                unsafe {
                    if let Ok(ctrl) = GetDlgItem(Some(window), ID_PASS_EDIT) {
                        let _ = SetFocus(Some(ctrl));
                    }
                }
                return None;
            }

            let domain_raw = Self::get_edit_text(window, ID_DOMAIN_EDIT);
            let domain = if domain_raw.trim().is_empty() {
                None
            } else {
                Some(domain_raw)
            };

            Some(SmbCredential {
                username,
                password,
                domain,
            })
        } else {
            None
        };

        let save_credentials = use_creds && Self::is_checked(window, ID_SAVE_CREDS);

        Some(SmbConnectResult {
            server,
            share,
            credential,
            save_credentials,
        })
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("SmbConnectDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        // 初期値をエディットコントロールに設定する
        unsafe {
            if !self.initial_server.is_empty()
                && let Ok(ctrl) = GetDlgItem(Some(window), ID_SERVER_EDIT)
            {
                let wide: Vec<u16> = self
                    .initial_server
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
            }
            if !self.initial_share.is_empty()
                && let Ok(ctrl) = GetDlgItem(Some(window), ID_SHARE_EDIT)
            {
                let wide: Vec<u16> = self
                    .initial_share
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
            }
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32) -> LRESULT {
        match id {
            ID_USE_CREDS => {
                let enabled = Self::is_checked(window, ID_USE_CREDS);
                Self::set_cred_fields_enabled(window, enabled);
            }
            ID_CONNECT => {
                if let Some(result) = self.validate_and_collect(window) {
                    self.result = Some(result);
                    DialogHelper::restore_parent_and_close(window);
                }
            }
            ID_CANCEL_BTN => {
                DialogHelper::restore_parent_and_close(window);
            }
            _ => {}
        }
        LRESULT(0)
    }

    fn on_message(
        &mut self,
        _window: HWND,
        _message: u32,
        _wparam: WPARAM,
        _lparam: LPARAM,
    ) -> Option<LRESULT> {
        None
    }
}

pub struct SmbConnectDialog;

impl SmbConnectDialog {
    /// モーダルダイアログを表示する。
    /// OKが押されて検証に成功すれば `Some(result)`、それ以外は `None`。
    /// `initial_server` / `initial_share` を指定すると対応フィールドに初期値が入力される。
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial_server: Option<&str>,
        initial_share: Option<&str>,
    ) -> Option<SmbConnectResult> {
        // 親ウィンドウのDPIを取得し、コントロールとウィンドウサイズをスケーリングする
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };
        let scale = |v: i32| -> i32 { v * dpi as i32 / 96 };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            dpi,
            initial_server: initial_server.unwrap_or("").to_string(),
            initial_share: initial_share.unwrap_or("").to_string(),
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("smb-connect-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerSmbConnectDialog"),
            title: &title,
            width: scale(400),
            height: scale(300),
            style: WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE | WS_BORDER,
            ex_style: WINDOW_EX_STYLE::default(),
            wnd_proc: dialog_wnd_proc::<DialogState>,
            state_ptr: state_ptr as *mut _,
            dpi,
        });

        match handle {
            Ok(hwnd) => {
                DialogHelper::run_modal_loop(parent, hwnd);
                state.borrow_mut().result.take()
            }
            Err(e) => {
                log::error!("SmbConnectDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                None
            }
        }
    }
}
