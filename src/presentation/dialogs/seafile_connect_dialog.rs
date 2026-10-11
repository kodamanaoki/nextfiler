//! Seafile 接続ダイアログ（#2537）。
//!
//! サーバー（host / port）・ユーザー名（メールアドレス）・パスワード・2 段階認証コード（任意）と、
//! 「HTTPS を使う」「資格情報を保存する」を収集する。`s3_connect_dialog` と同じ
//! `ControlBuilder` + `DialogHandler` + `dialog_wnd_proc` 構成。
//!
//! S3 版との違い:
//!
//! - **パスワードは接続フローが API トークンへ引き換えるためだけに使う。** ダイアログの結果には
//!   載るが、保存されるのは引き換えたトークンだけ（`Credential::ApiToken`）。
//! - **2 段階認証コード欄がある。** 空なら送らない。サーバーが要求したら接続フローが
//!   このダイアログを入力値を保ったまま開き直す（`initial_password` を渡した再表示では
//!   コード欄にフォーカスを置く）。
//! - **リージョンや開始パスの欄が無い。** 開始位置は常にライブラリ一覧（`/`）。
//! - **HTTPS 既定オンで、平文は `seafilehttp://`。** 短いスキーム（`seafile://`）が HTTPS 側。

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT, InvalidateRect};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_DEFPUSHBUTTON, ES_AUTOHSCROLL, ES_PASSWORD,
    GetDlgItem, GetWindowTextLengthW, GetWindowTextW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE,
    SWP_NOZORDER, SendMessageW, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::w;

use crate::infrastructure::seafile_filesystem::default_port;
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

// コントロール ID
const ID_HOST_LABEL: i32 = 101;
const ID_HOST_EDIT: i32 = 102;
const ID_PORT_LABEL: i32 = 103;
const ID_PORT_EDIT: i32 = 104;
const ID_USER_LABEL: i32 = 105;
const ID_USER_EDIT: i32 = 106;
const ID_PASS_LABEL: i32 = 107;
const ID_PASS_EDIT: i32 = 108;
const ID_OTP_LABEL: i32 = 109;
const ID_OTP_EDIT: i32 = 110;
const ID_SECURE: i32 = 111;
const ID_WARN: i32 = 112;
const ID_SAVE_CREDS: i32 = 113;
const ID_CONNECT: i32 = id::ID_OK;
const ID_CANCEL_BTN: i32 = id::ID_CANCEL;

// レイアウト定数（96 DPI 基準）
const MARGIN_LEFT: i32 = 20;
/// ラベル列の幅。最長ラベルは日本語の「2 段階認証コード (任意):」で、S3 版の最長
/// 「シークレットアクセスキー:」（12 文字）より短い。S3 版は 130 でも 150% DPI・日本語で末尾が
/// 見切れて 165 に直した実績があるため、**S3 と同じ 165 / 195 をそのまま採る**
/// （英語の「Username (email):」「2FA code (optional):」も同幅に収まる）。
const LABEL_WIDTH: i32 = 165;
const EDIT_X: i32 = 195;
const EDIT_WIDTH: i32 = DIALOG_WIDTH - 12 - EDIT_X;
const EDIT_HEIGHT: i32 = 22;
const CHECKBOX_WIDTH: i32 = DIALOG_WIDTH - 12 - MARGIN_LEFT;

const HOST_Y: i32 = 20;
const PORT_Y: i32 = 55;
const USER_Y: i32 = 90;
const PASS_Y: i32 = 125;
const OTP_Y: i32 = 160;
const SECURE_Y: i32 = 195;
const WARN_Y: i32 = 227;
const SAVE_CREDS_Y: i32 = 255;
const BUTTON_Y: i32 = 301;
const BUTTON_AREA_TOP: i32 = BUTTON_Y - BUTTON_AREA_TOP_MARGIN;
const DIALOG_CLIENT_HEIGHT: i32 = BUTTON_Y + 30 + 12;

const ALL_CONTROL_IDS: [i32; 15] = [
    ID_HOST_LABEL,
    ID_HOST_EDIT,
    ID_PORT_LABEL,
    ID_PORT_EDIT,
    ID_USER_LABEL,
    ID_USER_EDIT,
    ID_PASS_LABEL,
    ID_PASS_EDIT,
    ID_OTP_LABEL,
    ID_OTP_EDIT,
    ID_SECURE,
    ID_WARN,
    ID_SAVE_CREDS,
    ID_CONNECT,
    ID_CANCEL_BTN,
];

/// Seafile 接続ダイアログの結果。presentation の接続フローがこれを受けてログイン（トークンへの
/// 引き換え）・永続化・FS 解決を行う。
pub struct SeafileConnectResult {
    pub host: String,
    pub port: u16,
    /// ログイン名（メールアドレス。`VirtualPath::Seafile` の `user` になる）。
    pub user: String,
    /// パスワード。**トークンへの引き換えにだけ使い、保存しない。**
    pub password: String,
    /// 2 段階認証コード。空欄なら `None`。
    pub otp: Option<String>,
    /// HTTPS（`seafile://`）を使うか。偽なら平文 HTTP（`seafilehttp://`）。
    pub secure: bool,
    pub save_credentials: bool,
}

/// 入力されたサーバー欄からホスト名だけを取り出す。URL を丸ごと貼っても通るよう、スキームと
/// 末尾のパスを落とす。ポートが付いていれば host 側では捨てる（取り込みは [`extract_port`]）。
fn normalize_host(raw: &str) -> String {
    let authority = authority_of(raw);
    match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            host.to_string()
        }
        _ => authority.to_string(),
    }
}

/// サーバー欄にポートが含まれていれば取り出す（`host:8000` を貼ったときにポート欄へ移す）。
fn extract_port(raw: &str) -> Option<u16> {
    let (_, port) = authority_of(raw).rsplit_once(':')?;
    port.parse::<u16>().ok().filter(|p| *p > 0)
}

/// `scheme://` と最初の `/` 以降を落とした `host[:port]` 部分。
fn authority_of(raw: &str) -> &str {
    let trimmed = raw.trim();
    let without_scheme = match trimmed.find("://") {
        Some(pos) => &trimmed[pos + 3..],
        None => trimmed,
    };
    without_scheme.split('/').next().unwrap_or(without_scheme)
}

struct DialogState {
    result: Option<SeafileConnectResult>,
    h_font: HFONT,
    owned_font: Option<HFONT>,
    dpi: u32,
    initial_host: String,
    initial_port: u16,
    initial_user: String,
    /// 再表示（2 段階認証コードの要求後）のときだけ `Some`。
    initial_password: Option<String>,
    initial_secure: bool,
    /// 「資格情報を保存する」の初期状態。開き直しでは前回の選択を保つ。
    initial_save: bool,
}

impl DialogState {
    fn create_controls(window: HWND, h_font: HFONT, dpi: u32) -> anyhow::Result<()> {
        // ES_AUTOHSCROLL が無いと単一行 EDIT は表示幅の右端で入力を捨てる（#985）。
        // メールアドレスもサーバー URL も表示幅を超えうるため必須。
        let edit_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32);
        let secret_style = edit_style | WINDOW_STYLE(ES_PASSWORD as u32);
        let checkbox_style = WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_AUTOCHECKBOX as u32);

        let row = |y: i32,
                   label_id: i32,
                   edit_id: i32,
                   label: &str,
                   style: WINDOW_STYLE|
         -> anyhow::Result<()> {
            ControlBuilder::new(window, dpi)
                .text(label)
                .rect(MARGIN_LEFT, y + 2, LABEL_WIDTH, 20)
                .id(label_id)
                .build()?;
            ControlBuilder::new(window, dpi)
                .class(w!("EDIT"))
                .ex_style(WINDOW_EX_STYLE(WS_EX_CLIENTEDGE.0))
                .style(style)
                .rect(EDIT_X, y, EDIT_WIDTH, EDIT_HEIGHT)
                .id(edit_id)
                .build()?;
            Ok(())
        };
        row(
            HOST_Y,
            ID_HOST_LABEL,
            ID_HOST_EDIT,
            &crate::fl!("seafile-connect-dialog-server"),
            edit_style,
        )?;
        row(
            PORT_Y,
            ID_PORT_LABEL,
            ID_PORT_EDIT,
            &crate::fl!("seafile-connect-dialog-port"),
            edit_style,
        )?;
        row(
            USER_Y,
            ID_USER_LABEL,
            ID_USER_EDIT,
            &crate::fl!("seafile-connect-dialog-username"),
            edit_style,
        )?;
        row(
            PASS_Y,
            ID_PASS_LABEL,
            ID_PASS_EDIT,
            &crate::fl!("seafile-connect-dialog-password"),
            secret_style,
        )?;
        row(
            OTP_Y,
            ID_OTP_LABEL,
            ID_OTP_EDIT,
            &crate::fl!("seafile-connect-dialog-otp"),
            edit_style,
        )?;

        // HTTPS チェックボックス
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("seafile-connect-dialog-use-tls"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SECURE_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SECURE)
            .build()?;

        // 平文警告ラベル（HTTPS オフ時のみ表示）
        ControlBuilder::new(window, dpi)
            .text(&crate::fl!("seafile-connect-dialog-plain-warning"))
            .rect(MARGIN_LEFT, WARN_Y, CHECKBOX_WIDTH, 20)
            .id(ID_WARN)
            .build()?;

        // 資格情報を保存するチェックボックス
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("seafile-connect-dialog-save-credentials"))
            .style(checkbox_style)
            .rect(MARGIN_LEFT, SAVE_CREDS_Y, CHECKBOX_WIDTH, EDIT_HEIGHT)
            .id(ID_SAVE_CREDS)
            .build()?;

        // 接続 / キャンセルボタン
        let btn_xs = DialogHelper::calc_right_aligned_buttons(s(DIALOG_WIDTH, dpi), 2, dpi);
        ControlBuilder::new(window, dpi)
            .class(w!("BUTTON"))
            .text(&crate::fl!("seafile-connect-dialog-connect"))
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

    /// HTTPS チェックに応じて平文警告ラベルの表示／非表示を切り替える。
    fn update_plain_warning(window: HWND, secure: bool) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ID_WARN) {
                let _ = ShowWindow(ctrl, if secure { SW_HIDE } else { SW_SHOW });
            }
        }
    }

    /// HTTPS チェックの切り替えに追随してポート欄の既定値を入れ替える。
    /// ユーザーが明示的に別のポートを入れている場合は触らない。
    fn sync_default_port(window: HWND, secure: bool) {
        let current = Self::get_edit_text(window, ID_PORT_EDIT);
        let previous_default = default_port(!secure).to_string();
        if current.trim().is_empty() || current.trim() == previous_default {
            Self::set_edit_text(window, ID_PORT_EDIT, &default_port(secure).to_string());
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

    fn focus(window: HWND, ctrl_id: i32) {
        unsafe {
            if let Ok(ctrl) = GetDlgItem(Some(window), ctrl_id) {
                let _ = SetFocus(Some(ctrl));
            }
        }
    }

    fn error(window: HWND, msg: &str, focus_id: i32) {
        DialogHelper::show_error_message(window, &crate::fl!("seafile-connect-dialog-title"), msg);
        Self::focus(window, focus_id);
    }

    fn validate_and_collect(&self, window: HWND) -> Option<SeafileConnectResult> {
        let host_raw = Self::get_edit_text(window, ID_HOST_EDIT);
        let host = normalize_host(&host_raw);
        if host.is_empty() {
            Self::error(
                window,
                &crate::fl!("seafile-connect-dialog-error-empty-server"),
                ID_HOST_EDIT,
            );
            return None;
        }

        let secure = Self::is_checked(window, ID_SECURE);

        // ポートの決め方は S3 版と同じ: 欄が空かスキームの既定値のままなら、サーバー欄に書かれた
        // ポート（`host:8000`）を優先し、既定と違う値を打っていればそれを尊重する。
        let port_raw = Self::get_edit_text(window, ID_PORT_EDIT);
        let port_is_untouched =
            port_raw.trim().is_empty() || port_raw.trim() == default_port(secure).to_string();
        let port = if port_is_untouched {
            extract_port(&host_raw).unwrap_or_else(|| default_port(secure))
        } else {
            match port_raw.trim().parse::<u16>() {
                Ok(p) if p > 0 => p,
                _ => {
                    Self::error(
                        window,
                        &crate::fl!("seafile-connect-dialog-error-invalid-port"),
                        ID_PORT_EDIT,
                    );
                    return None;
                }
            }
        };

        let user = Self::get_edit_text(window, ID_USER_EDIT).trim().to_string();
        if user.is_empty() {
            Self::error(
                window,
                &crate::fl!("seafile-connect-dialog-error-empty-username"),
                ID_USER_EDIT,
            );
            return None;
        }
        // パスワードは前後の空白も有効な文字になりうるので trim しない。
        let password = Self::get_edit_text(window, ID_PASS_EDIT);
        if password.is_empty() {
            Self::error(
                window,
                &crate::fl!("seafile-connect-dialog-error-empty-password"),
                ID_PASS_EDIT,
            );
            return None;
        }
        let otp = Self::get_edit_text(window, ID_OTP_EDIT).trim().to_string();

        Some(SeafileConnectResult {
            host,
            port,
            user,
            password,
            otp: (!otp.is_empty()).then_some(otp),
            secure,
            save_credentials: Self::is_checked(window, ID_SAVE_CREDS),
        })
    }
}

impl DialogHandler for DialogState {
    fn is_modal(&self) -> bool {
        true
    }

    fn on_create(&mut self, window: HWND) -> LRESULT {
        if let Err(e) = Self::create_controls(window, self.h_font, self.dpi) {
            log::error!("SeafileConnectDialog: failed to create controls: {}", e);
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
        Self::set_checked(window, ID_SECURE, self.initial_secure);
        Self::set_checked(window, ID_SAVE_CREDS, self.initial_save);
        Self::update_plain_warning(window, self.initial_secure);
        // 2 段階認証コードの要求で開き直したときは、入力済みのパスワードを戻してコード欄から
        // 続けられるようにする。
        if let Some(password) = &self.initial_password {
            Self::set_edit_text(window, ID_PASS_EDIT, password);
            Self::focus(window, ID_OTP_EDIT);
        }
        LRESULT(0)
    }

    fn on_command(&mut self, window: HWND, id: i32, _code: u32) -> LRESULT {
        match id {
            ID_SECURE => {
                let secure = Self::is_checked(window, ID_SECURE);
                Self::update_plain_warning(window, secure);
                Self::sync_default_port(window, secure);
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
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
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
            (ID_OTP_LABEL, MARGIN_LEFT, OTP_Y + 2, LABEL_WIDTH, 20),
            (ID_OTP_EDIT, EDIT_X, OTP_Y, EDIT_WIDTH, EDIT_HEIGHT),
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
                    let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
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
                    let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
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

pub struct SeafileConnectDialog;

impl SeafileConnectDialog {
    /// モーダルダイアログを表示する。接続が押されて検証に成功すれば `Some(result)`。
    ///
    /// `initial_*` を指定するとフィールドの初期値になる（アドレスバー
    /// `seafile://user@host:port` からフォールバックで開く場合など）。`initial_password` を
    /// 渡すと入力済みのパスワードを戻してコード欄にフォーカスを置く（2 段階認証コードの要求後の
    /// 再表示用）。`initial_save` は「資格情報を保存する」の初期状態（初回は `true`、開き直しでは
    /// 前回の選択を渡す）。
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        parent: HWND,
        h_font: HFONT,
        initial_host: Option<&str>,
        initial_port: Option<u16>,
        initial_user: Option<&str>,
        initial_secure: Option<bool>,
        initial_password: Option<&str>,
        initial_save: bool,
    ) -> Option<SeafileConnectResult> {
        let dpi = unsafe { GetDpiForWindow(parent) };
        let dpi = if dpi == 0 { 96 } else { dpi };

        // 既定は HTTPS（オン）。アドレスバー `seafilehttp://` で開いた場合のみ平文既定。
        let secure = initial_secure.unwrap_or(true);
        let state = Rc::new(RefCell::new(DialogState {
            result: None,
            h_font,
            owned_font: None,
            dpi,
            initial_host: initial_host.unwrap_or("").to_string(),
            initial_port: initial_port.unwrap_or_else(|| default_port(secure)),
            initial_user: initial_user.unwrap_or("").to_string(),
            initial_password: initial_password.map(str::to_string),
            initial_secure: secure,
            initial_save,
        }));

        let state_ptr = Rc::into_raw(state.clone());
        let title = crate::fl!("seafile-connect-dialog-title");

        let handle = DialogHelper::register_and_create_window(WindowCreateParams {
            parent,
            class_name: w!("NextFilerSeafileConnectDialog"),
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
                log::error!("SeafileConnectDialog: failed to create window: {}", e);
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

    #[test]
    fn test_normalize_host_strips_scheme_path_and_port() {
        assert_eq!(
            normalize_host("https://seafile.example.com/lib/x"),
            "seafile.example.com"
        );
        assert_eq!(
            normalize_host("  seafile.example.com  "),
            "seafile.example.com"
        );
        // ポートは host から落とす（ポート欄が別にあるため）。
        assert_eq!(normalize_host("localhost:8000"), "localhost");
        assert_eq!(normalize_host("http://localhost:8000/"), "localhost");
    }

    #[test]
    fn test_extract_port_reads_the_authority_only() {
        assert_eq!(extract_port("localhost:8000"), Some(8000));
        assert_eq!(extract_port("http://localhost:8000/lib/a:1"), Some(8000));
        assert_eq!(extract_port("seafile.example.com"), None);
        assert_eq!(extract_port("host:0"), None);
        assert_eq!(extract_port("host:99999"), None);
    }
}
