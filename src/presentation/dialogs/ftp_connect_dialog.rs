//! FTP / FTPS 接続ダイアログ（#871）。
//!
//! host / port / user / password と「FTPS (TLS) を使う」「匿名接続」「資格情報を保存する」を
//! 収集する。`sftp_connect_dialog` と同じ `ControlBuilder` + `DialogHandler` + `dialog_wnd_proc`
//! 構成。FTPS チェックは既定オン（暗号化推奨）で、オフ（平文 FTP）にすると警告ラベルを表示する。
//! 匿名チェックで user/password 欄を無効化し、`anonymous` ログインを使う。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_PASSWORD,
    GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowPos, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE,
    WINDOW_STYLE, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU,
    WS_VISIBLE,
};
use windows::core::w;

use crate::domain::credential::Credential;
use crate::presentation::constants::id;
use crate::presentation::dialogs::control_builder::{ControlBuilder, GroupMember};
use crate::presentation::dialogs::dialog_helper::{
    DialogHelper, WindowCreateParams, scale_to_dpi as s,
};
use crate::presentation::dialogs::handler::{DialogHandler, dialog_wnd_proc};
use crate::presentation::dialogs::layout_constants::{BUTTON_AREA_TOP_MARGIN, DIALOG_WIDTH};

/// BST_CHECKED / BST_UNCHECKED。
const BST_CHECKED: isize = 1;
const BST_UNCHECKED: isize = 0;

/// 匿名接続時に使うユーザー名／パスワード（メールアドレス風）。
const ANON_USER: &str = "anonymous";
const ANON_PASS: &str = "anonymous@nextfiler";

// コントロール ID
const ID_HOST_LABEL: i32 = 101;
const ID_HOST_EDIT: i32 = 102;
const ID_PORT_LABEL: i32 = 103;
const ID_PORT_EDIT: i32 = 104;
const ID_USER_LABEL: i32 = 105;
const ID_USER_EDIT: i32 = 106;
const ID_PASS_LABEL: i32 = 107;
const ID_PASS_EDIT: i32 = 108;
const ID_ANON: i32 = 109;
const ID_SECURE: i32 = 110;
const ID_WARN: i32 = 111;
const ID_SAVE_CREDS: i32 = 112;
const ID_CONNECT: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

// レイアウト定数（96 DPI 基準）
const MARGIN_LEFT: i32 = 20;
const LABEL_WIDTH: i32 = 100;
const EDIT_X: i32 = 130;
const EDIT_WIDTH: i32 = DIALOG_WIDTH - 12 - EDIT_X;
const EDIT_HEIGHT: i32 = 22;
const CHECKBOX_WIDTH: i32 = DIALOG_WIDTH - 12 - MARGIN_LEFT;

const HOST_Y: i32 = 20;
const PORT_Y: i32 = 55;
const USER_Y: i32 = 90;
const PASS_Y: i32 = 125;
const ANON_Y: i32 = 160;
const SECURE_Y: i32 = 192;
const WARN_Y: i32 = 224;
const SAVE_CREDS_Y: i32 = 252;
const BUTTON_Y: i32 = 298;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

const ALL_CONTROL_IDS: [i32; 14] = [
    ID_HOST_LABEL,
    ID_HOST_EDIT,
    ID_PORT_LABEL,
    ID_PORT_EDIT,
    ID_USER_LABEL,
    ID_USER_EDIT,
    ID_PASS_LABEL,
    ID_PASS_EDIT,
    ID_ANON,
    ID_SECURE,
    ID_WARN,
    ID_SAVE_CREDS,
    ID_CONNECT,
    ID_CANCEL_BTN,
];

/// FTP 接続ダイアログの結果。presentation の接続フローがこれを受けて証明書 TOFU・
/// 資格情報の永続化・FS 解決を行う。
pub struct FtpConnectResult {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// FTPS（Explicit TLS）を使うか。
    pub secure: bool,
    /// ユーザー名／パスワード（匿名なら `anonymous` / メールアドレス風）。
    pub credential: Credential,
    pub save_credentials: bool,
}

struct DialogState {
    result: Option<FtpConnectResult>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    initial_host: String,
    initial_port: u16,
    initial_user: String,
    initial_secure: bool,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL: これが無いと単一行 EDIT は表示幅の右端でキー入力を捨てる（Win32 既定）。
        // ホスト名やユーザー名、パスワードは表示幅より長くなりうるため必須（#985）。
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let pass_style = edit_style | WINDOW_STYLE(ES_PASSWORD as u32);
        let checkbox_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);

        let text_edit = |y: i32, label_id: i32, edit_id: i32, label: &str| -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .text(label)
                .rect(MARGIN_LEFT, y + 2, LABEL_WIDTH, 20)
                .id(label_id)
                .build()?;
            ControlBuilder::new(window, dpi)
                .class(w!("EDIT"))
                .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                .style(edit_style)
                .rect(EDIT_X, y, EDIT_WIDTH, EDIT_HEIGHT)
                .id(edit_id)
                .build()?;
            Ok(())
        };
        text_edit(
            HOST_Y,
            ID_HOST_LABEL,
            ID_HOST_EDIT,
            &crate::fl!("ftp-connect-dialog-host"),
        )?;
        text_edit(
            PORT_Y,
            ID_PORT_LABEL,
            ID_PORT_EDIT,
            &crate::fl!("ftp-connect-dialog-port"),
        )?;
        text_edit(
            USER_Y,
            ID_USER_LABEL,
            ID_USER_EDIT,
            &crate::fl!("ftp-connect-dialog-user"),
        )?;

        // パスワード行
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("ftp-connect-dialog-password"))
            .rect(MARGIN_LEFT, PASS_Y + 2, LABEL_WIDTH, 20)
            .id(ID_PASS_LABEL)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("EDIT"))
            .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
            .style(pass_style)
            .rect(EDIT_X, PASS_Y, EDIT_WIDTH, EDIT_HEIGHT)
            .id(ID_PASS_EDIT)
            .build()?;

        // 匿名接続チェックボックス
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("ftp-connect-dialog-anonymous"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, ANON_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_ANON)
            .build()?;

        // FTPS（TLS）チェックボックス
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("ftp-connect-dialog-use-tls"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SECURE_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SECURE)
            .build()?;

        // 平文警告ラベル（FTPS オフ時のみ表示）
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("ftp-connect-dialog-plain-warning"))
            .rect(MARGIN_LEFT, WARN_Y, CHECKBOX_WIDTH, 20)
            .id(ID_WARN)
            .build()?;

        // 資格情報を保存するチェックボックス
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("ftp-connect-dialog-save-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SAVE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SAVE_CREDS)
            .build()?;

        // 接続 / キャンセルボタン
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("ftp-connect-dialog-connect"))
            .style(WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32))
            .rect_raw(btn_xs[0], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CONNECT)
            .build()?;
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("common-cancel"))
            // ボタン帯の 2 個目。矢印キーで隣のボタンへ移れる Win32 の作法を残す（#1697）。
            .group_member(GroupMember::Button)
            .style(WS_CHILD | WS_VISIBLE)
            .rect_raw(btn_xs[1], s(BUTTON_Y, dpi), s(96, dpi), s(30, dpi))
            .id(ID_CANCEL_BTN)
            .build()?;

        DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, h_font);
        Ok(())
    }

    /// 匿名チェックに応じて user/password 欄を有効／無効化する。
    fn set_anon_fields_enabled(window: HWND, anon: bool) {
        let set = |ctrl_id: i32, enabled: bool| unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = EnableWindow(ctrl, enabled);
            }
        };
        set(ID_USER_LABEL, !anon);
        set(ID_USER_EDIT, !anon);
        set(ID_PASS_LABEL, !anon);
        set(ID_PASS_EDIT, !anon);
    }

    /// FTPS チェックに応じて平文警告ラベルの表示／非表示を切り替える。
    fn update_plain_warning(window: HWND, secure: bool) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_WARN) {
                let _ = ShowWindow(ctrl, if secure { SW_HIDE } else { SW_SHOW });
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

    fn set_edit_text(window: HWND, ctrl_id: i32, text: &str) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = SetWindowTextW(ctrl, windows::core::PCWSTR(wide.as_ptr()));
            }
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

    fn set_checked(window: HWND, ctrl_id: i32, checked: bool) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let state = if checked { BST_CHECKED } else { BST_UNCHECKED };
                SendMessageW(ctrl, BM_SETCHECK, Some(WPARAM(state as usize)), None);
            }
        }
    }

    fn error(window: HWND, msg: &str, focus_id: i32) {
        DialogHelper::show_error_message(window, &crate::fl!("ftp-connect-dialog-title"), msg);
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), focus_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }

    fn validate_and_collect(&self, window: HWND) -> Option<FtpConnectResult> {
        let input = FtpConnectInput {
            host: Self::get_edit_text(window, ID_HOST_EDIT),
            port: Self::get_edit_text(window, ID_PORT_EDIT),
            user: Self::get_edit_text(window, ID_USER_EDIT),
            password: Self::get_edit_text(window, ID_PASS_EDIT),
            anon: Self::is_checked(window, ID_ANON),
            secure: Self::is_checked(window, ID_SECURE),
            save_creds: Self::is_checked(window, ID_SAVE_CREDS),
        };
        match collect_result(input) {
            Ok(result) => Some(result),
            Err(field) => {
                let (ctrl_id, message) = match field {
                    FtpConnectField::Host => (
                        ID_HOST_EDIT,
                        crate::fl!("ftp-connect-dialog-error-empty-host"),
                    ),
                    FtpConnectField::Port => (
                        ID_PORT_EDIT,
                        crate::fl!("ftp-connect-dialog-error-invalid-port"),
                    ),
                    FtpConnectField::User => (
                        ID_USER_EDIT,
                        crate::fl!("ftp-connect-dialog-error-empty-user"),
                    ),
                    FtpConnectField::Password => (
                        ID_PASS_EDIT,
                        crate::fl!("ftp-connect-dialog-error-empty-password"),
                    ),
                };
                Self::error(window, &message, ctrl_id);
                None
            }
        }
    }
}

/// ダイアログの各欄の生の入力。
struct FtpConnectInput {
    host: String,
    port: String,
    user: String,
    password: String,
    anon: bool,
    secure: bool,
    save_creds: bool,
}

/// 入力が足りない・不正な欄（判定の順に並べる）。
#[derive(Debug, PartialEq, Eq)]
enum FtpConnectField {
    Host,
    Port,
    User,
    Password,
}

/// 入力を検証して接続結果を組む。空・不正の欄があればその欄を返す。
///
/// host / user は前後の空白（タブ・全角空白を含む）を落とした値を入れる（#2510。#2506 の SMB と揃える）。
/// 残すと証明書 TOFU の記録・資格情報の保存・プロファイル・VirtualPath へ空白ごと流れ、
/// 同じ接続先が別エントリになる。password は空白も文字の一部なので落とさない。
/// 匿名接続は `ANON_USER` / `ANON_PASS` の固定値を使い、user / password 欄は見ない。
fn collect_result(input: FtpConnectInput) -> Result<FtpConnectResult, FtpConnectField> {
    let host = input.host.trim();
    if host.is_empty() {
        return Err(FtpConnectField::Host);
    }

    // ポート: 空なら既定 21、非空は u16 として妥当であること。
    let port_raw = input.port.trim();
    let port = if port_raw.is_empty() {
        21
    } else {
        match port_raw.parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => return Err(FtpConnectField::Port),
        }
    };

    let (user, credential) = if input.anon {
        (
            ANON_USER.to_string(),
            Credential::UsernamePassword {
                username: ANON_USER.to_string(),
                domain: None,
                password: ANON_PASS.to_string(),
            },
        )
    } else {
        let user = input.user.trim();
        if user.is_empty() {
            return Err(FtpConnectField::User);
        }
        if input.password.is_empty() {
            return Err(FtpConnectField::Password);
        }
        (
            user.to_string(),
            Credential::UsernamePassword {
                username: user.to_string(),
                domain: None,
                password: input.password,
            },
        )
    };

    Ok(FtpConnectResult {
        host: host.to_string(),
        port,
        user,
        secure: input.secure,
        credential,
        save_credentials: input.save_creds,
    })
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("FtpConnectDialog: failed to create controls: {}", e);
            DialogHelper::restore_parent_and_close(window);
            return LRESULT(0);
        }
        if !self.initial_host.is_empty() {
            Self::set_edit_text(window, ID_HOST_EDIT, &self.initial_host);
        }
        Self::set_edit_text(window, ID_PORT_EDIT, &self.initial_port.to_string());
        if !self.initial_user.is_empty() {
            Self::set_edit_text(window, ID_USER_EDIT, &self.initial_user);
        }
        // FTPS 既定オン。警告ラベルは初期状態に合わせて表示制御。
        Self::set_checked(window, ID_SECURE, self.initial_secure);
        Self::set_checked(window, ID_SAVE_CREDS, true);
        Self::set_anon_fields_enabled(window, false);
        Self::update_plain_warning(window, self.initial_secure);
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_ANON => {
                let anon = Self::is_checked(window, ID_ANON);
                Self::set_anon_fields_enabled(window, anon);
            }
            ID_SECURE => {
                let secure = Self::is_checked(window, ID_SECURE);
                Self::update_plain_warning(window, secure);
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

    fn button_area_top(&self) -> Option<i32> {
        Some(s(BUTTON_AREA_TOP, self.dpi))
    }

    fn on_dpi_changed(&mut self, window: HWND, new_dpi: u32, suggested_rect: &RECT) -> LRESULT {
        self.dpi = new_dpi;
        if let Some(new_font) = DialogHelper::create_dialog_font(new_dpi) {
            DialogHelper::apply_font_to_controls(window, &ALL_CONTROL_IDS, new_font);
            if let Some(old) = self.owned_font.replace(new_font) {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }
        let dpi = new_dpi;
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
        let controls: &[(i32, i32, i32, i32, i32)] = &[
            (ID_HOST_LABEL, MARGIN_LEFT, HOST_Y + 2, LABEL_WIDTH, 20),
            (ID_HOST_EDIT, EDIT_X, HOST_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_PORT_LABEL, MARGIN_LEFT, PORT_Y + 2, LABEL_WIDTH, 20),
            (ID_PORT_EDIT, EDIT_X, PORT_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_USER_LABEL, MARGIN_LEFT, USER_Y + 2, LABEL_WIDTH, 20),
            (ID_USER_EDIT, EDIT_X, USER_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_PASS_LABEL, MARGIN_LEFT, PASS_Y + 2, LABEL_WIDTH, 20),
            (ID_PASS_EDIT, EDIT_X, PASS_Y, EDIT_WIDTH, EDIT_HEIGHT),
            (ID_ANON, MARGIN_LEFT, ANON_Y, CHECKBOX_WIDTH, EDIT_HEIGHT),
            (
                ID_SECURE,
                MARGIN_LEFT,
                SECURE_Y,
                CHECKBOX_WIDTH,
                EDIT_HEIGHT,
            ),
            (ID_WARN, MARGIN_LEFT, WARN_Y, CHECKBOX_WIDTH, 20),
            (
                ID_SAVE_CREDS,
                MARGIN_LEFT,
                SAVE_CREDS_Y,
                CHECKBOX_WIDTH,
                EDIT_HEIGHT,
            ),
        ];
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        unsafe {
            for &(cid, x, y, wid, h) in controls {
                if let Ok(ctrl) = GetDlgItem(Some(window), cid) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        s(x, dpi),
                        s(y, dpi),
                        s(wid, dpi),
                        s(h, dpi),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            for (bid, bx) in [(ID_CONNECT, btn_xs[0]), (ID_CANCEL_BTN, btn_xs[1])] {
                if let Ok(ctrl) = GetDlgItem(Some(window), bid) {
                    let _ = SetWindowPos(
                        ctrl,
                        None,
                        bx,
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

pub struct FtpConnectDialog;

impl FtpConnectDialog {
    /// モーダルダイアログを表示する。接続が押されて検証に成功すれば `Some(result)`。
    /// `initial_*` を指定するとフィールドの初期値になる（アドレスバー `ftp://user@host:port` から
    /// フォールバックで開く場合など）。
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
    ) -> Option<FtpConnectResult> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            owned_font: None,
            dpi,
            initial_host: initial_host.unwrap_or("").to_string(),
            initial_port: initial_port.unwrap_or(21),
            initial_user: initial_user.unwrap_or("").to_string(),
            // 既定は FTPS 推奨（オン）。アドレスバー ftp:// で開いた場合のみ平文既定。
            initial_secure: initial_secure.unwrap_or(true),
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("ftp-connect-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerFtpConnectDialog"),
            title: &title,
            width: s(DIALOG_WIDTH, dpi),
            height: s(DIALOG_CLIENT_HEIGHT, dpi),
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
                log::error!("FtpConnectDialog: failed to create window: {}", e);
                unsafe {
                    let _ = Rc::from_raw(state_ptr);
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> FtpConnectInput {
        FtpConnectInput {
            host: "example.com".into(),
            port: "2121".into(),
            user: "alice".into(),
            password: "pw".into(),
            anon: false,
            secure: true,
            save_creds: true,
        }
    }

    fn username_password(result: &FtpConnectResult) -> (&str, &str) {
        let Credential::UsernamePassword {
            username, password, ..
        } = &result.credential
        else {
            panic!("unexpected credential");
        };
        (username, password)
    }

    /// collect_result(): host / user の前後の空白（タブ・全角空白を含む）を落とす（#2510）
    #[test]
    fn collect_result_trims_host_and_user() {
        let got = collect_result(FtpConnectInput {
            host: " \texample.com\u{3000}".into(),
            user: "  alice ".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(got.host, "example.com");
        assert_eq!(got.user, "alice");
        assert_eq!(username_password(&got).0, "alice");
        assert_eq!(got.port, 2121);
        assert!(got.secure);
        assert!(got.save_credentials);
    }

    /// collect_result(): password の空白は文字の一部なので落とさない
    #[test]
    fn collect_result_keeps_password_whitespace() {
        let got = collect_result(FtpConnectInput {
            password: " p w ".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(username_password(&got).1, " p w ");
    }

    /// collect_result(): 空白だけの host / 不正なポート / 空白だけの user / 空の password は、その欄を返す（上の欄から順に判定）
    #[test]
    fn collect_result_rejects_blank_fields_in_order() {
        let err = |i: FtpConnectInput| collect_result(i).err();
        assert_eq!(
            err(FtpConnectInput {
                host: " \u{3000}".into(),
                port: "abc".into(),
                user: "".into(),
                password: "".into(),
                ..input()
            }),
            Some(FtpConnectField::Host)
        );
        for port in ["0", "abc", "70000"] {
            assert_eq!(
                err(FtpConnectInput {
                    port: port.into(),
                    user: "".into(),
                    password: "".into(),
                    ..input()
                }),
                Some(FtpConnectField::Port),
                "port {port:?}"
            );
        }
        assert_eq!(
            err(FtpConnectInput {
                user: " \t".into(),
                password: "".into(),
                ..input()
            }),
            Some(FtpConnectField::User)
        );
        assert_eq!(
            err(FtpConnectInput {
                password: "".into(),
                ..input()
            }),
            Some(FtpConnectField::Password)
        );
    }

    /// collect_result(): 匿名接続は user / password 欄を見ず固定値を使う
    #[test]
    fn collect_result_anonymous_ignores_user_fields() {
        let got = collect_result(FtpConnectInput {
            anon: true,
            user: "".into(),
            password: "".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(got.user, ANON_USER);
        assert_eq!(username_password(&got), (ANON_USER, ANON_PASS));
    }

    /// collect_result(): port 欄が空白だけなら既定の 21
    #[test]
    fn collect_result_default_port() {
        let got = collect_result(FtpConnectInput {
            port: " \u{3000}".into(),
            ..input()
        })
        .unwrap();
        assert_eq!(got.port, 21);
    }
}
